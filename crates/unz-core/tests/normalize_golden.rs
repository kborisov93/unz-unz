//! The Rust parser must give exactly what the Python one gave for the same
//! titles. The expected values were recorded from the Python version's `normalize.parse` into
//! tests/fixtures/normalize_golden.json (invented names, real-world naming styles).

use serde::Deserialize;
use unz_core::normalize::parse;

#[derive(Deserialize)]
struct Input {
    title: String,
    uploader: Option<String>,
    artist_hint: Option<String>,
    duration_s: Option<f64>,
}

#[derive(Deserialize)]
struct Row {
    input: Input,
    artist: String,
    title: String,
    mix: Option<String>,
    kind: String,
    reason: Option<String>,
    key: String,
}

#[test]
fn matches_the_python_parser() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/normalize_golden.json");
    let rows: Vec<Row> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(rows.len() > 50);
    let mut failures = Vec::new();
    for row in &rows {
        let i = &row.input;
        let p = parse(&i.title, i.uploader.as_deref(), i.artist_hint.as_deref(), i.duration_s);
        let got = (&p.artist, &p.title, &p.mix, p.kind.as_str(), &p.reason, p.key());
        let want = (
            &row.artist,
            &row.title,
            &row.mix,
            row.kind.as_str(),
            &row.reason,
            row.key.clone(),
        );
        if got != want {
            failures.push(format!("{:?}\n   got  {got:?}\n   want {want:?}", i.title));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        rows.len(),
        failures.join("\n")
    );
}
