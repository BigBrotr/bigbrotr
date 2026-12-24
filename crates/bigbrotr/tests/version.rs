//! The line of `--version`, and wrong usage, which exits 2.
#![allow(clippy::unwrap_used)]

use std::process::Command;

/// `bigbrotr --version` with the address of an engine of `env`, on a terminal whose encoding is `locale`.
fn version(env: Option<&str>, locale: &str) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
    command
        .arg("--version")
        .env_remove("BIGBROTR_CLICKHOUSE_URL")
        .env_remove("BIGBROTR_POSTGRES_URL")
        .env_remove("TERM")
        .env("LC_ALL", locale);
    if let Some(name) = env {
        command.env(name, "http://127.0.0.1:1");
    }
    let out = command.output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap()
}

/// The number of the newest migration of `engine`.
fn newest(engine: &str) -> String {
    let dir = format!("{}/../../migrations/{engine}", env!("CARGO_MANIFEST_DIR"));
    let files = std::fs::read_dir(dir).unwrap();
    let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
    let numbers = names.filter(|n| n.starts_with(|c: char| c.is_ascii_digit()));
    numbers.max().unwrap()[..4].to_owned()
}

// Property: `--version` prints the version of the package and the target of the build; with the address of an engine,
// which an installation has, also the schema of both engines, and it asks no engine. Its first two words are the name
// and the version, which `docs/guide/guide.py` and a script read. Source of truth: docs/spec/cli.md, the version in the
// workspace manifest, the files of `migrations/`. (The commit of a build: `image::image_names_its_commit`.)
#[test]
fn long_form() {
    let name = concat!("bigbrotr ", env!("CARGO_PKG_VERSION"));
    let libc = if cfg!(target_env = "musl") {
        "musl"
    } else {
        "gnu"
    };
    let target = format!("{}-linux-{libc}", std::env::consts::ARCH);
    assert_eq!(version(None, "C.UTF-8"), format!("{name} · {target}\n"));
    let schema = format!(
        "schema ch {} pg {}",
        newest("clickhouse"),
        newest("postgres")
    );
    for engine in ["BIGBROTR_CLICKHOUSE_URL", "BIGBROTR_POSTGRES_URL"] {
        assert_eq!(
            version(Some(engine), "C.UTF-8"),
            format!("{name} · {schema} · {target}\n")
        );
    }
    assert_eq!(version(None, "C"), format!("{name} | {target}\n"));
}

#[test]
fn wrong_usage_exits_2() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("--no-such-flag")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
