//! What the tests of `--all` share (docs/spec/cli.md#output): the walk of the binary and the same pages by hand.

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::record::{self, R};
use super::{bigbrotr, config, env, text};

pub(crate) type Env = Vec<(&'static str, String)>;

/// `n` relays, each on its own host: `wss://r001.example` is relay 1.
pub(crate) fn relays(n: u32) -> Vec<R> {
    (1..=n)
        .map(|i| R::active(i, &format!("wss://r{i:03}.example"), i, "up"))
        .collect()
}

/// A database with `n` relays that collect reads, and the environment of a command on it.
pub(crate) async fn installed(n: u32, now: i64) -> (TempDb, Env) {
    let db = record::database().await;
    let relays = relays(n);
    record::registry(&db, &relays, now).await;
    let urls: Vec<&str> = relays.iter().map(|r| r.url.as_str()).collect();
    let file = config(&db, "lists", &urls, None);
    let env = env(&db, &file).await;
    (db, env)
}

/// What `args` prints on stdout, exit 0.
pub(crate) fn printed(args: &[&str], env: &Env) -> String {
    let out = bigbrotr(args, env, "");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}: {}",
        text(&out.stderr)
    );
    text(&out.stdout)
}

/// The pages of `args --json --all`, one document a line: each has `format`, and each but the last a `next`.
pub(crate) fn pages(args: &[&str], env: &Env, format: &str) -> Vec<Value> {
    let shown = printed(&[args, &["--json", "--all"]].concat(), env);
    let pages: Vec<Value> = shown
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    for (i, page) in pages.iter().enumerate() {
        assert_eq!(page["format"], format, "{args:?}");
        assert_eq!(page["next"].is_null(), i + 1 == pages.len(), "{args:?} {i}");
    }
    pages
}

pub(crate) fn items(pages: &[Value]) -> Vec<Value> {
    pages
        .iter()
        .flat_map(|p| p["items"].as_array().unwrap().clone())
        .collect()
}

pub(crate) fn sizes(pages: &[Value]) -> Vec<usize> {
    pages
        .iter()
        .map(|p| p["items"].as_array().unwrap().len())
        .collect()
}

/// The items of `args`, one page a command, each `next` given by hand to the next one.
pub(crate) fn by_hand(args: &[&str], env: &Env) -> Vec<Value> {
    let mut all = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let next: Vec<&str> = cursor
            .iter()
            .flat_map(|c| ["--cursor", c.as_str()])
            .collect();
        let shown = printed(&[args, &["--json"], next.as_slice()].concat(), env);
        let page: Value = serde_json::from_str(&shown).unwrap();
        all.extend(page["items"].as_array().unwrap().clone());
        match page["next"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => return all,
        }
    }
}
