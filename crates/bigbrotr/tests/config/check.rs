//! `bigbrotr config check` on files written here, in process: the shares, the origins, the refusals
//! (docs/spec/config.md). The module `check_tests` of `crates/bigbrotr/src/config/mod.rs`; the command line, its exit
//! codes and the start of collect are the process tests of `tests/config.rs`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use clap::Parser;
use serde_json::Value;

use crate::cli::{Cli, Command, ConfigCmd, Style};
use crate::config::seeds::Seeds;
use crate::doc::ConfigCheckDoc;

#[path = "../common/seed_list.rs"]
pub(crate) mod seed_list;

#[path = "outward.rs"]
mod outward;
#[path = "publish.rs"]
mod publish;
#[path = "rank.rs"]
mod rank;

/// The host of a run: the seed list and the setup variables of docs/spec/config.md#setup-gaps that are set.
struct Host<'a> {
    /// `BIGBROTR_SEEDS`; `None`: the fixture at `rate` events a day.
    list: Option<&'a Path>,
    rate: u64,
    env: &'a [(&'a str, &'a Path)],
    /// The machine (`machine`); `None`: one with 1 TB of memory.
    root: Option<&'a Path>,
}

/// The seed list fixture at 3.0 M events a day and no setup variable.
const PLAIN: Host<'static> = Host {
    list: None,
    rate: 3_000_000,
    env: &[],
    root: None,
};

/// `bigbrotr config check [--json] PATH EXTRA` as `main` runs it: its exit code and what it prints on stdout. A usage
/// error exits 2, as `main::usage`.
fn run(path: &Path, extra: &[&str], json: bool, host: &Host<'_>) -> (u8, String) {
    let mut args: Vec<OsString> = ["bigbrotr", "config", "check"].map(OsString::from).into();
    if json {
        args.push("--json".into());
    }
    args.push(path.into());
    args.extend(extra.iter().map(OsString::from));
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => return (2, e.to_string()),
    };
    let Command::Config(ConfigCmd::Check {
        file,
        strict,
        kinds,
    }) = cli.command
    else {
        panic!("not config check");
    };
    let seeds = match host.list {
        Some(list) => Seeds::load_from(Some(list.into())),
        None => Some(Ok(fixture(host.rate))),
    };
    let env = |name: &str| {
        let set = host.env.iter().find(|(key, _)| *key == name);
        set.map(|(_, value)| value.display().to_string())
    };
    let root = host.root.map_or_else(large_machine, Path::to_path_buf);
    let doc = crate::config_check(&file.unwrap(), seeds, env, &root, strict, &kinds);
    let shown = if json {
        serde_json::to_string(&doc).unwrap()
    } else {
        text(&doc, false)
    };
    (doc.exit(), shown)
}

/// The text of `doc` for people with every value (`-v`), on a terminal or in a pipe.
fn text(doc: &ConfigCheckDoc, tty: bool) -> String {
    let style = Style {
        tty,
        color: false,
        quiet: false,
        detail: true,
        cite: false,
        width: 80,
    };
    crate::render::config_check(doc, &style)
}

/// The seed list fixture at `rate` events a day, parsed once per rate.
pub(crate) fn fixture(rate: u64) -> Seeds {
    static PARSED: Mutex<BTreeMap<u64, Seeds>> = Mutex::new(BTreeMap::new());
    let mut parsed = PARSED.lock().unwrap_or_else(PoisonError::into_inner);
    let seeds = parsed
        .entry(rate)
        .or_insert_with(|| crate::config::seeds::parse(&seed_list::text(rate)).unwrap());
    seeds.clone()
}

/// The folder of the files of this test process: `TMPDIR` holds it (no `CARGO_TARGET_TMPDIR` in a unit test).
fn dir() -> PathBuf {
    std::env::temp_dir().join(format!("bigbrotr-config-{}", std::process::id()))
}

/// Writes the file `path` whole, by a rename. Every test of the screens writes the files of `references`, in one process at
/// the same time, and a write in place leaves the file empty for a moment.
fn put(path: &Path, text: &str) {
    let part = path.with_extension(format!("{:?}", std::thread::current().id()));
    std::fs::write(&part, text).unwrap();
    std::fs::rename(&part, path).unwrap();
}

/// The root folder of a machine with `available` kB of `MemAvailable` and, in the cgroup of the process, `memory.max`.
/// A machine with `total` kB of RAM, half of it free, and the limit of the cgroup of this process.
fn machine(name: &str, total: u64, limit: Option<&str>) -> PathBuf {
    let root = dir().join(format!("machine-{name}"));
    let write = |path: &str, text: String| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        put(&path, &text);
    };
    let free = total / 2;
    let info = format!("MemTotal: {total} kB\nMemAvailable: {free} kB\n");
    write("proc/meminfo", info);
    write("proc/self/cgroup", "0::/\n".into());
    if let Some(limit) = limit {
        write("sys/fs/cgroup/memory.max", format!("{limit}\n"));
    }
    root
}

/// A machine that holds every `memory` of these tests.
pub(crate) fn large_machine() -> PathBuf {
    machine("large", 1_000_000_000, None)
}

/// `config check --json` of `path`: its exit code and its document.
fn check(path: &Path, extra: &[&str]) -> (u8, Value) {
    let (code, json) = run(path, extra, true, &PLAIN);
    let doc = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{e}: {json}"));
    (code, doc)
}

/// `config check` of `path` in the text for people: its exit code and its text.
fn shown(path: &Path, extra: &[&str]) -> (u8, String) {
    run(path, extra, false, &PLAIN)
}

pub(crate) fn spec(file: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/../../docs/spec/{file}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// A file named `bigbrotr.toml` in its own folder, as an origin names it (`bigbrotr.toml:9`).
fn named(case: &str, text: &str) -> PathBuf {
    let dir = dir().join("config-named").join(case);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bigbrotr.toml");
    put(&path, text);
    path
}

/// Property: a key that the product does not read any more is refused by its name and its line, with what to do; no value
/// of it is taken in silence for what the product does today. Source of truth: the file written here.
#[test]
fn a_key_that_is_gone_is_refused() {
    let file = "[collect]\nrelays = [\"wss://relay.example.com\"]\nprovenance = \"off\"\n[resources]\nmemory = \"6GB\"\n";
    let (code, doc) = check(&named("key-gone", file), &[]);
    let errors = doc["errors"].as_array().unwrap();
    assert_eq!((code, errors.len()), (2, 1), "{doc}");
    assert_eq!(
        (&errors[0]["key"], &errors[0]["line"]),
        (&"provenance".into(), &3.into())
    );
    assert_eq!(
        errors[0]["message"],
        "unknown key `provenance` in [collect]; remove it"
    );
}
