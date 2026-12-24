//! The matcher must decide exactly like the Python version did: same queries,
//! same accepted and rejected files, same scores and order. The expected output
//! was recorded from the Python version into tests/fixtures/matcher_golden.json.
//!
//! One difference is on purpose, see `BETTER_THAN_PYTHON`.

use serde_json::Value;
use unz_core::fuzz::token_set_ratio;
use unz_core::matcher::{Formats, Scored, Want, build_queries, rank, score_file};
use unz_core::slskd::{SearchFile, SearchResponse};

fn golden() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/matcher_golden.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn fixture(name: &str) -> Vec<SearchResponse> {
    let path = format!("{}/tests/fixtures/slskd/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let data: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    serde_json::from_value(data["responses"].clone()).unwrap()
}

fn want(v: &Value) -> Want {
    Want {
        artist: v["artist"].as_str().unwrap().into(),
        title: v["title"].as_str().unwrap().into(),
        mix: v["mix"].as_str().map(String::from),
        duration_s: v["duration_s"].as_f64(),
    }
}

fn formats(v: &Value) -> Formats {
    Formats {
        lossless: v["lossless"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().into())
            .collect(),
        mp3_320: v["mp3_320"].as_bool().unwrap(),
        mp3_v0: v["mp3_v0"].as_bool().unwrap(),
    }
}

/// Compares one scored file; the detail is compared as numbers (Python writes a
/// whole-number float from integer input as `0`, Rust as `0.0`).
fn check(got: &Scored, expected: &Value, context: &str) {
    let ctx = format!("{context}: {}", expected["filename"]);
    assert_eq!(
        got.file.filename,
        expected["filename"].as_str().unwrap(),
        "{ctx}: order"
    );
    assert_eq!(got.response.username, expected["username"].as_str().unwrap(), "{ctx}");
    assert_eq!(got.ext, expected["ext"].as_str().unwrap(), "{ctx}: ext");
    assert_eq!(got.reject.as_deref(), expected["reject"].as_str(), "{ctx}: reject");
    assert_eq!(got.score, expected["score"].as_f64().unwrap(), "{ctx}: score");
    let detail: serde_json::Map<String, Value> = serde_json::from_str(expected["detail"].as_str().unwrap()).unwrap();
    let keys = |m: &serde_json::Map<String, Value>| m.keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&got.detail), keys(&detail), "{ctx}: detail keys");
    for (k, v) in &detail {
        assert_eq!(got.detail[k].as_f64(), v.as_f64(), "{ctx}: detail {k}");
    }
}

#[test]
fn token_set_ratio_matches_rapidfuzz() {
    for case in golden()["token_set_ratio"].as_array().unwrap() {
        let (a, b) = (case["a"].as_str().unwrap(), case["b"].as_str().unwrap());
        let expected = case["ratio"].as_f64().unwrap();
        let got = token_set_ratio(a, b);
        assert!((got - expected).abs() < 1e-9, "{a:?} vs {b:?}: {got} != {expected}");
    }
}

#[test]
fn queries_match_python() {
    for case in golden()["queries"].as_array().unwrap() {
        let expected: Vec<String> = serde_json::from_value(case["queries"].clone()).unwrap();
        let got = build_queries(&want(&case["want"]), case["override"].as_str());
        assert_eq!(got, expected, "{}", case["want"]);
    }
}

/// Python rejected "Slowburn (Radio Edit).mp3" as "a remix/edit, the original was
/// wanted" even for a track with exactly that title. Mix words in the wanted title
/// or artist are fine now; the tests in matcher.rs cover that.
const BETTER_THAN_PYTHON: &str = "Slowburn (Radio Edit)";

#[test]
fn rankings_match_python() {
    for case in golden()["ranked"].as_array().unwrap() {
        if case["want"]["title"] == BETTER_THAN_PYTHON {
            continue;
        }
        let responses = fixture(case["fixture"].as_str().unwrap());
        let got = rank(&want(&case["want"]), &responses, &formats(&case["formats"]));
        let expected = case["results"].as_array().unwrap();
        let context = format!("{} {} {}", case["fixture"], case["want"], case["formats"]);
        assert_eq!(got.len(), expected.len(), "{context}: number of audio files");
        for (g, e) in got.iter().zip(expected) {
            check(g, e, &context);
        }
    }
}

#[test]
fn single_files_match_python() {
    for case in golden()["single"].as_array().unwrap() {
        let peer: SearchResponse = serde_json::from_value(case["peer"].clone()).unwrap();
        let file: SearchFile = serde_json::from_value(case["file"].clone()).unwrap();
        let got = score_file(&want(&case["want"]), &peer, &file, &formats(&case["formats"]));
        check(&got, &case["result"], &format!("{} {}", case["want"], case["formats"]));
    }
}
