//! Property: the verification chain gives the held-out verdict for every message of
//! tests/acceptance/data/v0.1-events.jsonl: "admit", or the reason of the rejection.
//! Source of truth: that file, written apart from the code and signed with a test key used nowhere else.
//! Prints "vectors: <checked> checked, <wrong> wrong" for tests/acceptance/v0.1-verify.sh.

mod common;

use bigbrotr_core::verify::admit;
use bigbrotr_core::{KindPolicy, Level};

#[test]
fn vectors() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/acceptance/data/v0.1-events.jsonl"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let (mut checked, mut wrong) = (0, 0);
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        let name = v["name"].as_str().unwrap();
        let want = v["want"].as_str().unwrap();
        let raw = common::base64(v["raw_b64"].as_str().unwrap());
        let got = match admit(
            &common::received(raw),
            &KindPolicy::all(Level::Full),
            common::MAX_EVENT_SIZE,
            |_| None,
        ) {
            Ok(_) => "admit",
            Err(reject) => reject.reason(),
        };
        checked += 1;
        if got != want {
            wrong += 1;
            eprintln!("vector {name:?}: want {want}, got {got}");
        }
    }
    eprintln!("vectors: {checked} checked, {wrong} wrong");
    assert_eq!(wrong, 0);
}
