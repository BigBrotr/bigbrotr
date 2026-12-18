//! The entry point of `config env` (docs/spec/cli.md#short-commands): the command tree sends it to
//! `deploy::config_env`, whose work is #559.

use std::process::Command;

use serde_json::Value;

// Property: `bigbrotr config env` reaches `deploy::config_env`: the problem names that command and no other, and
// nothing in the working folder changes. Source of truth: the title that `deploy::config_env` alone gives
// ("bigbrotr config env is not in this build") and the listing of an empty folder before and after.
#[test]
fn config_env_reaches_deploy() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("config-env-entry");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["config", "env", "--json"])
        .current_dir(&dir)
        .env_remove("BIGBROTR_CONFIG")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["title"], "bigbrotr config env is not in this build");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}
