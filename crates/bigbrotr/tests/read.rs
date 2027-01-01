//! The places as commands, the `bigbrotr relay` commands, `bigbrotr backup list`, `restore` and `upgrade` as processes on the engines of
//! compose.yaml (docs/spec/cli.md#places, docs/spec/cli.md#relay). ClickHouse is read as the reader of the test
//! database, as the CLI reads it in an installation; the rows are written with the SQL of `common/record.rs`, never
//! with product code.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
#[path = "read/places.rs"]
mod places;
#[path = "common/record.rs"]
mod record;
#[path = "read/relay_check.rs"]
mod relay_check;
#[allow(dead_code, reason = "the tests of `net` use the rest of it")]
#[path = "../../net/tests/common/socks.rs"]
mod socks;

use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};

use bigbrotr_store::testkit::TempDb;

use common::role::{clickhouse_url, postgres_url};

/// The file of `-c`: `relays` as the list of `[collect] relays`.
fn config(db: &TempDb, name: &str, relays: &[&str], key: Option<u32>) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("read");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{}-{name}.toml", db.name()));
    let list: Vec<String> = relays.iter().map(|u| format!("\"{u}\"")).collect();
    let key = key.map_or(String::new(), |k| {
        format!("new_connections_per_second = {k}\n")
    });
    std::fs::write(
        &path,
        format!(
            "[collect]\nrelays = [{}]\n[resources]\nmemory = \"8GB\"\n{key}",
            list.join(", ")
        ),
    )
    .unwrap();
    path
}

/// The environment of a command on the test pair of `db`: ClickHouse as its reader, the file `config`.
async fn env(db: &TempDb, config: &std::path::Path) -> Vec<(&'static str, String)> {
    vec![
        ("BIGBROTR_CONFIG", config.display().to_string()),
        (
            "BIGBROTR_SEEDS",
            common::seeds(100_000).display().to_string(),
        ),
        (
            "BIGBROTR_CLICKHOUSE_URL",
            clickhouse_url(db, &db.reader().await),
        ),
        ("BIGBROTR_POSTGRES_URL", postgres_url(db)),
    ]
}

/// `bigbrotr args` with `env`, `stdin` on its standard input (none: the end of input at once). While the shared server
/// stalls, a read of 10 s says nothing of its answer when its time ended, so it is asked again.
fn bigbrotr(args: &[&str], env: &[(&str, String)], stdin: &str) -> Output {
    bigbrotr_in(Path::new("."), args, env, stdin)
}

/// `bigbrotr` in the folder `dir`.
fn bigbrotr_in(dir: &Path, args: &[&str], env: &[(&str, String)], stdin: &str) -> Output {
    let mut out = run(dir, args, env, stdin);
    for _ in 0..30 {
        if !text(&out.stderr).contains("the time of the request ended") {
            break;
        }
        out = run(dir, args, env, stdin);
    }
    out
}

fn run(dir: &Path, args: &[&str], env: &[(&str, String)], stdin: &str) -> Output {
    let mut child = started(dir, args, env);
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn started(dir: &Path, args: &[&str], env: &[(&str, String)]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(args)
        .current_dir(dir)
        .env_remove("BIGBROTR_CLICKHOUSE_URL")
        .env_remove("BIGBROTR_POSTGRES_URL")
        .env_remove("BIGBROTR_CONFIG")
        .env_remove("BIGBROTR_SEEDS")
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap()
}
