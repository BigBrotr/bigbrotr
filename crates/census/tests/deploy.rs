//! The Compose piece of the census role, `deploy/census.yaml` (docs/spec/deploy.md#compose-yaml).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

fn read(path: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

// Property: the piece is the `census` service of the release compose.yaml, line for line: the role command, the
// memory limit that `config env` writes, its two secrets and the health check `bigbrotr health census`; it publishes
// no port. Source of truth: the `census` service in the compose.yaml block of docs/spec/deploy.md#compose-yaml, read
// from the file (its lines from `census:` to the next service, one indent level less).
#[test]
fn piece_is_the_census_service() {
    let spec = read("docs/spec/deploy.md");
    let start = spec.find("\n  census:  ").unwrap() + 1;
    let block: Vec<&str> = spec[start..]
        .lines()
        .take_while(|l| *l == spec[start..].lines().next().unwrap() || l.starts_with("    "))
        .map(|l| &l[2..])
        .collect();
    assert_eq!(block.len(), 7, "{block:?}");
    let piece = read("deploy/census.yaml");
    let lines: Vec<&str> = piece.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(lines, block);
    assert!(lines.iter().any(|l| l.contains("\"health\", \"census\"")));
    assert!(!piece.contains("ports"));
}
