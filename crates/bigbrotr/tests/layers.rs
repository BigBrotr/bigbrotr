//! The machine checks of docs/spec/code.md#dependency-rules.
//! Rules 1, 2, 4, 6: every crate has a row in ALLOWED and every edge between workspace crates is in it.
//! Rule 3: `core` has no I/O or async dependency, at any depth, and its source names no I/O or async item; each
//! public parser of `core` has a fuzz target that calls it.
//! Rule 5: only the writer of `store` holds an INSERT into `events` or `copy_changes`.
//! One clock (docs/spec/code.md#one-clock): only `core::clock` reads the time of the host, no statement asks an engine for it,
//! and no release build can be told another time.
//! Rule 7 (engine part): only store, query and jobs depend on an engine client (DECISIONS.md).
//! Rule 8: a short key of a pubkey or an id is a `FixedString` in every statement.
//! Dependency policy (docs/spec/code.md#dependencies): every version requirement is exact, `=x.y.z`.
//! Each member names the crates of its open v0.1 and v0.2 issues (#1046): the table MEMBER_CRATES.
//! Source of truth: the tables below (lock `plan`), not the manifests and sources they check.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

const ALLOWED: &[(&str, &[&str])] = &[
    ("bigbrotr-core", &[]),
    ("bigbrotr-net", &["bigbrotr-core"]),
    ("bigbrotr-pages", &["bigbrotr-core"]),
    ("bigbrotr-store", &["bigbrotr-core"]),
    (
        "bigbrotr-query",
        &["bigbrotr-core", "bigbrotr-pages", "bigbrotr-store"],
    ),
    (
        "bigbrotr-census",
        &["bigbrotr-core", "bigbrotr-net", "bigbrotr-store"],
    ),
    ("bigbrotr-jobs", &["bigbrotr-core", "bigbrotr-store"]),
    (
        "bigbrotr-serve",
        &[
            "bigbrotr-core",
            "bigbrotr-net",
            "bigbrotr-pages",
            "bigbrotr-query",
        ],
    ),
    ("bigbrotr-replay", &["bigbrotr-core"]),
    (
        "bigbrotr",
        &[
            "bigbrotr-core",
            "bigbrotr-net",
            "bigbrotr-pages",
            "bigbrotr-store",
            "bigbrotr-query",
            "bigbrotr-pages",
            "bigbrotr-census",
            "bigbrotr-serve",
            "bigbrotr-jobs",
        ],
    ),
];

const ENGINE_CLIENTS: &[&str] = &[
    "clickhouse",
    "tokio-postgres",
    "postgres",
    "sqlx",
    "klickhouse",
];
const ENGINE_CRATES: &[&str] = &["bigbrotr-store", "bigbrotr-query", "bigbrotr-jobs"];

fn packages() -> Vec<serde_json::Value> {
    let out = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    meta["packages"].as_array().unwrap().clone()
}

/// The normal (not dev, not build) dependencies of a package.
fn normal_deps(pkg: &serde_json::Value) -> Vec<String> {
    pkg["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["kind"].is_null())
        .map(|d| d["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn crate_edges_point_down() {
    let pkgs = packages();
    // ALLOWED also holds the crates of later releases (query, serve, jobs at v0.3, census at v0.4).
    assert!(
        pkgs.iter().any(|p| p["name"] == "bigbrotr"),
        "cargo metadata lists no workspace crates"
    );
    for pkg in &pkgs {
        let name = pkg["name"].as_str().unwrap();
        let allowed = ALLOWED
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, a)| *a)
            .unwrap_or_else(|| panic!("{name}: a new crate needs a row in ALLOWED"));
        for dep in normal_deps(pkg)
            .iter()
            .filter(|d| d.starts_with("bigbrotr"))
        {
            assert!(
                allowed.contains(&dep.as_str()),
                "{name} -> {dep} is not an allowed edge"
            );
        }
    }
}

#[test]
fn only_three_crates_know_the_engines() {
    for pkg in &packages() {
        let name = pkg["name"].as_str().unwrap();
        for dep in normal_deps(pkg) {
            if ENGINE_CLIENTS.contains(&dep.as_str()) {
                assert!(
                    ENGINE_CRATES.contains(&name),
                    "{name} depends on the engine client {dep}"
                );
            }
        }
    }
}

/// The names in a `[workspace.dependencies]` table whose version is not exact (`=x.y.z`). An entry with no
/// version (a path crate) has nothing to pin.
fn inexact_versions(manifest: &str) -> Vec<String> {
    let doc: toml::Table = manifest.parse().unwrap();
    let deps = doc["workspace"]["dependencies"].as_table().unwrap();
    let mut found = Vec::new();
    for (name, spec) in deps {
        let version = match spec {
            toml::Value::String(v) => Some(v.as_str()),
            toml::Value::Table(t) => t.get("version").and_then(|v| v.as_str()),
            _ => None,
        };
        if version.is_some_and(|v| !v.starts_with('=')) {
            found.push(name.clone());
        }
    }
    found
}

/// The dependencies of workspace crates whose requirement is not exact, as "crate -> dependency". A member that
/// names its own version instead of `workspace = true` is the other way around the one list.
fn member_ranges(pkgs: &[serde_json::Value]) -> Vec<String> {
    let mut found = Vec::new();
    for pkg in pkgs {
        for dep in pkg["dependencies"].as_array().unwrap() {
            let req = dep["req"].as_str().unwrap();
            if dep["path"].is_null() && !req.starts_with('=') {
                let (p, d) = (pkg["name"].as_str().unwrap(), dep["name"].as_str().unwrap());
                found.push(format!("{p} -> {d}"));
            }
        }
    }
    found
}

/// docs/spec/code.md#dependencies: exact versions in one list. Source of truth: the rule itself, applied to the
/// root manifest as text and to the requirements cargo metadata reports; planted ranges show that each scan finds one.
#[test]
fn workspace_versions_are_exact() {
    let manifest = std::fs::read_to_string(workspace_root().join("Cargo.toml")).unwrap();
    assert_eq!(inexact_versions(&manifest), Vec::<String>::new());
    let pkgs = packages();
    assert_eq!(member_ranges(&pkgs), Vec::<String>::new());

    let planted: String = manifest
        .lines()
        .map(|l| match l.split(" = ").next() {
            Some("tokio") => "tokio = \"1\"",
            Some("hex") => "hex = { version = \"0.4\" }",
            _ => l,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        inexact_versions(&planted),
        vec!["hex".to_owned(), "tokio".to_owned()]
    );
    let planted = serde_json::json!([{ "name": "bigbrotr-net", "dependencies": [
        { "name": "tokio", "req": "^1", "path": null },
        { "name": "bigbrotr-core", "req": "*", "path": "/x/crates/core" },
        { "name": "bytes", "req": "=1.12.2", "path": null },
    ]}]);
    assert_eq!(
        member_ranges(planted.as_array().unwrap()),
        vec!["bigbrotr-net -> tokio".to_owned()]
    );
}

/// Normal and dev lines of a member, as in `cargo metadata`: `kind` is null for a normal dependency.
const NORMAL: Option<&str> = None;
const DEV: Option<&str> = Some("dev");

/// The crates of the workspace list that the open v0.1 and v0.2 issues of each member's lanes use (#1046), so that
/// none of those issues changes Cargo.lock (lock `deps`). `crate/feature` also needs that feature on the line.
/// Source of truth: the text of the issues, read by hand; not the manifests this table checks.
const MEMBER_CRATES: &[(&str, Option<&str>, &[&str])] = &[
    // prometheus-client: the permit gauges bb_permits_* (#1030, #1283).
    ("bigbrotr-core", NORMAL, &["prometheus-client"]),
    (
        "bigbrotr-store",
        NORMAL,
        // clap: StoreCmd (#516); sha2: the ledger hash (#1047); serde, serde_json: doctor/1 (#509); tracing: the
        // epoch span (#506, #647); hex: the design of #1046.
        &["clap", "hex", "serde", "serde_json", "sha2", "tracing"],
    ),
    (
        "bigbrotr-store",
        DEV,
        // proptest: #506, #521; nostr: the oracle of scrub (#509); replay events (#509); TempDb in store's own
        // tests (#1047, #509, #521, #554, #587, #608, #610).
        &[
            "bigbrotr-replay",
            "bigbrotr-store/testkit",
            "nostr",
            "proptest",
        ],
    ),
    (
        "bigbrotr-net",
        NORMAL,
        // tracing: the session span (#504, #647); prometheus-client: bb_net metrics (#593, #588); hex: NIP-77 (#580).
        &["hex", "prometheus-client", "tracing"],
    ),
    (
        "bigbrotr-net",
        DEV,
        // proptest: #578, #580, #588, #1027, #1036; replay relays: #503, #504, #574, #579, #582, #583, #589.
        &["bigbrotr-replay", "proptest"],
    ),
    (
        "bigbrotr",
        NORMAL,
        // serde: toml and --json (#507, #549, #555); prometheus-client: the one registry (#593); sha2: the config_log
        // hash (#1703); hex: the cookie key of serve (#791), and in tests the log markers (#647).
        &["hex", "prometheus-client", "serde", "serde_json", "sha2"],
    ),
    (
        "bigbrotr",
        DEV,
        // test-dial and TempDb: #508, #555, #556, #592, #647; proptest: #575.
        &[
            "bigbrotr-net/test-dial",
            "bigbrotr-replay",
            "bigbrotr-store/testkit",
            "proptest",
        ],
    ),
    // proptest: #1035, #515.
    ("bigbrotr-replay", DEV, &["proptest"]),
];

/// The lines of `table` that no package of `pkgs` declares, as "member -> crate (kind)".
fn missing_member_lines(
    pkgs: &[serde_json::Value],
    table: &[(&str, Option<&str>, &[&str])],
) -> Vec<String> {
    let mut found = Vec::new();
    for (member, kind, crates) in table {
        let pkg = pkgs.iter().find(|p| p["name"] == *member);
        for entry in *crates {
            let (name, feature) = match entry.split_once('/') {
                Some((n, f)) => (n, Some(f)),
                None => (*entry, None),
            };
            let declared = pkg.is_some_and(|p| {
                p["dependencies"].as_array().unwrap().iter().any(|d| {
                    d["name"] == name
                        && d["kind"].as_str() == *kind
                        && feature.is_none_or(|f| {
                            d["features"].as_array().unwrap().iter().any(|x| x == f)
                        })
                })
            });
            if !declared {
                found.push(format!(
                    "{member} -> {entry} ({})",
                    kind.unwrap_or("normal")
                ));
            }
        }
    }
    found
}

/// #1046: every member names the crates its open v0.1 and v0.2 issues use. A planted removal of one line, and of
/// one feature on a line, shows that the scan finds each.
#[test]
fn members_name_their_crates() {
    let pkgs = packages();
    assert_eq!(
        missing_member_lines(&pkgs, MEMBER_CRATES),
        Vec::<String>::new()
    );

    let mut planted = pkgs.clone();
    for pkg in &mut planted {
        let name = pkg["name"].as_str().unwrap().to_owned();
        let deps = pkg["dependencies"].as_array_mut().unwrap();
        match name.as_str() {
            "bigbrotr-store" => deps.retain(|d| d["name"] != "sha2"),
            // A dev line does not give the normal line: metrics.rs is normal code.
            "bigbrotr-core" => {
                for d in deps.iter_mut() {
                    if d["name"] == "prometheus-client" {
                        d["kind"] = serde_json::json!("dev");
                    }
                }
            }
            "bigbrotr" => {
                for d in deps.iter_mut() {
                    if d["name"] == "bigbrotr-net" && d["kind"] == "dev" {
                        d["features"] = serde_json::json!([]);
                    }
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        missing_member_lines(&planted, MEMBER_CRATES),
        vec![
            "bigbrotr-core -> prometheus-client (normal)".to_owned(),
            "bigbrotr-store -> sha2 (normal)".to_owned(),
            "bigbrotr -> bigbrotr-net/test-dial (dev)".to_owned(),
        ]
    );
}

/// Rule 3: crates that do I/O or run async code. `core` must not depend on any of them.
const IO_CRATES: &[&str] = &[
    "tokio",
    "async-std",
    "smol",
    "mio",
    "socket2",
    "futures-io",
    "hyper",
    "reqwest",
    "tungstenite",
    "tokio-tungstenite",
    "clickhouse",
    "tokio-postgres",
    "postgres",
    "sqlx",
];
/// Rule 3: source text that means I/O or async code inside `core`.
const IO_TOKENS: &[&str] = &[
    "std::fs",
    "std::net",
    "std::process",
    "std::os::",
    "tokio::",
    "async fn",
    "async move",
    ".await",
    "TcpStream",
    "UdpSocket",
    "File::",
];

/// The tree as Cargo.lock resolves it for the host triple; `--locked` fails when a manifest names a crate that the
/// lock lacks. Without `--filter-platform`, cargo needs the sources of the crates of every platform (Windows ones
/// too), and `--offline` fails on a cargo cache that holds only the crates of the host.
fn resolved() -> serde_json::Value {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let version = Command::new(rustc).arg("-vV").output().unwrap();
    let version = String::from_utf8(version.stdout).unwrap();
    let host = version
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .unwrap();
    let out = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--offline", "--locked"])
        .args(["--filter-platform", host])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The crates of IO_CRATES that `member` reaches through normal edges of the resolve graph, at any depth.
fn io_crates_under(meta: &serde_json::Value, member: &str) -> Vec<String> {
    let name_of = |id: &serde_json::Value| -> String {
        let pkgs = meta["packages"].as_array().unwrap();
        let pkg = pkgs.iter().find(|p| p["id"] == *id).unwrap();
        pkg["name"].as_str().unwrap().to_owned()
    };
    let nodes = meta["resolve"]["nodes"].as_array().unwrap();
    let root = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == member)
        .unwrap()["id"]
        .clone();
    let mut seen = vec![root.clone()];
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let node = nodes.iter().find(|n| n["id"] == id).unwrap();
        for dep in node["deps"].as_array().unwrap() {
            let normal = dep["dep_kinds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| k["kind"].is_null());
            if normal && !seen.contains(&dep["pkg"]) {
                seen.push(dep["pkg"].clone());
                stack.push(dep["pkg"].clone());
            }
        }
    }
    let mut found: Vec<String> = seen
        .iter()
        .map(name_of)
        .filter(|n| IO_CRATES.contains(&n.as_str()))
        .collect();
    found.sort();
    found
}

/// Rule 3 at every depth: no crate under `core`, as Cargo.lock resolves it, is an I/O crate; `prometheus-client`
/// (#1283) brings dtoa, itoa, parking_lot and a derive macro. A planted edge from parking_lot, two levels under core,
/// to tokio shows that the walk goes past the direct dependencies.
#[test]
fn core_reaches_no_io_crate() {
    let meta = resolved();
    assert_eq!(
        io_crates_under(&meta, "bigbrotr-core"),
        Vec::<String>::new()
    );

    let id_of = |name: &str| {
        let pkgs = meta["packages"].as_array().unwrap();
        pkgs.iter().find(|p| p["name"] == name).unwrap()["id"].clone()
    };
    let (under, tokio) = (id_of("parking_lot"), id_of("tokio"));
    let mut planted = meta.clone();
    for node in planted["resolve"]["nodes"].as_array_mut().unwrap() {
        if node["id"] == under {
            node["deps"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({
                    "name": "tokio", "pkg": tokio, "dep_kinds": [{"kind": null, "target": null}]
                }));
        }
    }
    // tokio brings mio and socket2 with it.
    assert_eq!(
        io_crates_under(&planted, "bigbrotr-core"),
        vec!["mio".to_owned(), "socket2".to_owned(), "tokio".to_owned()]
    );
}

/// One `prometheus-client` in the tree: each crate registers on the one `Registry` that the app passes it
/// (docs/spec/code.md#metrics), which a second version in Cargo.lock would make a second, foreign type. Branches
/// that name the crate at the same time (#1283 in core, the metrics of net and the app) must all resolve to it.
#[test]
fn one_prometheus_client_in_the_tree() {
    let versions = |meta: &serde_json::Value| -> Vec<String> {
        let pkgs = meta["packages"].as_array().unwrap();
        pkgs.iter()
            .filter(|p| p["name"] == "prometheus-client")
            .map(|p| p["version"].as_str().unwrap().to_owned())
            .collect()
    };
    let meta = resolved();
    let found = versions(&meta);
    assert_eq!(found.len(), 1, "prometheus-client versions: {found:?}");

    // A second major version, as a dependency that pins an older client would bring.
    let mut planted = meta.clone();
    let pkgs = planted["packages"].as_array_mut().unwrap();
    let mut old = pkgs
        .iter()
        .find(|p| p["name"] == "prometheus-client")
        .unwrap()
        .clone();
    old["version"] = serde_json::json!("0.1.0");
    pkgs.push(old);
    assert_eq!(versions(&planted).len(), 2);
}

/// Rule 3, "fuzzed": each public parser of `core` (a `pub fn` of outside bytes, `&str` or `&[u8]`, that answers a
/// `Result` or an `Option`) and the target under `crates/core/fuzz/fuzz_targets/` that calls it
/// (docs/spec/code.md#fuzz).
const FUZZED: &[(&str, &str)] = &[
    ("parse", "event_parse"),
    ("decode", "nip19"),
    ("read", "nip19"),
    ("quoted", "nip19"),
    ("from_closed", "refusal_text"),
    ("from_read", "refusal_text"),
    ("from_notice", "refusal_text"),
    ("canonical", "url_canonical"),
    ("reference", "url_canonical"),
    ("of_relay_path", "url_canonical"),
    ("parse", "time_value"),
    ("month", "time_value"),
    ("parse_day", "time_value"),
    ("parse_month", "time_value"),
    ("quantity", "time_value"),
    ("named", "url_canonical"),
    ("near", "near_name"),
    ("named", "near_name"),
    ("declared", "declared_text"),
    ("field", "relay_document"),
    ("of_word", "relay_document"),
];
/// The one function of `store::lookup` that the binary calls itself: it gives a number for a notification and no document.
const LOOKUPS: &[&str] = &["silent"];
/// Rule 5: the only files that may insert into `events` or `copy_changes`: the writer, and what brings its rows back.
const WRITER_FILES: &[&str] = &[
    "crates/store/src/writer.rs",
    "crates/store/src/writer/",
    "crates/store/src/save/",
];
const RECORD_TABLES: &[&str] = &["events", "copy_changes"];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every file under `dir` with one of the extensions, as paths relative to `root`, with forward slashes.
fn files(root: &Path, dir: &str, exts: &[&str]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root.join(dir)];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries {
            let path = e.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| exts.contains(&x))
            {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    out
}

/// Code lines only: line comments and doc comments are not code.
fn code_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l))
        .filter(|(_, l)| !l.trim_start().starts_with("//"))
}

/// The time that a test tells, which a release build has not (`one_clock`): the one file of `core` that reads a file.
const TOLD: &str = "crates/core/src/clock/told.rs";

/// Rule 3 on a tree: each finding is "file:line: token".
fn core_io_findings(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for (path, text) in files(root, "crates/core/src", &["rs"]) {
        if path == TOLD {
            continue;
        }
        for (n, line) in code_lines(&text) {
            for tok in IO_TOKENS {
                if line.contains(tok) {
                    found.push(format!("{path}:{n}: {tok}"));
                }
            }
        }
    }
    found
}

/// The public parsers of `core` on a tree: (file, name) of each `pub fn` with a `&str` or `&[u8]` parameter that
/// returns a `Result` or an `Option`.
fn core_parsers(root: &Path) -> Vec<(String, String)> {
    // A parameter of outside bytes: `&str` or `&[u8]`, with or without a lifetime.
    let bytes = |param: &str| {
        let ty = param.split_once(':').map_or("", |(_, t)| t).trim();
        let ty = ty.strip_prefix('&').unwrap_or("");
        let ty = match ty.strip_prefix('\'') {
            Some(after) => after.split_once(' ').map_or("", |(_, t)| t),
            None => ty,
        };
        matches!(ty.trim(), "str" | "[u8]")
    };
    let mut found = Vec::new();
    for (path, text) in files(root, "crates/core/src", &["rs"]) {
        let code: String = code_lines(&text).map(|(_, l)| format!("{l}\n")).collect();
        for (i, _) in code.match_indices("pub fn ") {
            let rest = &code[i + "pub fn ".len()..];
            let (Some(open), Some(close)) = (rest.find('('), rest.find(')')) else {
                continue;
            };
            let name = rest[..open].split('<').next().unwrap().trim();
            let ret = rest[close + 1..].split('{').next().unwrap();
            // A parser answers whether the bytes were good: a `Result` or an `Option`; a constructor such as
            // `ProblemDoc::new` takes text but parses nothing.
            let answers = ret
                .trim()
                .strip_prefix("->")
                .is_some_and(|r| r.trim().starts_with("Result") || r.trim().starts_with("Option"));
            if answers && rest[open + 1..close].split(',').any(bytes) {
                found.push((path.clone(), name.to_owned()));
            }
        }
    }
    found.sort();
    found
}

/// Rule 3, "fuzzed", on a tree: a public parser without a row in `table`, a row without its parser, and a row whose
/// target file is missing or does not call the parser.
fn fuzz_findings(root: &Path, table: &[(&str, &str)]) -> Vec<String> {
    let parsers = core_parsers(root);
    let mut found = Vec::new();
    for (path, name) in &parsers {
        if !table.iter().any(|(p, _)| p == name) {
            found.push(format!("{path}: {name} has no row in FUZZED"));
        }
    }
    for (parser, target) in table {
        if !parsers.iter().any(|(_, n)| n == parser) {
            found.push(format!("FUZZED: {parser} is no public parser of core"));
        }
        let file = format!("crates/core/fuzz/fuzz_targets/{target}.rs");
        match std::fs::read_to_string(root.join(&file)) {
            Ok(text) if code_lines(&text).any(|(_, l)| l.contains(&format!("{parser}("))) => {}
            Ok(_) => found.push(format!("{file} does not call {parser}")),
            Err(_) => found.push(format!("{file}: no target for {parser}")),
        }
    }
    found
}

/// The statements that ask an engine for its time, to hold it against its own start, parts or errors, or the day that it
/// gives each row of the tray.
const OF_THE_ENGINE: &[&str] = &[
    "crates/store/src/lib.rs",
    "crates/store/src/ops/compact.rs",
    "crates/store/src/ops/repair.rs",
    "crates/store/src/ops/text_index.rs",
    "crates/store/src/save/out.rs",
];

/// One clock on a tree: a read of the host's time outside `core::clock`, and a statement that asks an engine for the
/// time. The `elapsed` of a `SystemTime` reads the host too: it gives a `Result`, that of an `Instant` does not. In Rust
/// a bare `now()` or `today()` is SQL: the function of ours has its module before it, or its unit in its name. Tests, the
/// fake relays and the test kit have the time of the host.
fn clock_findings(root: &Path) -> Vec<String> {
    let of_host = |line: &str| {
        let on_result = [
            "?", ".is_ok", ".is_err", ".ok()", ".unwrap", ".expect", ".map",
        ];
        let mut elapsed = line.split(".elapsed()").skip(1);
        line.contains("SystemTime::now")
            || elapsed.any(|after| on_result.iter().any(|call| after.starts_with(call)))
    };
    let of_engine = [
        "now64(",
        "yesterday()",
        "clock_timestamp()",
        "current_timestamp",
    ];
    let bare = |line: &str, call: &str| {
        line.match_indices(call).any(|(at, _)| {
            let before = &line[..at];
            !before.ends_with(|c: char| c.is_alphanumeric() || "_.:".contains(c))
                && !before.ends_with("fn ")
        })
    };
    let mut found = Vec::new();
    for (path, text) in files(root, "crates", &["rs", "sql"]) {
        let is_test = [
            "/tests/",
            "tests.rs",
            "testkit",
            "/turns.rs",
            "crates/replay/",
        ];
        if !(path.contains("/src/") || path.contains("/sql/"))
            || path.starts_with("crates/core/src/clock/")
            || is_test.iter().any(|part| path.contains(part))
        {
            continue;
        }
        let is_tests = |(at, mark): &(usize, &str)| {
            let mut after = text[at + mark.len()..].lines();
            let next = after.find(|l| !l.starts_with('#'));
            next.is_some_and(|l| l.contains("mod ") && l.ends_with('{'))
        };
        let mut marks = text.match_indices("\n#[cfg(test)]\n");
        let end = marks.find(is_tests).map_or(text.len(), |(at, _)| at);
        for (n, line) in code_lines(&text[..end]) {
            let asks_engine = ["now()", "today()"].iter().any(|call| bare(line, call))
                || of_engine.iter().any(|call| line.contains(call));
            if of_host(line) || asks_engine && !OF_THE_ENGINE.contains(&path.as_str()) {
                found.push(format!("{path}:{n}: {}", line.trim()));
            }
        }
    }
    found.sort();
    found
}

/// Rule 5 on a tree: an insert into a record table outside the writer files, as SQL text
/// (`INSERT INTO events`) or as a call of the `clickhouse` crate (`client.insert::<Row>("events")`).
fn record_insert_findings(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut sources = files(root, "crates", &["rs", "sql"]);
    // A test makes its record by hand, in a file of its own.
    sources
        .retain(|(p, _)| (p.contains("/src/") && !p.ends_with("tests.rs")) || p.contains("/sql/"));
    for (path, text) in sources {
        if WRITER_FILES.iter().any(|w| path.starts_with(w)) {
            continue;
        }
        let lower = text.to_lowercase();
        let spaced = lower.split_whitespace().collect::<Vec<_>>().join(" ");
        let packed: String = lower.split_whitespace().collect();
        for table in RECORD_TABLES {
            for name in [table.to_string(), format!("bigbrotr.{table}")] {
                let sql = format!("insert into {name}");
                for (i, _) in spaced.match_indices(&sql) {
                    let next = spaced[i + sql.len()..].chars().next();
                    if !next.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
                        found.push(format!("{path}: {sql}"));
                    }
                }
                let call = format!("(\"{name}\")");
                for (i, _) in packed.match_indices(&call) {
                    let before = &packed[i.saturating_sub(80)..i];
                    if before
                        .rsplit(';')
                        .next()
                        .is_some_and(|s| s.contains(".insert"))
                    {
                        found.push(format!("{path}: insert(\"{name}\")"));
                    }
                }
            }
        }
    }
    found
}

/// Rule 8: the files that are open in another change, each with its name. The list ends with them.
const SHORT_KEYS_LATER: &[(&str, &str)] = &[
    ("crates/query/src/event/rows.rs", "worker"),
    ("crates/query/src/short.rs", "worker"),
    ("crates/query/src/stored.rs", "worker"),
    ("crates/store/src/ops/doctor/day.rs", "save"),
    ("crates/store/src/ops/rebuild.rs", "save"),
    ("crates/store/src/testkit.rs", "save"),
    ("crates/store/src/writer/doubt.rs", "door"),
];

/// Rule 8 on a tree: a pubkey or an id that lost the zero bytes at its end, or can lose them. `toString` and a cast take them
/// off a `FixedString`; and a `FixedString` is not found among the Strings of a subquery or of a `JOIN`, such as the first
/// 4 or 8 bytes by `substring`. So Rust has a short key from `store::locator::short_key`, and a file of SQL writes
/// `toFixedString(...)` around it. `substring(x, 1, 32)` is the whole key as a `String`, and the half of a text in hex,
/// `unhex(substring(text, 1, 8))`, loses nothing. The tables are not read: there the type of the column decides.
fn short_key_findings(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut sources = files(root, "crates", &["rs", "sql"]);
    sources.retain(|(path, _)| path.contains("/src/") || path.contains("/sql/"));
    sources.retain(|(path, _)| !path.contains("tests"));
    sources.extend(files(root, "migrations/clickhouse", &["sql"]));
    sources.retain(|(path, _)| !path.ends_with("/0001_record.sql"));
    for (path, text) in sources {
        let packed: String = text
            .split(|c: char| c.is_whitespace() || c == '\\')
            .collect();
        for key in ["pubkey", "id", "author"] {
            for of in ["toString(", "reinterpretAsString("] {
                let whole = format!("{key})");
                let calls = packed
                    .match_indices(of)
                    .map(|(i, _)| &packed[i + of.len()..]);
                let args = calls.filter_map(|after| after.split_inclusive(')').next());
                let lost = args.filter(|arg| **arg == whole || arg.ends_with(&format!(".{whole}")));
                found.extend(lost.map(|arg| format!("{path}: {of}{arg}")));
            }
            for cast in ["ASString)", "::String"] {
                let end = format!("{key}{cast}");
                let casts = packed.match_indices(&end).filter(|(i, _)| {
                    let before = packed[..*i].chars().next_back();
                    before.is_some_and(|c| !c.is_alphanumeric() && c != '_')
                });
                found.extend(casts.map(|_| format!("{path}: {end}")));
            }
        }
        for (i, name) in packed
            .match_indices("substring(")
            .chain(packed.match_indices("left("))
        {
            let mut depth = 0;
            let after = &packed[i + name.len()..];
            let end = after.find(|c| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                depth < 0
            });
            let Some(args) = end.map(|end| &after[..end]) else {
                continue;
            };
            let first = if name == "left(" { "" } else { ",1" };
            if ![4, 8]
                .iter()
                .any(|n| args.ends_with(&format!("{first},{n}")))
            {
                continue;
            }
            let before = &packed[..i];
            let in_a_view = path.ends_with(".sql") && before.ends_with("toFixedString(");
            let is_a_name = before.ends_with(|c: char| c.is_alphanumeric() || c == '_');
            if !in_a_view && !is_a_name && !before.ends_with("unhex(") {
                found.push(format!("{path}: {name}{args})"));
            }
        }
    }
    found
}

/// The setting of a tree that makes a `GROUP BY` stream, where it does nothing: inside a subquery or a view. ClickHouse
/// takes it from the statement alone (docs/spec/api.md#sql-streams).
fn idle_setting_findings(root: &Path) -> Vec<String> {
    const SETTING: &str = "optimize_aggregation_in_order = ";
    let mut sources = files(root, "crates", &["rs", "sql"]);
    sources.retain(|(p, _)| p.contains("/src/") || p.contains("/sql/"));
    sources.extend(files(root, "migrations", &["sql"]));
    let mut found = Vec::new();
    for (path, text) in sources {
        for (i, _) in text.match_indices(SETTING) {
            // up to the end of the statement: that of its literal, or its semicolon
            let rest = &text[i..];
            let rest = &rest[..rest.find(['"', ';']).unwrap_or(rest.len())];
            let mut depth = 0;
            let is_in_subquery = rest.chars().any(|c| {
                depth += match c {
                    '(' => 1,
                    ')' => -1,
                    _ => 0,
                };
                depth < 0
            });
            // the schema files ask nothing: what they hold of it is in a view
            if is_in_subquery || path.starts_with("migrations/") {
                let line = text[..i].matches('\n').count() + 1;
                found.push(format!("{path}:{line}"));
            }
        }
    }
    found.sort();
    found
}

/// The lookups that a source of the binary calls beside the query core, as `lookup::relay(…)`.
fn lookup_findings(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for (path, text) in files(root, "crates/bigbrotr/src", &["rs"]) {
        if path.contains("/tests/") || path.ends_with("tests.rs") {
            continue;
        }
        for (n, line) in code_lines(&text) {
            for rest in line.split("lookup::").skip(1) {
                let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
                let (name, after) = rest.split_at(end.unwrap_or(rest.len()));
                if (after.starts_with('(') || after.starts_with("::<")) && !LOOKUPS.contains(&name)
                {
                    found.push(format!("{path}:{n}: lookup::{name}"));
                }
            }
        }
    }
    found
}

/// Each document that the binary prints comes from `query::Query`, so a command, the API and a page give one answer
/// (docs/spec/code.md, rule 4). Source of truth: the calls in the sources.
#[test]
fn doors_through_query() {
    let found = lookup_findings(&workspace_root());
    assert!(found.is_empty(), "a read past the query core: {found:?}");
}

#[test]
fn core_does_no_io() {
    for pkg in &packages() {
        if pkg["name"] == "bigbrotr-core" {
            for dep in normal_deps(pkg) {
                assert!(
                    !IO_CRATES.contains(&dep.as_str()),
                    "bigbrotr-core depends on the I/O crate {dep}"
                );
            }
        }
    }
    let found = core_io_findings(&workspace_root());
    assert!(found.is_empty(), "I/O or async code in core: {found:?}");
}

#[test]
fn the_product_has_one_clock() {
    let found = clock_findings(&workspace_root());
    assert!(
        found.is_empty(),
        "another clock than core::clock: {found:#?}"
    );
}

/// The time that a test tells is behind the feature `test-clock`, and no crate turns that on but for its tests.
#[test]
fn no_release_can_be_told_the_time() {
    const FEATURE: &str = "test-clock";
    let clock = std::fs::read_to_string(workspace_root().join("crates/core/src/clock/mod.rs"));
    let behind = format!("#[cfg(feature = \"{FEATURE}\")]\nmod told;");
    assert!(clock.unwrap().contains(&behind));
    for pkg in &packages() {
        let name = pkg["name"].as_str().unwrap();
        for (feature, turns_on) in pkg["features"].as_object().unwrap() {
            assert!(!turns_on.to_string().contains(FEATURE), "{name}: {feature}");
        }
        for dep in pkg["dependencies"].as_array().unwrap() {
            let on = dep["features"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == FEATURE);
            assert!(!on || dep["kind"] == "dev", "{name} -> {}", dep["name"]);
        }
    }
}

/// Rule 3, "fuzzed": each public parser of `core` has a fuzz target (docs/spec/code.md#fuzz). Source of truth: the
/// table FUZZED, written by hand from the parsers of outside bytes.
#[test]
fn core_parsers_are_fuzzed() {
    let found = fuzz_findings(&workspace_root(), FUZZED);
    assert!(
        found.is_empty(),
        "a parser of core without a fuzz target: {found:?}"
    );
}

#[test]
fn only_the_writer_inserts_the_record() {
    let found = record_insert_findings(&workspace_root());
    assert!(
        found.is_empty(),
        "an INSERT into the record outside store::Writer: {found:?}"
    );
}

#[test]
fn a_short_key_has_a_fixed_length() {
    let mut found = short_key_findings(&workspace_root());
    let is_later = |one: &String| {
        SHORT_KEYS_LATER
            .iter()
            .any(|(path, _)| one.starts_with(path))
    };
    found.retain(|one| !is_later(one));
    assert!(found.is_empty(), "a short key as a String: {found:?}");
}

#[test]
fn a_setting_stands_on_its_statement() {
    let found = idle_setting_findings(&workspace_root());
    assert!(
        found.is_empty(),
        "optimize_aggregation_in_order inside a subquery or a view does nothing: {found:?}"
    );
}

/// The scanners find a planted violation and pass on clean code (fixtures in a temporary tree).
#[test]
fn scanners_find_planted_violations() {
    let root = std::env::temp_dir().join(format!("layers-{}", std::process::id()));
    let write = |rel: &str, text: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "crates/core/src/lib.rs",
        "//! No I/O here: std::fs is named only in a comment.\npub fn id() -> u8 { 1 }\n",
    );
    write(
        "crates/store/src/writer.rs",
        "const Q: &str = \"INSERT INTO bigbrotr.events FORMAT RowBinary\";\n",
    );
    write(
        "crates/jobs/sql/kind_day.sql",
        "INSERT INTO bigbrotr.kind_day SELECT kind FROM (SELECT any(kind) AS kind FROM bigbrotr.events_x GROUP BY id)\n\
         SETTINGS optimize_aggregation_in_order = 1, max_block_size = 1024;\n",
    );
    write(
        "crates/core/src/event.rs",
        "pub fn parse(\n    raw: &[u8],\n) -> Result<u8, ()> { Ok(raw[0]) }\npub fn size(&self) -> &str { \"\" }\n",
    );
    write(
        "crates/core/fuzz/fuzz_targets/event_parse.rs",
        "fuzz_target!(|data: &[u8]| { let _ = parse(data); });\n",
    );
    write(
        "crates/bigbrotr/src/relay/mod.rs",
        "use bigbrotr_store::lookup::{self, RelayFilter};\nlet n = lookup::silent(store, &ids).await;\n",
    );
    let fuzzed: &[(&str, &str)] = &[("parse", "event_parse")];
    write(
        "crates/serve/src/age.rs",
        "fn now() -> SystemTime { clock::now() }\n// SystemTime::now\nlet at = self.now();\nstart.elapsed().as_secs()\n",
    );
    assert!(lookup_findings(&root).is_empty());
    assert_eq!(clock_findings(&root), Vec::<String>::new());
    assert!(core_io_findings(&root).is_empty());
    assert!(record_insert_findings(&root).is_empty());
    assert!(idle_setting_findings(&root).is_empty());
    write(
        "migrations/clickhouse/views.sql",
        "WHERE id8 = toFixedString(substring(unhex({id:String}), 1, 8), 8) AND v = unhex(substring(text, 1, 8))\n",
    );
    assert_eq!(short_key_findings(&root), Vec::<String>::new());
    write(
        "crates/query/src/planted.rs",
        "let a = \"(SELECT kind, substring(unhex(x), \\\n  1, 4) FROM t)\";\nlet b = \"left(id, 8)\";\n\
         let c = \"toString(e.pubkey), CAST(id AS String), toString(relay_id)\";\n",
    );
    assert_eq!(
        short_key_findings(&root),
        [
            "toString(e.pubkey)",
            "idASString)",
            "substring(unhex(x),1,4)",
            "left(id,8)"
        ]
        .map(|one| format!("crates/query/src/planted.rs: {one}"))
    );
    assert!(fuzz_findings(&root, fuzzed).is_empty());

    write(
        "crates/core/src/load.rs",
        "pub fn load() { let _ = std::fs::read(\"x\"); }\n",
    );
    write(
        "crates/jobs/sql/bad.sql",
        "INSERT  INTO\n  copy_changes SELECT * FROM t;\n",
    );
    write(
        "crates/core/src/nip19.rs",
        "pub fn decode<'a>(s: &'a str) -> Option<u8> { None }\npub fn new(title: &str) -> Self { Self }\n",
    );
    write(
        "crates/core/fuzz/fuzz_targets/event_parse.rs",
        "// parse(data) is named only in a comment.\nfuzz_target!(|data: &[u8]| {});\n",
    );
    write(
        "crates/bigbrotr/src/checked.rs",
        "let doc = lookup::checks(store, &url).await;\n",
    );
    write(
        "crates/store/src/held.rs",
        "const Q: &str = \"SELECT max(n) FROM (SELECT count() AS n FROM t GROUP BY id \\\n\
         SETTINGS optimize_aggregation_in_order = 1)\";\n",
    );
    write(
        "migrations/clickhouse/0001_record.sql",
        "CREATE VIEW v AS SELECT id FROM t GROUP BY id\nSETTINGS optimize_aggregation_in_order = 1;\n",
    );
    write(
        "crates/serve/src/age.rs",
        "let at = SystemTime::now();\nsince.elapsed().is_ok_and(|age| age > DAY)\n\"WHERE day = today()\"\n",
    );
    write(
        "crates/query/sql/age.sql",
        "SELECT created_at <= toUnixTimestamp(now()) FROM bigbrotr.events\n",
    );
    let clocks = clock_findings(&root);
    let idle = idle_setting_findings(&root);
    let lookups = lookup_findings(&root);
    let io = core_io_findings(&root);
    let insert_day = record_insert_findings(&root);
    let fuzz = fuzz_findings(&root, fuzzed);
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(
        fuzz,
        vec![
            "crates/core/src/nip19.rs: decode has no row in FUZZED".to_owned(),
            "crates/core/fuzz/fuzz_targets/event_parse.rs does not call parse".to_owned(),
        ]
    );
    assert_eq!(
        idle,
        [
            "crates/store/src/held.rs:2",
            "migrations/clickhouse/0001_record.sql:2"
        ]
    );
    assert_eq!(
        clocks,
        [
            "crates/query/sql/age.sql:1: SELECT created_at <= toUnixTimestamp(now()) FROM bigbrotr.events",
            "crates/serve/src/age.rs:1: let at = SystemTime::now();",
            "crates/serve/src/age.rs:2: since.elapsed().is_ok_and(|age| age > DAY)",
            "crates/serve/src/age.rs:3: \"WHERE day = today()\"",
        ]
    );
    assert_eq!(
        lookups,
        ["crates/bigbrotr/src/checked.rs:1: lookup::checks"]
    );
    assert_eq!(io, vec!["crates/core/src/load.rs:1: std::fs".to_owned()]);
    assert_eq!(
        insert_day,
        vec!["crates/jobs/sql/bad.sql: insert into copy_changes".to_owned()]
    );
}
