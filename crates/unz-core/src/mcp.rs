//! An MCP server (Model Context Protocol), so an AI assistant such as Claude can
//! look through the library and fix things in bulk: wrong artists, searches
//! that need other words, sources to pause. `unz mcp` runs it; the assistant
//! starts that program and talks to it over stdin and stdout.
//!
//! The protocol is JSON-RPC 2.0, one message per line. The server answers
//! `initialize`, `tools/list` and `tools/call`; each tool is a plain function
//! over the database, the same actions the app's buttons use. The app reloads
//! the database every few seconds, so changes made here show up in it.
//!
//! Files are never touched: a track that is already downloaded keeps its file
//! name and tags (edits to those are refused, with the reason).

use std::io::{BufRead, Write};

use anyhow::{Context as _, Result, bail};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ToSql, params_from_iter};
use serde_json::{Map, Value, json};

use crate::actions;
use crate::db::Database;
use crate::models::TrackStatus;

/// Protocol versions this server speaks, newest first.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Answers requests from `input` on `output` until `input` ends.
pub fn serve(db: &Database, input: impl BufRead, mut output: impl Write) -> Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(answer) = handle(db, &line) {
            writeln!(output, "{answer}")?;
            output.flush()?;
        }
    }
    Ok(())
}

/// One message in, at most one answer out (notifications get none).
fn handle(db: &Database, line: &str) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(m) => m,
        Err(e) => return Some(error(Value::Null, -32700, &format!("not JSON: {e}"))),
    };
    let id = message.get("id").cloned()?; // no id: a notification, e.g. notifications/initialized
    let method = message["method"].as_str().unwrap_or_default();
    let params = &message["params"];
    let result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or_default();
            let version = VERSIONS.iter().find(|v| **v == asked).unwrap_or(&VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "unz-unz", "version": crate::update::VERSION},
                "instructions": INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            // a tool that fails tells the assistant why, as the protocol asks
            let (text, is_error) =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call(db, name, &args))) {
                    Ok(Ok(value)) => (serde_json::to_string_pretty(&value).unwrap_or_default(), false),
                    Ok(Err(e)) => (format!("{e:#}"), true),
                    Err(_) => ("the tool crashed".to_owned(), true),
                };
            json!({"content": [{"type": "text", "text": text}], "isError": is_error})
        }
        _ => return Some(error(id, -32601, &format!("unknown method {method}"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

const INSTRUCTIONS: &str = "unz-unz follows music lists (YouTube, SoundCloud, Bandcamp, Spotify), finds each track \
on Soulseek and downloads it. Each list entry's title was split into artist, title and mix by a parser, which can \
be wrong: e.g. the channel's name taken for the artist. Use find_tracks and get_track to look, edit_tracks to fix \
names (the track is then searched for again), search_again with other search words for tracks not found. Tracks \
that are already downloaded can't be renamed here. query runs read-only SQL for anything else.";

fn tools() -> Value {
    let ids = json!({"type": "array", "items": {"type": "integer"}, "description": "Track ids"});
    json!([
        {
            "name": "overview",
            "description": "Counts of tracks by status, the sources, searches in the last 24 hours.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "find_tracks",
            "description": "Tracks matching all given filters, newest first, with the titles they had in their \
                            lists and the channel or account that uploaded them.",
            "inputSchema": {"type": "object", "properties": {
                "text": {"type": "string", "description": "In the artist, title, mix or a list title (any case)"},
                "status": {"type": "string", "enum": TrackStatus::ALL.iter().map(|s| s.as_str()).collect::<Vec<_>>()},
                "source_id": {"type": "integer"},
                "artist_is_channel": {"type": "boolean", "description": "Only tracks whose artist is the name of \
                    the channel/account the upload came from: often a sign the real artist is in the title"},
                "downloaded": {"type": "boolean", "description": "true: only tracks with a file; false: only without"},
                "limit": {"type": "integer", "description": "At most this many (default 50, up to 500)"},
                "offset": {"type": "integer"},
            }},
        },
        {
            "name": "get_track",
            "description": "Everything about one track: its fields, where it's listed, what was found and downloaded.",
            "inputSchema": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]},
        },
        {
            "name": "edit_tracks",
            "description": "Corrects artist, title and/or mix of tracks not downloaded yet; each is then searched \
                            for again. Fields left out stay as they are; mix \"\" removes it.",
            "inputSchema": {"type": "object", "properties": {
                "edits": {"type": "array", "items": {"type": "object", "properties": {
                    "id": {"type": "integer"},
                    "artist": {"type": "string"},
                    "title": {"type": "string"},
                    "mix": {"type": "string"},
                }, "required": ["id"]}},
            }, "required": ["edits"]},
        },
        {
            "name": "search_again",
            "description": "Searches Soulseek for these tracks again soon. query: other search words to use from \
                            now on (\"\" goes back to automatic ones); left out: the words stay as they are.",
            "inputSchema": {"type": "object", "properties": {"ids": ids, "query": {"type": "string"}}, "required": ["ids"]},
        },
        {
            "name": "ignore_tracks",
            "description": "Stops looking for these tracks (status ignored). search_again undoes it.",
            "inputSchema": {"type": "object", "properties": {"ids": ids}, "required": ["ids"]},
        },
        {
            "name": "fix_channel_artists",
            "description": "Runs the app's own fix now: tracks not downloaded yet whose artist is the channel's \
                            name get the artist the title names, if the title parser finds one. It also runs \
                            before every sync.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "list_sources",
            "description": "The lists followed, with how many tracks each has and how many are downloaded.",
            "inputSchema": {"type": "object", "properties": {}},
        },
        {
            "name": "add_source",
            "description": "Follows a new list: a YouTube playlist, SoundCloud likes or set, Bandcamp wishlist or \
                            Spotify playlist/album link. It's read at the next sync.",
            "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"]},
        },
        {
            "name": "set_source_enabled",
            "description": "Pauses (false) or resumes (true) syncing a source. Its tracks stay.",
            "inputSchema": {"type": "object", "properties": {
                "id": {"type": "integer"}, "enabled": {"type": "boolean"},
            }, "required": ["id", "enabled"]},
        },
        {
            "name": "query",
            "description": "Runs one read-only SQL statement (SQLite) on the library database. Main tables: \
                            tracks (id, artist, title, mix, status, local_path, error, search_override, ...), \
                            sources (id, kind, url, name, enabled, folder), source_items (source_id, track_id, \
                            raw_title, source_url, meta JSON with channel/uploader), candidates (track_id, \
                            username, filename, score, failed), downloads (track_id, state, error), \
                            file_analysis (path, bpm, key, energy 1-10, styles JSON, sounds JSON with \
                            acid, breaks, vocal, hoover... and where), search_log (track_id, query, \
                            responses, created_at), playlists (id, name) with \
                            playlist_tracks (playlist_id, track_id, position): the user's own. PRAGMA table_info(name) shows a table's columns. \
                            The app's settings (app_settings) can't be read: they hold passwords.",
            "inputSchema": {"type": "object", "properties": {
                "sql": {"type": "string"},
                "limit": {"type": "integer", "description": "At most this many rows (default 200, up to 2000)"},
            }, "required": ["sql"]},
        },
    ])
}

fn call(db: &Database, name: &str, args: &Value) -> Result<Value> {
    let conn = db.connect()?;
    match name {
        "overview" => overview(&conn),
        "find_tracks" => find_tracks(&conn, args),
        "get_track" => get_track(&conn, id_arg(args, "id")?),
        "edit_tracks" => edit_tracks(&conn, args),
        "search_again" => {
            let query = args.get("query").and_then(Value::as_str);
            each_id(&conn, args, |conn, id| actions::search_again(conn, id, query))
        }
        "ignore_tracks" => each_id(&conn, args, actions::ignore),
        "fix_channel_artists" => {
            let mut conn = conn;
            let fixed = crate::sync::reparse_channel_artists(&mut conn)?;
            Ok(json!({"corrected": fixed.len(), "tracks": fixed}))
        }
        "list_sources" => rows(
            &conn,
            "SELECT s.id, s.kind, s.name, s.url, s.enabled, s.folder, s.last_synced_at,
                    count(DISTINCT i.track_id) AS tracks,
                    count(DISTINCT CASE WHEN t.local_path IS NOT NULL THEN t.id END) AS downloaded
             FROM sources s LEFT JOIN source_items i ON i.source_id = s.id AND i.removed_at IS NULL
                            LEFT JOIN tracks t ON t.id = i.track_id
             GROUP BY s.id ORDER BY s.id",
            &[],
            usize::MAX,
        )
        .map(Value::Array),
        "add_source" => {
            let url = args["url"].as_str().context("url is missing")?;
            Ok(json!({"source_id": actions::add_source(&conn, url)?}))
        }
        "set_source_enabled" => {
            let id = id_arg(args, "id")?;
            let enabled = args["enabled"].as_bool().context("enabled is missing")?;
            let changed = conn.execute(
                "UPDATE sources SET enabled = ?1 WHERE id = ?2",
                rusqlite::params![enabled, id],
            )?;
            if changed == 0 {
                bail!("there is no source {id}");
            }
            Ok(json!({"source_id": id, "enabled": enabled}))
        }
        "query" => {
            let sql = args["sql"].as_str().context("sql is missing")?;
            let limit = args["limit"].as_u64().unwrap_or(200).min(2000) as usize;
            let conn = db.connect()?;
            read_only(&conn)?;
            rows(&conn, sql, &[], limit).map(Value::Array)
        }
        _ => bail!("there is no tool {name}"),
    }
}

/// Tables the `query` tool may not read. The settings hold the Soulseek
/// password, slskd's keys and the Discogs token, and what the tool returns goes
/// to the assistant's servers. `sqlite_dbpage` would show any table's raw pages.
const PRIVATE_TABLES: &[&str] = &["app_settings", "sqlite_dbpage"];

/// PRAGMAs the `query` tool may run: the ones that describe tables. Others
/// could change the connection (`query_only = OFF`) or show other files.
const DESCRIBING_PRAGMAS: &[&str] = &[
    "table_info",
    "table_xinfo",
    "table_list",
    "index_list",
    "index_info",
    "index_xinfo",
    "foreign_key_list",
];

/// Sets `conn` up for the `query` tool: it reads, whatever the statement says,
/// and only the library: not the settings, and no other database file (`ATTACH`).
fn read_only(conn: &Connection) -> Result<()> {
    conn.execute_batch("PRAGMA query_only = ON")?;
    let listed = |list: &[&str], name: &str| list.iter().any(|n| n.eq_ignore_ascii_case(name));
    conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
        AuthAction::Read { table_name, .. } if listed(PRIVATE_TABLES, table_name) => Authorization::Deny,
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        AuthAction::Pragma { pragma_name, .. } if !listed(DESCRIBING_PRAGMAS, pragma_name) => Authorization::Deny,
        _ => Authorization::Allow,
    }))?;
    Ok(())
}

fn id_arg(args: &Value, key: &str) -> Result<i64> {
    args[key]
        .as_i64()
        .with_context(|| format!("{key} is missing or not a number"))
}

/// Runs `f` for each of `args.ids`; says per id what happened.
fn each_id(conn: &Connection, args: &Value, f: impl Fn(&Connection, i64) -> Result<()>) -> Result<Value> {
    let ids: Vec<i64> = args["ids"]
        .as_array()
        .context("ids is missing")?
        .iter()
        .map(|v| v.as_i64().context("ids must be numbers"))
        .collect::<Result<_>>()?;
    let mut done = Vec::new();
    let mut failed = Map::new();
    for id in ids {
        match exists(conn, id).and_then(|()| f(conn, id)) {
            Ok(()) => done.push(id),
            Err(e) => {
                failed.insert(id.to_string(), json!(format!("{e:#}")));
            }
        }
    }
    Ok(json!({"done": done, "failed": failed}))
}

fn exists(conn: &Connection, id: i64) -> Result<()> {
    let n: i64 = conn.query_row("SELECT count(*) FROM tracks WHERE id = ?1", [id], |r| r.get(0))?;
    if n == 0 {
        bail!("there is no track {id}");
    }
    Ok(())
}

fn overview(conn: &Connection) -> Result<Value> {
    let by_status: Map<String, Value> = conn
        .prepare("SELECT status, count(*) FROM tracks GROUP BY status ORDER BY 2 DESC")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .map(|r| r.map(|(s, n)| (s, json!(n))))
        .collect::<rusqlite::Result<_>>()?;
    let since = crate::db::format_time(crate::db::now() - chrono::TimeDelta::days(1));
    let searches: i64 = conn.query_row("SELECT count(*) FROM search_log WHERE created_at >= ?1", [since], |r| {
        r.get(0)
    })?;
    let files: i64 = conn.query_row("SELECT count(*) FROM library_files", [], |r| r.get(0))?;
    let analysed: i64 = conn.query_row("SELECT count(*) FROM file_analysis WHERE version > 0", [], |r| r.get(0))?;
    Ok(json!({
        "tracks_by_status": by_status,
        "searches_last_24h": searches,
        "library_files": files,
        "library_files_analysed": analysed,
        "sources": rows(conn, "SELECT id, kind, name, enabled FROM sources ORDER BY id", &[], usize::MAX)?,
    }))
}

fn find_tracks(conn: &Connection, args: &Value) -> Result<Value> {
    let mut wheres: Vec<&str> = Vec::new();
    let mut values: Vec<Box<dyn ToSql>> = Vec::new();
    // `?` placeholders are numbered in order, so each filter pushes its own values
    if let Some(text) = args["text"].as_str().filter(|t| !t.trim().is_empty()) {
        wheres.push(
            "(t.artist LIKE ? OR t.title LIKE ? OR coalesce(t.mix, '') LIKE ?
              OR EXISTS (SELECT 1 FROM source_items i WHERE i.track_id = t.id AND i.raw_title LIKE ?))",
        );
        let like = format!("%{}%", text.trim());
        values.extend((0..4).map(|_| Box::new(like.clone()) as Box<dyn ToSql>));
    }
    if let Some(status) = args["status"].as_str() {
        let status = TrackStatus::parse(status).with_context(|| format!("no status {status}"))?;
        wheres.push("t.status = ?");
        values.push(Box::new(status.as_str()));
    }
    if let Some(source) = args["source_id"].as_i64() {
        wheres.push("EXISTS (SELECT 1 FROM source_items i WHERE i.track_id = t.id AND i.source_id = ?)");
        values.push(Box::new(source));
    }
    if args["artist_is_channel"].as_bool() == Some(true) {
        wheres.push(
            "EXISTS (SELECT 1 FROM source_items i WHERE i.track_id = t.id AND lower(t.artist) IN
                (lower(json_extract(i.meta, '$.channel')), lower(json_extract(i.meta, '$.uploader'))))",
        );
    }
    match args["downloaded"].as_bool() {
        Some(true) => wheres.push("t.local_path IS NOT NULL"),
        Some(false) => wheres.push("t.local_path IS NULL"),
        None => {}
    }
    let filter = if wheres.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", wheres.join(" AND "))
    };
    let refs: Vec<&dyn ToSql> = values.iter().map(|v| v.as_ref()).collect();
    let total: i64 = conn.query_row(
        &format!("SELECT count(*) FROM tracks t {filter}"),
        params_from_iter(refs.iter()),
        |r| r.get(0),
    )?;
    let limit = args["limit"].as_u64().unwrap_or(50).min(500);
    let offset = args["offset"].as_u64().unwrap_or(0);
    let mut tracks = rows(
        conn,
        &format!(
            "SELECT t.id, t.artist, t.title, t.mix, t.status, t.local_path IS NOT NULL AS downloaded, t.error
             FROM tracks t {filter} ORDER BY t.id DESC LIMIT {limit} OFFSET {offset}"
        ),
        &refs,
        usize::MAX,
    )?;
    for track in &mut tracks {
        let id = track["id"].as_i64().unwrap_or_default();
        let listed = rows(
            conn,
            "SELECT s.name AS source, i.raw_title,
                    coalesce(json_extract(i.meta, '$.channel'), json_extract(i.meta, '$.uploader')) AS channel
             FROM source_items i JOIN sources s ON s.id = i.source_id WHERE i.track_id = ?1 ORDER BY i.id",
            &[&id],
            10,
        )?;
        track["listed_as"] = Value::Array(listed);
    }
    Ok(json!({"total": total, "offset": offset, "tracks": tracks}))
}

fn get_track(conn: &Connection, id: i64) -> Result<Value> {
    let mut track = rows(conn, "SELECT * FROM tracks WHERE id = ?1", &[&id], 1)?;
    let Some(mut track) = track.pop() else {
        bail!("there is no track {id}");
    };
    track["listed_in"] = Value::Array(rows(
        conn,
        "SELECT s.id AS source_id, s.name AS source, s.kind, i.raw_title, i.source_url, i.position,
                i.removed_at, json_extract(i.meta, '$.channel') AS channel,
                json_extract(i.meta, '$.uploader') AS uploader
         FROM source_items i JOIN sources s ON s.id = i.source_id WHERE i.track_id = ?1 ORDER BY i.id",
        &[&id],
        usize::MAX,
    )?);
    track["candidates"] = Value::Array(rows(
        conn,
        "SELECT username, filename, score, failed, fail_reason FROM candidates WHERE track_id = ?1
         ORDER BY failed, score DESC",
        &[&id],
        20,
    )?);
    track["searches"] = Value::Array(rows(
        conn,
        "SELECT query, responses, files, created_at FROM search_log WHERE track_id = ?1 ORDER BY id DESC",
        &[&id],
        10,
    )?);
    track["downloads"] = Value::Array(rows(
        conn,
        "SELECT state, slskd_state, error, started_at, finished_at FROM downloads WHERE track_id = ?1
         ORDER BY id DESC",
        &[&id],
        10,
    )?);
    Ok(track)
}

fn edit_tracks(conn: &Connection, args: &Value) -> Result<Value> {
    let edits = args["edits"].as_array().context("edits is missing")?;
    let mut done = Vec::new();
    let mut failed = Map::new();
    for edit in edits {
        let id = edit["id"].as_i64().unwrap_or_default();
        let result = (|| -> Result<Value> {
            let (artist, title, mix, path): (String, String, Option<String>, Option<String>) = conn
                .query_row(
                    "SELECT artist, title, mix, local_path FROM tracks WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .with_context(|| format!("there is no track {id}"))?;
            if let Some(path) = path {
                bail!("already downloaded ({path}); renaming files isn't possible here");
            }
            let artist = edit["artist"].as_str().unwrap_or(&artist);
            let title = edit["title"].as_str().unwrap_or(&title);
            let mix = edit["mix"].as_str().or(mix.as_deref()).unwrap_or_default();
            actions::edit_track(conn, id, artist, title, mix)?;
            Ok(json!({"id": id, "artist": artist, "title": title, "mix": mix}))
        })();
        match result {
            Ok(v) => done.push(v),
            Err(e) => {
                failed.insert(id.to_string(), json!(format!("{e:#}")));
            }
        }
    }
    Ok(json!({"edited": done, "failed": failed}))
}

/// The rows of a query as JSON objects (column name: value), at most `limit`.
fn rows(conn: &Connection, sql: &str, params: &[&dyn ToSql], limit: usize) -> Result<Vec<Value>> {
    let mut stmt = conn.prepare(sql)?;
    let names: Vec<String> = stmt.column_names().iter().map(|n| n.to_string()).collect();
    let mut rows = stmt.query(params_from_iter(params.iter()))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        if out.len() >= limit {
            break;
        }
        let mut object = Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(x) => json!(x),
                ValueRef::Text(t) => {
                    let text = String::from_utf8_lossy(t);
                    // JSON columns (meta, file_tags...) as JSON, not as a string of it
                    match text
                        .starts_with(['{', '['])
                        .then(|| serde_json::from_str::<Value>(&text).ok())
                    {
                        Some(Some(v)) => v,
                        _ => json!(text),
                    }
                }
                ValueRef::Blob(b) => json!(format!("<{} bytes>", b.len())),
            };
            object.insert(name.clone(), value);
        }
        out.push(Value::Object(object));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::rows as fixtures;

    fn talk(db: &Database, messages: &[Value]) -> Vec<Value> {
        let input: String = messages.iter().map(|m| format!("{m}\n")).collect();
        let mut out = Vec::new();
        serve(db, input.as_bytes(), &mut out).unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn call_tool(db: &Database, name: &str, args: Value) -> (Value, bool) {
        let answers = talk(
            db,
            &[json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                        "params": {"name": name, "arguments": args}})],
        );
        let result = &answers[0]["result"];
        let text = result["content"][0]["text"].as_str().unwrap();
        (
            serde_json::from_str(text).unwrap_or(json!(text)),
            result["isError"] == true,
        )
    }

    fn database() -> (Database, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("unz.db")).unwrap();
        (db, dir)
    }

    #[test]
    fn says_hello_and_lists_its_tools() {
        let (db, _dir) = database();
        let answers = talk(
            &db,
            &[
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                       "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t"}}}),
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
                json!({"jsonrpc": "2.0", "id": 3, "method": "nonsense"}),
            ],
        );
        assert_eq!(answers.len(), 3, "a notification gets no answer");
        assert_eq!(answers[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "unz-unz");
        let tools: Vec<&str> = answers[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(
            tools.contains(&"find_tracks") && tools.contains(&"edit_tracks"),
            "{tools:?}"
        );
        assert_eq!(answers[2]["error"]["code"], -32601);
    }

    #[test]
    fn finds_channel_artists_and_fixes_them_but_not_downloaded_ones() {
        let (db, _dir) = database();
        let conn = db.connect().unwrap();
        let src = fixtures::source(&conn, "Acid");
        let wrong = fixtures::track(&conn, "acid uploads", "Tomo Rell -- Coldwater", None, Some(300.0));
        let got = fixtures::track(&conn, "acid uploads", "Fen Moss -- Lowfield", None, Some(300.0));
        conn.execute(
            "UPDATE tracks SET status = 'imported', local_path = '/x.flac' WHERE id = ?1",
            [got],
        )
        .unwrap();
        let fine = fixtures::track(&conn, "Kesta", "Orrin Vale", None, Some(300.0));
        for (n, track) in [wrong, got, fine].into_iter().enumerate() {
            conn.execute(
                "INSERT INTO source_items (source_id, track_id, external_id, raw_title, meta, added_at)
                 VALUES (?1, ?2, ?3, 'x', '{\"channel\": \"Acid Uploads\"}', '2026-01-01 00:00:00')",
                rusqlite::params![src, track, format!("e{n}")],
            )
            .unwrap();
        }

        let (found, err) = call_tool(&db, "find_tracks", json!({"artist_is_channel": true}));
        assert!(!err);
        assert_eq!(found["total"], 2);
        assert_eq!(found["tracks"][0]["listed_as"][0]["channel"], "Acid Uploads");

        let (edited, err) = call_tool(
            &db,
            "edit_tracks",
            json!({"edits": [
                {"id": wrong, "artist": "Tomo Rell", "title": "Coldwater"},
                {"id": got, "artist": "Fen Moss", "title": "Lowfield"},
            ]}),
        );
        assert!(!err);
        assert_eq!(edited["edited"][0]["artist"], "Tomo Rell");
        assert!(
            edited["failed"][got.to_string()]
                .as_str()
                .unwrap()
                .contains("already downloaded")
        );
        let (artist, status): (String, String) = conn
            .query_row("SELECT artist, status FROM tracks WHERE id = ?1", [wrong], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((artist.as_str(), status.as_str()), ("Tomo Rell", "new"));
    }

    #[test]
    fn query_only_reads() {
        let (db, _dir) = database();
        let (rows, err) = call_tool(&db, "query", json!({"sql": "SELECT 1 + 1 AS two"}));
        assert!(!err);
        assert_eq!(rows[0]["two"], 2);
        let (message, err) = call_tool(&db, "query", json!({"sql": "DELETE FROM tracks"}));
        assert!(err, "{message}");
        let (message, err) = call_tool(&db, "get_track", json!({"id": 999}));
        assert!(err && message.as_str().unwrap().contains("no track 999"));
    }

    #[test]
    fn query_cannot_read_the_passwords_or_other_files() {
        let (db, dir) = database();
        let conn = db.connect().unwrap();
        crate::config::save(&conn, "soulseek.password", "hunter2".into()).unwrap();
        let refused = |sql: &str| {
            let (message, err) = call_tool(&db, "query", json!({ "sql": sql }));
            assert!(err, "{sql} should be refused, got {message}");
            assert!(!message.to_string().contains("hunter2"));
        };
        refused("SELECT * FROM app_settings");
        refused("SELECT value FROM app_settings WHERE key LIKE 'soulseek%'");
        refused("SELECT (SELECT group_concat(value) FROM app_settings) AS v");
        refused("WITH s AS (SELECT * FROM app_settings) SELECT * FROM s");
        let other = dir.path().join("other.db").display().to_string().replace('\'', "''");
        refused(&format!("ATTACH DATABASE '{other}' AS other"));
        refused("PRAGMA query_only = OFF");
        // describing the tables still works
        let (columns, err) = call_tool(&db, "query", json!({"sql": "PRAGMA table_info(tracks)"}));
        assert!(!err, "{columns}");
        assert!(columns.as_array().unwrap().iter().any(|c| c["name"] == "artist"));
        let (tables, err) = call_tool(
            &db,
            "query",
            json!({"sql": "SELECT name FROM sqlite_master WHERE type = 'table'"}),
        );
        assert!(!err, "{tables}");
    }
}
