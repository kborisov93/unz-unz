//! A small client for the slskd REST API (https://github.com/slskd/slskd), with
//! only the endpoints unz-unz needs. A running slskd documents the full API at
//! `<slskd url>/swagger`.
//!
//! The calls block until slskd answers. They run on the background worker
//! thread, never on the thread that draws the window.

use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use ureq::Agent;
use ureq::http::Response;

/// One file in a peer's answer to a search.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchFile {
    /// The full path on the peer's computer, with `\` between folders.
    pub filename: String,
    pub size: i64,
    pub extension: Option<String>,
    pub bit_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub sample_rate: Option<i64>,
    /// Seconds.
    pub length: Option<i64>,
    pub is_variable_bit_rate: Option<bool>,
}

/// One peer's answer to a search.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchResponse {
    pub username: String,
    pub files: Vec<SearchFile>,
    pub locked_files: Vec<SearchFile>,
    pub has_free_upload_slot: bool,
    pub queue_length: i64,
    /// Bytes per second.
    pub upload_speed: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Search {
    pub id: String,
    pub search_text: String,
    /// Flags, written like "Completed, TimedOut".
    pub state: String,
    #[serde(rename = "isComplete")]
    complete_flag: bool,
    pub response_count: i64,
    pub file_count: i64,
}

impl Search {
    pub fn is_complete(&self) -> bool {
        self.complete_flag || self.state.starts_with("Completed")
    }
}

/// A download, as slskd reports it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Transfer {
    pub id: String,
    pub username: String,
    pub filename: String,
    pub size: i64,
    /// e.g. "Queued, Remotely", "InProgress", "Completed, Succeeded", "Completed, Errored".
    pub state: String,
    pub bytes_transferred: i64,
    pub percent_complete: f64,
    pub average_speed: f64,
    pub place_in_queue: Option<i64>,
    pub exception: Option<String>,
    #[serde(deserialize_with = "utc_time")]
    pub requested_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "utc_time")]
    pub enqueued_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "utc_time")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "utc_time")]
    pub ended_at: Option<DateTime<Utc>>,
}

impl Transfer {
    pub fn is_complete(&self) -> bool {
        self.state.starts_with("Completed")
    }

    pub fn succeeded(&self) -> bool {
        self.state == "Completed, Succeeded"
    }
}

/// slskd writes times either with a time zone or without one (then they are UTC).
fn utc_time<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
    let Some(text) = Option::<String>::deserialize(d)? else {
        return Ok(None);
    };
    if let Ok(t) = DateTime::parse_from_rfc3339(&text) {
        return Ok(Some(t.with_timezone(&Utc)));
    }
    NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M:%S%.f")
        .map(|t| Some(t.and_utc()))
        .map_err(serde::de::Error::custom)
}

/// How long and how wide a search is.
#[derive(Debug, Clone, Copy)]
pub struct SearchLimits {
    pub timeout_s: u64,
    pub response_limit: u32,
    pub file_limit: u32,
    /// Pause between checks whether the search is done.
    pub poll: Duration,
}

impl Default for SearchLimits {
    fn default() -> Self {
        SearchLimits {
            timeout_s: 15,
            response_limit: 100,
            file_limit: 10_000,
            poll: Duration::from_secs(1),
        }
    }
}

pub struct SlskdClient {
    api: String,
    api_key: String,
    agent: Agent,
}

/// What slskd shares.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shared {
    pub files: u64,
    pub folders: u64,
}

impl Shared {
    /// `GET /shares` answers `{host: [share, ...]}`; each share has counts after
    /// a scan (`files`, `directories`), and excluded ones have `isExcluded`.
    fn from_answer(answer: &Value) -> Shared {
        let shares = answer.as_object().into_iter().flat_map(|hosts| hosts.values());
        let shares = shares.filter_map(Value::as_array).flatten();
        let mut total = Shared::default();
        for share in shares.filter(|s| s["isExcluded"] != true) {
            total.files += share["files"].as_u64().unwrap_or(0);
            total.folders += share["directories"].as_u64().unwrap_or(0);
        }
        total
    }
}

impl SlskdClient {
    pub fn new(base_url: &str, api_key: &str) -> SlskdClient {
        let config = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            // we turn 4xx/5xx answers into our own messages in `finish`
            .http_status_as_error(false)
            .build();
        SlskdClient {
            api: format!("{}/api/v0", base_url.trim_end_matches('/')),
            api_key: api_key.into(),
            agent: config.into(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.api)
    }

    /// Turns slskd's answer into JSON (`Null` for an empty body), or into an error
    /// that says what to do about it.
    fn finish(&self, what: &str, answer: Result<Response<ureq::Body>, ureq::Error>) -> Result<Value> {
        let mut answer = answer.with_context(|| format!("cannot reach slskd at {}", self.api))?;
        let status = answer.status().as_u16();
        let body = answer
            .body_mut()
            .with_config()
            .limit(64 << 20)
            .read_to_string()
            .unwrap_or_default();
        if status == 401 {
            bail!("slskd rejected the API key (401). Check UNZ_SLSKD__API_KEY in .env and restart slskd");
        }
        if status >= 400 {
            let start: String = body.chars().take(300).collect();
            bail!("slskd {what} -> {status}: {start}");
        }
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&body).with_context(|| format!("slskd {what}: unexpected answer"))
    }

    fn get(&self, path: &str) -> Result<Value> {
        let answer = self.agent.get(self.url(path)).header("X-API-Key", &self.api_key).call();
        self.finish(&format!("GET {path}"), answer)
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let answer = self
            .agent
            .post(self.url(path))
            .header("X-API-Key", &self.api_key)
            .send_json(body);
        self.finish(&format!("POST {path}"), answer)
    }

    fn put(&self, path: &str) -> Result<Value> {
        let answer = self
            .agent
            .put(self.url(path))
            .header("X-API-Key", &self.api_key)
            .send_empty();
        self.finish(&format!("PUT {path}"), answer)
    }

    /// How many files and folders slskd shares, as of its last scan.
    pub fn shared(&self) -> Result<Shared> {
        Ok(Shared::from_answer(&self.get("/shares")?))
    }

    /// Asks slskd to scan the shared folders again (new files become visible to
    /// others). Fine if a scan is already running.
    pub fn rescan_shares(&self) -> Result<()> {
        match self.put("/shares") {
            Err(e) if e.to_string().contains("-> 409") => Ok(()), // already scanning
            other => other.map(drop),
        }
    }

    fn delete(&self, path: &str) -> Result<Value> {
        let answer = self
            .agent
            .delete(self.url(path))
            .header("X-API-Key", &self.api_key)
            .call();
        self.finish(&format!("DELETE {path}"), answer)
    }

    /// Version, connection to the Soulseek server, logged-in user, etc.
    pub fn application(&self) -> Result<Value> {
        self.get("/application")
    }

    /// Does slskd answer, and is it logged in to Soulseek? Without that no peer
    /// can be asked for anything.
    pub fn online(&self) -> bool {
        self.application()
            .is_ok_and(|app| app["server"]["isLoggedIn"].as_bool() == Some(true))
    }

    pub fn start_search(&self, text: &str, limits: &SearchLimits) -> Result<Search> {
        let body = json!({
            "id": uuid::Uuid::new_v4().to_string(),
            "searchText": text,
            "searchTimeout": limits.timeout_s * 1000, // milliseconds, whatever swagger says (checked on 0.26.2)
            "responseLimit": limits.response_limit,
            "fileLimit": limits.file_limit,
        });
        Ok(serde_json::from_value(self.post("/searches", &body)?)?)
    }

    pub fn get_search(&self, id: &str) -> Result<Search> {
        Ok(serde_json::from_value(self.get(&format!("/searches/{id}"))?)?)
    }

    pub fn search_responses(&self, id: &str) -> Result<Vec<SearchResponse>> {
        match self.get(&format!("/searches/{id}/responses"))? {
            Value::Null => Ok(Vec::new()),
            data => Ok(serde_json::from_value(data)?),
        }
    }

    pub fn delete_search(&self, id: &str) -> Result<()> {
        self.delete(&format!("/searches/{id}")).map(drop)
    }

    /// Runs a search to the end and returns every peer's answer. The search is
    /// removed from slskd afterwards, whether it worked or not.
    pub fn search(&self, text: &str, limits: &SearchLimits) -> Result<Vec<SearchResponse>> {
        let search = self.start_search(text, limits)?;
        let id = search.id.clone();
        let result = self.wait_for(search, limits);
        if let Err(e) = self.delete_search(&id) {
            log::debug!("could not remove search {id}: {e:#}");
        }
        result
    }

    fn wait_for(&self, mut search: Search, limits: &SearchLimits) -> Result<Vec<SearchResponse>> {
        let deadline = Instant::now() + Duration::from_secs(limits.timeout_s + 30);
        while !search.is_complete() {
            if Instant::now() > deadline {
                bail!("search {} did not complete in time", search.id);
            }
            thread::sleep(limits.poll);
            search = self.get_search(&search.id)?;
        }
        self.search_responses(&search.id)
    }

    /// Ask a peer for files: `(filename, size)` pairs from their search response.
    pub fn enqueue_download(&self, username: &str, files: &[(String, i64)]) -> Result<Value> {
        let body: Vec<Value> = files
            .iter()
            .map(|(f, size)| json!({"filename": f, "size": size}))
            .collect();
        self.post(
            &format!("/transfers/downloads/{}", segment(username)),
            &Value::from(body),
        )
    }

    /// All downloads, or one user's, as a flat list.
    pub fn downloads(&self, username: Option<&str>) -> Result<Vec<Transfer>> {
        let users = match username {
            Some(user) => match self.get(&format!("/transfers/downloads/{}", segment(user)))? {
                Value::Null => Vec::new(),
                data => vec![data],
            },
            None => match self.get("/transfers/downloads")? {
                Value::Array(users) => users,
                _ => Vec::new(),
            },
        };
        // users -> directories -> files
        let mut out = Vec::new();
        for user in &users {
            for dir in user["directories"].as_array().into_iter().flatten() {
                for file in dir["files"].as_array().into_iter().flatten() {
                    out.push(serde_json::from_value(file.clone())?);
                }
            }
        }
        Ok(out)
    }

    pub fn cancel_download(&self, username: &str, transfer_id: &str, remove: bool) -> Result<()> {
        let path = format!(
            "/transfers/downloads/{}/{transfer_id}?remove={remove}",
            segment(username)
        );
        self.delete(&path).map(drop)
    }
}

/// Percent-encodes one part of a URL path. Soulseek usernames may contain spaces,
/// slashes and other characters that would otherwise change the path.
fn segment(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// A request as the fake slskd saw it.
    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        path: String,
        api_key: String,
        body: String,
    }

    /// Starts a fake slskd on a free local port. `answer` gets each request and
    /// returns the status code and JSON to reply with. Returns the URL and the
    /// list of requests received so far.
    fn fake_slskd(answer: impl Fn(&Seen) -> (u16, Value) + Send + 'static) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut words = line.split_whitespace();
                let (method, path) = (words.next().unwrap().to_string(), words.next().unwrap().to_string());
                let (mut length, mut api_key) = (0, String::new());
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    let (name, value) = header.split_once(':').unwrap();
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.trim().parse().unwrap(),
                        "x-api-key" => api_key = value.trim().to_string(),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let request = Seen {
                    method,
                    path,
                    api_key,
                    body: String::from_utf8(body).unwrap(),
                };
                let (status, json) = answer(&request);
                log.lock().unwrap().push(request);
                let text = if json.is_null() {
                    String::new()
                } else {
                    json.to_string()
                };
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        (url, seen)
    }

    fn peer_answer() -> Value {
        json!({
            "username": "some user",
            "fileCount": 2,
            "hasFreeUploadSlot": true,
            "queueLength": 0,
            "uploadSpeed": 2_000_000,
            "files": [
                {"filename": "@@abcde\\Music\\Artist\\01 - Artist - Track (Extended Mix).flac", "size": 50_000_000,
                 "extension": "flac", "bitDepth": 16, "sampleRate": 44100, "length": 401},
                {"filename": "@@abcde\\Music\\Artist\\cover.jpg", "size": 100_000, "extension": "jpg"}
            ],
            "lockedFiles": []
        })
    }

    #[test]
    fn search_polls_until_complete_and_cleans_up() {
        let polls = Arc::new(Mutex::new(0));
        let counter = polls.clone();
        let (url, seen) = fake_slskd(move |req| match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/api/v0/searches") => {
                let body: Value = serde_json::from_str(&req.body).unwrap();
                assert_eq!(body["searchText"], "artist track");
                assert_eq!(body["searchTimeout"], 2000);
                (
                    200,
                    json!({"id": body["id"], "searchText": "artist track", "state": "InProgress"}),
                )
            }
            ("GET", path) if path.ends_with("/responses") => (200, json!([peer_answer()])),
            ("GET", _) => {
                let mut n = counter.lock().unwrap();
                *n += 1;
                let done = *n >= 2;
                let state = if done { "Completed, TimedOut" } else { "InProgress" };
                let id = req.path.split('/').nth(4).unwrap();
                (
                    200,
                    json!({"id": id, "searchText": "artist track", "state": state, "isComplete": done}),
                )
            }
            ("DELETE", _) => (204, Value::Null),
            _ => panic!("unexpected {req:?}"),
        });
        let client = SlskdClient::new(&format!("{url}/"), "key123");
        let limits = SearchLimits {
            timeout_s: 2,
            poll: Duration::ZERO,
            ..Default::default()
        };
        let responses = client.search("artist track", &limits).unwrap();

        assert_eq!(responses.len(), 1);
        let r = &responses[0];
        assert!(r.username == "some user" && r.has_free_upload_slot && r.upload_speed == 2_000_000);
        let f = &r.files[0];
        assert_eq!(
            (f.extension.as_deref(), f.bit_depth, f.sample_rate, f.length),
            (Some("flac"), Some(16), Some(44100), Some(401))
        );
        assert_eq!(*polls.lock().unwrap(), 2);
        let seen = seen.lock().unwrap();
        assert!(seen.iter().all(|r| r.api_key == "key123"));
        // the search that was started is the one removed at the end
        let created: Value = serde_json::from_str(&seen[0].body).unwrap();
        let last = seen.last().unwrap();
        assert_eq!(
            (last.method.as_str(), last.path.clone()),
            (
                "DELETE",
                format!("/api/v0/searches/{}", created["id"].as_str().unwrap())
            )
        );
    }

    #[test]
    fn downloads_are_flattened_and_the_username_encoded() {
        let (url, seen) = fake_slskd(|_| {
            (
                200,
                json!({
                    "username": "some user",
                    "directories": [{
                        "directory": "Music\\Artist",
                        "files": [{
                            "id": "t1", "username": "some user", "filename": "Music\\Artist\\a.flac", "size": 10,
                            "state": "Completed, Succeeded", "bytesTransferred": 10, "percentComplete": 100,
                            "requestedAt": "2026-12-01T10:00:00.1234567", "endedAt": "2026-12-01T10:02:00Z"
                        }]
                    }]
                }),
            )
        });
        let transfers = SlskdClient::new(&url, "k").downloads(Some("some user")).unwrap();
        assert_eq!(seen.lock().unwrap()[0].path, "/api/v0/transfers/downloads/some%20user");
        assert_eq!(transfers.len(), 1);
        let t = &transfers[0];
        assert!(t.succeeded() && t.is_complete());
        assert_eq!(
            t.requested_at.unwrap().to_rfc3339(),
            "2026-12-01T10:00:00.123456700+00:00"
        );
        assert!(t.ended_at.is_some() && t.started_at.is_none());
    }

    #[test]
    fn a_bad_api_key_gives_a_clear_error() {
        let (url, _) = fake_slskd(|_| (401, Value::Null));
        let err = SlskdClient::new(&url, "wrong").application().unwrap_err();
        assert!(format!("{err:#}").contains("API key"), "{err:#}");
    }

    #[test]
    fn an_unreachable_slskd_names_the_address() {
        // nothing listens on port 9 (discard) of this machine
        let err = SlskdClient::new("http://127.0.0.1:9", "k").application().unwrap_err();
        assert!(
            format!("{err:#}").contains("cannot reach slskd at http://127.0.0.1:9/api/v0"),
            "{err:#}"
        );
    }

    #[test]
    fn shares_are_counted_without_excluded_ones() {
        let answer = json!({"local": [
            {"id": "a", "localPath": "/music", "isExcluded": false, "directories": 12, "files": 340},
            {"id": "b", "localPath": "/more", "isExcluded": false, "directories": 2, "files": 10},
            {"id": "c", "localPath": "/music/private", "isExcluded": true, "directories": null, "files": null},
        ]});
        assert_eq!(
            Shared::from_answer(&answer),
            Shared {
                files: 350,
                folders: 14
            }
        );
        assert_eq!(Shared::from_answer(&json!({})), Shared::default());
    }

    #[test]
    fn segments_are_percent_encoded() {
        assert_eq!(segment("a b/c%ü"), "a%20b%2Fc%25%C3%BC");
        assert_eq!(segment("plain-name_1.~"), "plain-name_1.~");
    }
}
