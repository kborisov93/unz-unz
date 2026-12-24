//! The user's own sound tags ("Hypnotic", "Driving", "Broken beat"...),
//! taught by example.
//!
//! Tag a few tracks, and the app learns what they have in common from their
//! embeddings (the 1280 numbers the model gives each track): the average of
//! the examples (a "prototype"). Tracks close to it get the tag as a
//! *suggestion*; saying yes or no to it becomes one more example. Feel words in the uploaders' genres ("Techno (Raw / Deep /
//! Hypnotic)") give the first examples.
//!
//! A tag on a track has an origin:
//! - `user`: the user said it fits;
//! - `no`: the user said it doesn't (an example of what the tag isn't);
//! - `genre`: the file's old genre said so (counts like `user`);
//! - `suggested`: the model thinks it fits (with its score);
//! - `heard`: one of the sounds the app knows by itself (see `ears`). These aren't
//!   stored here but with the file, and added when tags are read (`with_heard`).

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension as _, params};

use super::ears::HeardSound;
use super::from_blob;
use super::model::EMBEDDING;
use crate::db::{format_time, now};

/// Words in a genre tag that become sound tags.
pub const SEED_WORDS: &[(&str, &str)] = &[
    ("hypnotic", "Hypnotic"),
    ("driving", "Driving"),
    ("peak time", "Peak Time"),
    ("raw", "Raw"),
    ("deep", "Deep"),
    ("minimal", "Minimal"),
    ("acid", "Acid"),
];

/// Examples a tag needs before it suggests anything.
pub const MIN_EXAMPLES: usize = 3;
/// At most this many suggestions per tag at a time, the surest first.
const MAX_SUGGESTIONS: usize = 30;

/// One tag on one track.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackTag {
    pub tag: String,
    /// "user", "no", "genre", "suggested" or "heard".
    pub origin: String,
    pub score: Option<f32>,
    /// Where in the track it's clearest, for what was heard.
    pub at_s: Option<f64>,
}

impl TrackTag {
    /// The tag counts (not a "no", not a mere suggestion).
    pub fn applies(&self) -> bool {
        matches!(self.origin.as_str(), "user" | "genre" | "heard")
    }
}

/// A tag and how it's doing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagInfo {
    pub name: String,
    /// Tracks it applies to (user and genre).
    pub examples: usize,
    pub nos: usize,
    pub suggested: usize,
}

fn canonical(path: &str) -> String {
    dunce::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}

/// The track whose file this is.
pub fn track_of_file(conn: &Connection, path: &Path) -> Result<Option<i64>> {
    let want = canonical(&path.to_string_lossy());
    let mut stmt = conn.prepare("SELECT id, local_path FROM tracks WHERE local_path IS NOT NULL")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, local) = row?;
        if canonical(&local) == want {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// Every track's embedding, for the tracks whose files have been heard.
pub fn embeddings(conn: &Connection) -> Result<HashMap<i64, Vec<f32>>> {
    let mut stmt = conn.prepare("SELECT id, local_path FROM tracks WHERE local_path IS NOT NULL")?;
    let tracks: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut get = conn.prepare("SELECT embedding FROM file_analysis WHERE path = ?1 AND embedding IS NOT NULL")?;
    let mut out = HashMap::new();
    for (id, local) in tracks {
        let blob: Option<Vec<u8>> = get.query_row([canonical(&local)], |r| r.get(0)).optional()?;
        if let Some(blob) = blob {
            let e = from_blob(&blob);
            if e.len() == EMBEDDING {
                out.insert(id, e);
            }
        }
    }
    Ok(out)
}

fn ensure_tag(conn: &Connection, name: &str) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO sound_tags (name, created_at) VALUES (?1, ?2)",
        params![name, format_time(now())],
    )?;
    Ok(())
}

/// Sets a tag's origin on a track (replacing a suggestion or an earlier answer).
fn put(conn: &Connection, track_id: i64, tag: &str, origin: &str, score: Option<f32>) -> Result<()> {
    conn.execute(
        "INSERT INTO track_sound_tags (track_id, tag, origin, score, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (track_id, tag) DO UPDATE SET origin = excluded.origin, score = excluded.score,
             updated_at = excluded.updated_at",
        params![track_id, tag, origin, score.map(f64::from), format_time(now())],
    )?;
    Ok(())
}

/// Feel words in the file's genre ("Techno (Raw / Deep / Hypnotic)") become
/// tags on its track, unless the user already answered for that tag.
pub fn seed_from_genre(conn: &Connection, track_id: i64, path: &Path) -> Result<Vec<&'static str>> {
    let tags: Option<String> = conn
        .query_row(
            "SELECT tags FROM library_files WHERE path = ?1",
            [canonical(&path.to_string_lossy())],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let genre = tags
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("genre").and_then(|g| g.as_str()).map(str::to_lowercase))
        .unwrap_or_default();
    let mut seeded = Vec::new();
    for (word, tag) in SEED_WORDS {
        if !genre.contains(word) {
            continue;
        }
        ensure_tag(conn, tag)?;
        let answered: Option<String> = conn
            .query_row(
                "SELECT origin FROM track_sound_tags WHERE track_id = ?1 AND tag = ?2",
                params![track_id, tag],
                |r| r.get(0),
            )
            .optional()?;
        if answered.is_none_or(|o| o == "suggested") {
            put(conn, track_id, tag, "genre", None)?;
            seeded.push(*tag);
        }
    }
    Ok(seeded)
}

/// The user says a tag fits a track (`yes`) or doesn't; the tag learns from it.
pub fn answer(conn: &Connection, track_id: i64, tag: &str, yes: bool) -> Result<()> {
    let tag = tag.trim();
    if tag.is_empty() {
        return Ok(());
    }
    ensure_tag(conn, tag)?;
    put(conn, track_id, tag, if yes { "user" } else { "no" }, None)?;
    train(conn, tag)?;
    Ok(())
}

/// Takes a tag off a track without saying it doesn't fit.
pub fn forget(conn: &Connection, track_id: i64, tag: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM track_sound_tags WHERE track_id = ?1 AND tag = ?2",
        params![track_id, tag],
    )?;
    train(conn, tag)?;
    Ok(())
}

/// Removes a tag everywhere.
pub fn delete(conn: &Connection, tag: &str) -> Result<()> {
    conn.execute("DELETE FROM track_sound_tags WHERE tag = ?1", [tag])?;
    conn.execute("DELETE FROM sound_tags WHERE name = ?1", [tag])?;
    Ok(())
}

/// Adds the sounds heard in the file to a track's tags. What the user said about a
/// sound (or the genre) goes first, a mere suggestion doesn't.
pub fn with_heard(mut tags: Vec<TrackTag>, heard: &[HeardSound]) -> Vec<TrackTag> {
    let mut all: Vec<TrackTag> = Vec::new();
    for sound in heard {
        let known = tags.iter().position(|t| t.tag.eq_ignore_ascii_case(&sound.name));
        if let Some(i) = known {
            if tags[i].origin != "suggested" {
                continue;
            }
            tags.remove(i);
        }
        all.push(TrackTag {
            tag: sound.name.clone(),
            origin: "heard".into(),
            score: Some(sound.sure),
            at_s: sound.at_s,
        });
    }
    // after the user's own, before suggestions and noes
    let at = tags.iter().position(|t| !t.applies()).unwrap_or(tags.len());
    tags.splice(at..at, all);
    tags
}

/// The tags on a track: the ones that apply first, then suggestions (surest first).
pub fn of_track(conn: &Connection, track_id: i64) -> Result<Vec<TrackTag>> {
    let mut stmt = conn.prepare(
        "SELECT tag, origin, score FROM track_sound_tags WHERE track_id = ?1
         ORDER BY origin = 'suggested', origin = 'no', score DESC, tag",
    )?;
    let rows = stmt.query_map([track_id], |r| {
        Ok(TrackTag {
            tag: r.get(0)?,
            origin: r.get(1)?,
            score: r.get::<_, Option<f64>>(2)?.map(|s| s as f32),
            at_s: None,
        })
    })?;
    let tags = rows.collect::<rusqlite::Result<_>>()?;
    let file: Option<String> = conn
        .query_row("SELECT local_path FROM tracks WHERE id = ?1", [track_id], |r| r.get(0))
        .optional()?
        .flatten();
    let heard = match file {
        Some(file) => super::stored(conn, &file)?.unwrap_or_default().sounds,
        None => Vec::new(),
    };
    Ok(with_heard(tags, &heard))
}

/// Every tag, with its counts.
pub fn all(conn: &Connection) -> Result<Vec<TagInfo>> {
    let mut stmt = conn.prepare(
        "SELECT s.name,
                count(CASE WHEN t.origin IN ('user', 'genre') THEN 1 END),
                count(CASE WHEN t.origin = 'no' THEN 1 END),
                count(CASE WHEN t.origin = 'suggested' THEN 1 END)
         FROM sound_tags s LEFT JOIN track_sound_tags t ON t.tag = s.name
         GROUP BY s.name ORDER BY lower(s.name)",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(TagInfo {
            name: r.get(0)?,
            examples: r.get::<_, i64>(1)? as usize,
            nos: r.get::<_, i64>(2)? as usize,
            suggested: r.get::<_, i64>(3)? as usize,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// ------------------------------------------------------------ learning

/// A tag's "prototype": the average direction of its examples, minus a bit of
/// the average direction of the tracks the user said it doesn't fit. A track's
/// score is how close its own direction is (cosine similarity, -1 to 1).
#[derive(Debug, Clone)]
pub struct Prototype {
    pub weights: Vec<f32>,
}

impl Prototype {
    pub fn score(&self, x: &[f32]) -> f32 {
        let n = norm(x);
        self.weights.iter().zip(x).map(|(w, v)| w * v).sum::<f32>() / n
    }
}

fn norm(x: &[f32]) -> f32 {
    x.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-9)
}

/// The average of the examples' directions, as one unit-length direction.
fn centroid(rows: &[&[f32]]) -> Vec<f32> {
    let d = rows.first().map_or(0, |r| r.len());
    let mut c = vec![0f32; d];
    for row in rows {
        let n = norm(row);
        for (c, v) in c.iter_mut().zip(*row) {
            *c += v / n;
        }
    }
    let n = norm(&c);
    c.iter_mut().for_each(|v| *v /= n);
    c
}

/// How much the "no" examples push away.
const NO_WEIGHT: f32 = 0.5;

/// A prototype from examples of what the tag is (`yes`) and isn't (`no`).
pub fn prototype(yes: &[&[f32]], no: &[&[f32]]) -> Prototype {
    let mut weights = centroid(yes);
    if !no.is_empty() {
        for (w, n) in weights.iter_mut().zip(centroid(no)) {
            *w -= NO_WEIGHT * n;
        }
    }
    Prototype { weights }
}

/// Learns a tag from its examples and suggests it for the tracks that fit
/// best. Returns how many tracks it's suggested for. Needs `MIN_EXAMPLES`.
///
/// Why a prototype and not a trained classifier: with a handful of examples
/// and 1280 numbers each, a logistic regression learns the examples by heart
/// and finds nothing in other tracks (tried: it ranked unseen examples barely
/// better than chance, AUC 0.62, where the prototype got 0.82 with three
/// examples and 0.89 with five).
pub fn train(conn: &Connection, tag: &str) -> Result<usize> {
    conn.execute(
        "DELETE FROM track_sound_tags WHERE tag = ?1 AND origin = 'suggested'",
        [tag],
    )?;
    let mut stmt = conn.prepare("SELECT track_id, origin FROM track_sound_tags WHERE tag = ?1")?;
    let labels: HashMap<i64, String> = stmt
        .query_map([tag], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let embeddings = embeddings(conn)?;
    let pick = |origins: &[&str]| -> Vec<&[f32]> {
        let mut ids: Vec<&i64> = labels
            .iter()
            .filter(|(id, o)| origins.contains(&o.as_str()) && embeddings.contains_key(id))
            .map(|(id, _)| id)
            .collect();
        ids.sort_unstable();
        ids.into_iter().map(|id| embeddings[id].as_slice()).collect()
    };
    let (yes, no) = (pick(&["user", "genre"]), pick(&["no"]));
    if yes.len() < MIN_EXAMPLES {
        conn.execute(
            "UPDATE sound_tags SET weights = NULL, threshold = NULL, trained_at = NULL WHERE name = ?1",
            [tag],
        )?;
        return Ok(0);
    }

    // how close each example is to the others: a track that has the tag
    // scores about like that (tracks of one genre are all fairly close, so
    // the bar is the middle example, not the furthest)
    let mut own: Vec<f32> = (0..yes.len())
        .map(|i| {
            let others: Vec<&[f32]> = (0..yes.len()).filter(|&j| j != i).map(|j| yes[j]).collect();
            prototype(&others, &no).score(yes[i])
        })
        .collect();
    own.sort_by(f32::total_cmp);
    let threshold = own[own.len() / 2];

    let model = prototype(&yes, &no);
    conn.execute(
        "UPDATE sound_tags SET weights = ?1, threshold = ?2, trained_at = ?3 WHERE name = ?4",
        params![
            super::to_blob(&model.weights),
            threshold as f64,
            format_time(now()),
            tag
        ],
    )?;

    let mut scored: Vec<(i64, f32)> = embeddings
        .iter()
        .filter(|(id, _)| !labels.contains_key(id))
        .map(|(id, e)| (*id, model.score(e)))
        .filter(|(_, s)| *s >= threshold)
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    // a few at a time: each answer makes the next ones better
    scored.truncate(MAX_SUGGESTIONS.min(2 * yes.len() + 2));
    for (id, score) in &scored {
        put(conn, *id, tag, "suggested", Some(*score))?;
    }
    log::debug!(
        "{tag}: examples score {own:?}; {} suggested from {threshold:.3}",
        scored.len()
    );
    Ok(scored.len())
}

/// A tag's prototype and the score from which it suggests.
fn load_model(conn: &Connection, tag: &str) -> Result<Option<(Prototype, f32)>> {
    let row: Option<(Option<Vec<u8>>, Option<f64>)> = conn
        .query_row(
            "SELECT weights, threshold FROM sound_tags WHERE name = ?1",
            [tag],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((Some(w), Some(t))) => Some((Prototype { weights: from_blob(&w) }, t as f32)),
        _ => None,
    })
}

/// Suggests the learned tags for one (newly heard) track.
pub fn score_track(conn: &Connection, track_id: i64) -> Result<()> {
    let embeddings = embeddings(conn)?;
    let Some(x) = embeddings.get(&track_id) else {
        return Ok(());
    };
    let names: Vec<String> = conn
        .prepare("SELECT name FROM sound_tags WHERE weights IS NOT NULL")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for tag in names {
        let answered: Option<String> = conn
            .query_row(
                "SELECT origin FROM track_sound_tags WHERE track_id = ?1 AND tag = ?2",
                params![track_id, tag],
                |r| r.get(0),
            )
            .optional()?;
        if answered.as_deref().is_some_and(|o| o != "suggested") {
            continue;
        }
        if let Some((model, threshold)) = load_model(conn, &tag)? {
            let score = model.score(x);
            if score >= threshold {
                put(conn, track_id, &tag, "suggested", Some(score))?;
            }
        }
    }
    Ok(())
}

/// Tracks that sound most like this one: closest embeddings (cosine), best first.
pub fn more_like_this(conn: &Connection, track_id: i64, n: usize) -> Result<Vec<(i64, f32)>> {
    let embeddings = embeddings(conn)?;
    let Some(me) = embeddings.get(&track_id) else {
        return Ok(Vec::new());
    };
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    let my_norm = norm(me);
    let mut out: Vec<(i64, f32)> = embeddings
        .iter()
        .filter(|(id, _)| **id != track_id)
        .map(|(id, e)| {
            let dot: f32 = me.iter().zip(e).map(|(a, b)| a * b).sum();
            (*id, dot / (my_norm * norm(e)))
        })
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    out.truncate(n);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_near_the_examples_scores_higher_than_one_far_away() {
        let yes: Vec<Vec<f32>> = vec![vec![1.0, 0.1, 0.0], vec![0.9, 0.0, 0.1], vec![1.0, 0.0, 0.0]];
        let yes: Vec<&[f32]> = yes.iter().map(Vec::as_slice).collect();
        let model = prototype(&yes, &[]);
        let near = model.score(&[2.0, 0.1, 0.1]); // the length doesn't matter, the direction does
        let far = model.score(&[0.0, 1.0, 0.0]);
        assert!(near > 0.95 && far < 0.2, "near {near}, far {far}");
    }

    #[test]
    fn a_no_pushes_its_kind_down() {
        let yes = [[1.0f32, 1.0, 0.0]];
        let no = [[1.0f32, 0.0, 0.0]];
        let yes: Vec<&[f32]> = yes.iter().map(|r| r.as_slice()).collect();
        let no: Vec<&[f32]> = no.iter().map(|r| r.as_slice()).collect();
        let plain = prototype(&yes, &[]);
        let taught = prototype(&yes, &no);
        let like_the_no = [1.0f32, 0.2, 0.0];
        assert!(taught.score(&like_the_no) < plain.score(&like_the_no));
    }

    #[test]
    fn heard_sounds_join_the_tags_unless_the_user_said_otherwise() {
        let tag = |name: &str, origin: &str| TrackTag {
            tag: name.into(),
            origin: origin.into(),
            score: None,
            at_s: None,
        };
        let heard = ["Acid", "Hoover", "Vocal", "Piano"].map(|name| HeardSound {
            name: name.into(),
            sure: 0.8,
            at_s: Some(60.0),
        });
        let tags = with_heard(
            vec![
                tag("Hypnotic", "user"),
                tag("acid", "genre"),
                tag("Piano", "suggested"),
                tag("Hoover", "no"),
            ],
            &heard,
        );
        let applying: Vec<_> = tags.iter().filter(|t| t.applies()).map(|t| t.tag.as_str()).collect();
        assert_eq!(applying, ["Hypnotic", "acid", "Vocal", "Piano"]);
        assert!(!tags.iter().any(|t| t.origin == "suggested"));
    }
}
