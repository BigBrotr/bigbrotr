//! `[rank]` and `[rank.publish]` (docs/spec/config.md#rank, docs/spec/nip85.md#enable): the seeds, the memory bound of
//! the ranking, the NIP-85 secret with its service key, and where the events go.

use super::outward::key_beside;
use super::*;

/// The file with `tables` below its `[resources]`, and its folder of secrets with `keys`.
pub(super) fn installation(case: &str, tables: &str, keys: &[(&str, &str)]) -> (PathBuf, PathBuf) {
    let path = named(
        &format!("rank-{case}"),
        &format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"6GB\"\n{tables}"
        ),
    );
    let folder = path.with_file_name(format!("rank-{case}-secrets"));
    std::fs::create_dir_all(&folder).unwrap();
    for (name, key) in keys {
        key_beside(&folder.join("x"), name, key);
    }
    (path, folder)
}

/// The document of `config check` with the secrets of `folder` and, when `db` is there, its engines, and its text on a
/// terminal.
pub(super) fn checked(
    path: &Path,
    folder: &Path,
    db: Option<&bigbrotr_store::testkit::TempDb>,
) -> (ConfigCheckDoc, String) {
    let env = |name: &str| match name {
        "BIGBROTR_SECRETS_DIR" => Some(folder.display().to_string()),
        "BIGBROTR_POSTGRES_URL" => db.map(|db| db.postgres_url()),
        "BIGBROTR_CLICKHOUSE_URL" => {
            let server = std::env::var("BB_TEST_CLICKHOUSE")
                .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
            db.map(|db| format!("{}/{}", server.trim_end_matches('/'), db.name()))
        }
        _ => None,
    };
    let seeds = Some(Ok(fixture(3_000_000)));
    let doc = crate::config_check(path, seeds, env, &large_machine(), false, &[]);
    let text = text(&doc, true);
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "{line}");
    }
    (doc, text)
}

/// The lines of the block `of`, the heading left out.
pub(super) fn block(text: &str, of: &str) -> Vec<String> {
    let lines = text.lines().skip_while(|l| *l != of).skip(1);
    lines
        .take_while(|l| l.starts_with(' '))
        .map(|l| l.trim_end().to_owned())
        .collect()
}

mod nip85 {}
