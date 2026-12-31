//! `bigbrotr event`, the `bigbrotr relay` commands, `bigbrotr backup list`, `restore` and `upgrade` as processes on the engines of
//! compose.yaml (docs/spec/cli.md#event, docs/spec/cli.md#relay). ClickHouse is read as the reader of the test
//! database, as the CLI reads it in an installation; the rows are written with the SQL of `common/record.rs`, never
//! with product code.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "read/backup.rs"]
mod backup;
mod common;
#[path = "read/csv.rs"]
mod csv;
#[path = "read/discover.rs"]
mod discover;
#[path = "read/empty.rs"]
mod empty;
#[path = "read/event.rs"]
mod event;
#[path = "read/file_errors.rs"]
mod file_errors;
#[path = "read/meta.rs"]
mod meta;
#[path = "read/pages.rs"]
mod pages;
#[path = "read/problem.rs"]
mod problem;
#[path = "read/query.rs"]
mod query;
#[path = "read/rank.rs"]
mod rank;
#[path = "common/record.rs"]
mod record;
#[path = "read/relay.rs"]
mod relay;
#[path = "read/relay_check.rs"]
mod relay_check;
#[path = "read/relay_list.rs"]
mod relay_list;
#[path = "read/relay_sync.rs"]
mod relay_sync;
#[path = "read/restore.rs"]
mod restore;
#[path = "read/seeds.rs"]
mod seeds;
#[allow(dead_code, reason = "the tests of `net` use the rest of it")]
#[path = "../../net/tests/common/socks.rs"]
mod socks;
#[path = "read/statistics.rs"]
mod statistics;
#[path = "read/upgrade.rs"]
mod upgrade;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use bigbrotr_core::doc::QUESTIONS;
use bigbrotr_replay::{Config, Rate, Server};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use common::role::{RELAYS_AT, clickhouse_url, hosts, postgres_url, urls};
use record::{DAY, Ev, HOUR, MIN, R};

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
    let mut child = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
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
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap()
}

/// The `type` of the problem that `--json` prints on stdout.
fn problem(out: &Output) -> String {
    let doc: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}{}", text(&out.stdout), text(&out.stderr)));
    doc["type"].as_str().unwrap().to_owned()
}

/// The rows of PostgreSQL that a user transition writes, for `url`: relay, candidate and log rows.
async fn written(db: &TempDb, url: &str) -> (i64, i64, i64) {
    let row = db
        .postgres()
        .query_one(
            "SELECT (SELECT count(*) FROM relay WHERE url = $1), (SELECT count(*) FROM candidate WHERE url = $1), \
               (SELECT count(*) FROM relay_state_log)",
            &[&url],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

// Property: an id that the record does not hold exits 4 with the problem `not-found`; while a day of `id_index` is
// marked for a rebuild the same id exits 1 with `index-incomplete`, because "not found" cannot be said. `relay add` of
// one URL that rule R1 refuses (2,049 characters) exits 3 and writes no candidate. `relay block` with no answer on
// stdin, or with `--confirm` of another host, exits 2 and writes nothing; with `--confirm=<host>` the relay is
// `blocked`. Source of truth: docs/spec/cli.md#exit-codes, docs/spec/api.md#errors, docs/spec/census.md#url-rules (R1)
// and docs/spec/cli.md#relay (the confirmation), against the rows read here.
#[tokio::test]
async fn exit_codes() {
    let db = record::database().await;
    let file = config(&db, "exit", &["wss://listed.example.net"], None);
    let env = env(&db, &file).await;
    let missing = record::hex_of(9, 9);
    let out = bigbrotr(&["--json", "event", &missing], &env, "");
    assert_eq!(out.status.code(), Some(4), "{}", text(&out.stderr));
    assert_eq!(problem(&out), "/docs/problems#not-found");
    let waits = "INSERT INTO derived (tbl, done_ins, state, since, updated) \
                 VALUES ('id_index', 0, 'rebuilding', now(), now())";
    record::pg(&db, waits).await;
    let out = bigbrotr(&["--json", "event", &missing], &env, "");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(problem(&out), "/docs/problems#index-incomplete");
    let out = bigbrotr(&["event", &missing], &env, "");
    assert!(
        text(&out.stderr).contains(&format!("bigbrotr event {missing} --scan --since")),
        "{}",
        text(&out.stderr)
    );

    let long = format!("wss://relay.example.com/{}", "a".repeat(2_049 - 24));
    assert_eq!(long.chars().count(), 2_049);
    let out = bigbrotr(&["relay", "add", &long], &env, "");
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("(R1)"), "{}", text(&out.stdout));
    let candidates: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM candidate", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(candidates, 0);

    let url = "wss://spam.example.net";
    for args in [
        vec!["relay", "block", url],
        vec!["relay", "block", url, "--confirm=other.example.net"],
    ] {
        let out = bigbrotr(&args, &env, "");
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(written(&db, url).await, (0, 0, 0), "{args:?}");
    }
    let out = bigbrotr(&["relay", "block", url], &env, "");
    assert!(
        text(&out.stderr).contains(&format!(
            "bigbrotr relay block {url} --confirm=spam.example.net"
        )),
        "{}",
        text(&out.stderr)
    );
    let out = bigbrotr(
        &["relay", "block", url, "--confirm=spam.example.net"],
        &env,
        "",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let state: String = db
        .postgres()
        .query_one("SELECT state::text FROM relay WHERE url = $1", &[&url])
        .await
        .unwrap()
        .get(0);
    assert_eq!(state, "blocked");
}

// Property: a `not-found` says what does not exist: an unknown id is `event`, an unknown coordinate is `coordinate`, an
// unknown relay URL is `relay` in `relay show`, an unknown question of `stats`, also each one of a later release, is
// `question`; each exits 4. A reference that is no reference and a word that is no command exit 2 with no `what`. Source
// of truth: the row `not-found` of docs/spec/api.md#errors, and "A question of a later release" of
// docs/spec/api.md#res-stats; its names are the documents that this build does not answer.
#[tokio::test]
async fn not_found_says_what() {
    let db = record::database().await;
    let file = config(&db, "what", &["wss://listed.example.net"], None);
    let env = env(&db, &file).await;
    let id = record::hex_of(9, 9);
    let coordinate = format!("30023:{}:nothing", record::hex_of(9, 8));
    let url = "wss://no.such.example.net";
    let refused = |args: &[&str]| {
        let out = bigbrotr(&[&["--json"], args].concat(), &env, "");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code().unwrap(), doc)
    };
    let mut cases = vec![
        (vec!["event", &id], "event"),
        (vec!["event", &coordinate], "coordinate"),
        (vec!["relay", "show", url], "relay"),
        (vec!["stats", "nosuch"], "question"),
    ];
    // with every question built, the word that is no question is the whole rule
    let later = QUESTIONS.iter().filter(|question| question.built.is_none());
    let later: Vec<String> = later.map(|q| q.name.replace('_', "-")).collect();
    for question in &later {
        cases.push((vec!["stats", question, "--since", "2026-11"], "question"));
    }
    for (args, what) in &cases {
        let (code, doc) = refused(args);
        assert_eq!(code, 4, "{args:?}: {doc}");
        assert_eq!(doc["type"], "/docs/problems#not-found", "{args:?}");
        assert_eq!(doc["status"], 404, "{args:?}");
        assert_eq!(doc["what"], *what, "{args:?}");
    }
    for args in [
        &["event", "no-reference"][..],
        &["nosuch"],
        &["relay", "nosuch"],
        &["stats", "events", "nosuch"],
    ] {
        let (code, doc) = refused(args);
        assert_eq!(code, 2, "{args:?}: {doc}");
        assert_eq!(doc.get("what"), None, "{args:?}: {doc}");
    }
}

// Property: `relay show` of a relay in each case of docs/spec/census.md#reading prints the exact text of its line: a
// run of HTTP 429 with `Retry-After` shorter than 7 days whose pause is in force, a run of 8 days of HTTP 403 with
// `cf-mitigated`, 2 limited rounds in 24 h (HTTP 503 without `Retry-After` while a socket to the host was open), and a
// listed relay whose host has 40 active relays. Outside a terminal the label and the text are one tab apart
// (docs/spec/cli.md#output). Source of truth: the six lines of docs/spec/census.md#reading, copied, with the times of
// the rows written here; docs/spec/census.md#refusals and #pace for the cases.
#[tokio::test]
async fn refusal_lines() {
    let db = record::database().await;
    let now = record::now_ms();
    let mut relays = vec![
        R::active(1, "wss://p.example", 1, "up"),
        R::active(2, "wss://cf.example", 2, "up"),
        R::active(3, "wss://o.example", 3, "up"),
        R::active(4, "wss://big.example", 4, "up"),
    ];
    relays.extend((5..44).map(|n| R::active(n, &format!("wss://big.example/p{n}"), 4, "up")));
    record::registry(&db, &relays, now).await;
    record::rounds(&db, now - 15 * DAY, now).await;
    let mut rows = Vec::new();
    for (relay, days, http) in [(1, 6, 429), (2, 8, 403)] {
        let since = now - days * DAY;
        rows.extend(record::answered(relay, relay, since - HOUR));
        let mut at = since;
        while at < now - HOUR {
            let mut round = record::refused_round(relay, relay, at, http);
            if http == 403 {
                round[0].cf_mitigated = Some("challenge");
            } else {
                round[0].retry_after = Some("600");
            }
            rows.extend(round);
            at += 12 * HOUR;
        }
        let until = if relay == 1 {
            now + 10 * MIN
        } else {
            now - HOUR
        };
        record::status(&db, relay, ("refused", now - MIN), Some(since), Some(until)).await;
    }
    // 3: answered a day before, then two rounds of 503 with no Retry-After while 2 sockets to the host were open
    rows.extend(record::answered(3, 3, now - 2 * DAY));
    for at in [now - 10 * HOUR, now - 5 * HOUR] {
        let mut round = record::refused_round(3, 3, at, 503);
        round[0].host_sockets = 2;
        rows.extend(round);
    }
    record::checks(&db, &rows).await;
    let file = config(
        &db,
        "refusal",
        &[
            "wss://p.example",
            "wss://cf.example",
            "wss://o.example",
            "wss://big.example",
        ],
        None,
    );
    let env = env(&db, &file).await;
    let cases = [
        (
            "wss://p.example",
            format!(
                "refused\twaiting (rate limit) until {} (HTTP 429 with Retry-After 600)",
                record::time(now + 10 * MIN)
            ),
        ),
        (
            "wss://cf.example",
            format!(
                "refused\tblocked by the CDN's bot protection since {} (HTTP 403, cf-mitigated challenge; one \
                 connection a day)",
                record::date(now - 8 * DAY)
            ),
        ),
        (
            "wss://o.example",
            "limited\t2 rounds in 24 h: new connections fail while the sockets of this installation get answers \
             (HTTP 503 without Retry-After)"
                .to_owned(),
        ),
        (
            "wss://big.example",
            "pace\tchecked every 7.5 h, not every 30 min: host big.example has 40 active relays (the census opens at \
             most 10 new connections an hour to a host)"
                .to_owned(),
        ),
    ];
    for (url, line) in cases {
        let out = bigbrotr(&["relay", "show", url], &env, "");
        assert_eq!(out.status.code(), Some(0), "{url}: {}", text(&out.stderr));
        let shown = text(&out.stdout);
        assert!(
            shown.lines().any(|l| l == line),
            "{url}: no line {line:?} in\n{shown}"
        );
    }
}

/// The characters that no output prints raw, beyond the C0 controls that every JSON writer escapes: DEL, C1 controls
/// (U+0085, the CSI U+009B), each bidirectional and invisible character of docs/spec/security.md#output, and the
/// others of their kind that `render::inert` escapes (the Arabic letter mark, the line and paragraph separators, the
/// word joiner, the byte order mark).
const HIDDEN: &str = "\u{7f}\u{80}\u{85}\u{9b}\u{9f}\u{61c}\u{200b}\u{200c}\u{200d}\u{200e}\u{200f}\u{2028}\u{2029}\
                      \u{202a}\u{202b}\u{202c}\u{202d}\u{202e}\u{2060}\u{2066}\u{2067}\u{2068}\u{2069}\u{feff}";

/// The JSON line of `out`: one document, with no control byte but its last line feed and no character of `HIDDEN`.
fn inert_json(out: &Output) -> Value {
    let line = text(&out.stdout);
    let body = line
        .strip_suffix('\n')
        .unwrap_or_else(|| panic!("no line feed at the end: {line:?}"));
    assert!(
        !body.chars().any(|c| c.is_control() || HIDDEN.contains(c)),
        "{body:?}"
    );
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

// Property: `bigbrotr event` of an event whose content, tags and author fields hold markup, a terminal escape
// sequence, C0 and C1 controls, DEL and each bidirectional and invisible character prints no control byte but the line
// ends, and U+202E as the visible escape `\u{202e}`; `--raw` and `--json` print JSON with no control byte but the last
// line feed and none of those characters, that reads back as the same content and tags. So do `relay show --json` of
// a relay whose refused answer names that string as its `server` header, and the problem of `--json` of a usage error
// whose argument holds it. Source of truth: docs/spec/security.md#output (the fixture of `hostile_content_is_inert`
// and the test `terminal_output_is_inert`), RFC 8259 section 7 (a `\u` escape is the same character), the C0 and C1
// ranges of ECMA-48.
#[tokio::test]
async fn terminal_output_is_inert() {
    let db = record::database().await;
    let hostile = format!(
        "<script>alert(1)</script> \"><img src=x onerror=alert(1)> javascript:alert(1) \
         https://evil.example/i.png \u{1b}[31mred\u{202e}txt\u{7}bell\u{85}next\u{7f}del\ttab\r\n2nd line {HIDDEN}"
    );
    let e = Ev {
        id: record::hex_of(1, 1),
        pubkey: record::hex_of(2, 1),
        kind: 1,
        created_at: u64::try_from(record::now_ms() / 1000).unwrap() - 600,
        tags: vec![
            vec!["t".into(), format!("a\u{202e}b\u{1b}[2J{HIDDEN}")],
            vec!["client".into(), "<b>x</b>".into()],
        ],
        content: hostile.clone(),
    };
    record::event(&db, &e).await;
    let now = record::now_ms();
    let url = "wss://inert.example";
    record::registry(&db, &[R::active(1, url, 1, "up")], now).await;
    record::rounds(&db, now - 3 * HOUR, now).await;
    let mut rows = record::answered(1, 1, now - 2 * HOUR).to_vec();
    let mut refused = record::refused_round(1, 1, now - HOUR, 429);
    refused[0].retry_after = Some("600");
    refused[0].server = Some(HIDDEN);
    rows.extend(refused);
    record::checks(&db, &rows).await;
    let file = config(&db, "inert", &["wss://listed.example.net"], None);
    let env = env(&db, &file).await;
    let out = bigbrotr(&["event", &e.id], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    // Outside a terminal a tab parts the fields (docs/spec/cli.md#output); the tab of the content is an escape.
    assert!(
        !shown
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t'),
        "{shown:?}"
    );
    assert!(shown.contains("del\\u{0009}tab"), "{shown}");
    assert!(!shown.chars().any(|c| HIDDEN.contains(c)), "{shown:?}");
    assert!(shown.contains("red\\u{202e}txt"), "{shown}");
    assert!(shown.contains("\\u{001b}[31m"), "{shown}");

    let out = bigbrotr(&["event", &e.id, "--raw"], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let signed = inert_json(&out);
    assert_eq!(signed["content"], hostile);
    assert_eq!(signed["tags"][0][1], e.tags[0][1]);

    let out = bigbrotr(&["event", &e.id, "--json"], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let doc = inert_json(&out);
    assert_eq!(doc["event"]["content"], hostile);
    assert_eq!(doc["event"]["tags"][0][1], e.tags[0][1]);

    let out = bigbrotr(&["relay", "show", url, "--json"], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let doc = inert_json(&out);
    assert_eq!(doc["refused"]["answer"]["server"], HIDDEN, "{doc}");

    // The profile and the content through the read core, as text and as JSON.
    let profile = Ev {
        id: record::hex_of(1, 2),
        kind: 0,
        content: serde_json::json!({ "name": hostile, "about": hostile }).to_string(),
        ..e.clone()
    };
    record::event(&db, &profile).await;
    let key = format!("unhex('{}')", e.pubkey);
    let (at, day) = (e.created_at, e.ins());
    for sql in [
        format!("INSERT INTO author_kind SELECT {key}, arrayJoin([0, 1]), 1, {at}, {at}, {day}"),
        format!(
            "INSERT INTO current SELECT 0, {key}, '', ({at}, bitNot(unhex('{}'))), 1",
            profile.id
        ),
    ] {
        record::ch(&db, &sql).await;
    }
    record::closed(&db, day).await;
    for args in [
        &["author", &e.pubkey][..],
        &["query", "--authors", &e.pubkey],
    ] {
        let out = bigbrotr(args, &env, "");
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let shown = text(&out.stdout);
        let is_raw = |c: char| c.is_control() && c != '\n' && c != '\t' || HIDDEN.contains(c);
        assert!(!shown.chars().any(is_raw), "{shown:?}");
        assert!(shown.contains("\\u{202e}"), "{shown}");
        let out = bigbrotr(&[args, &["--json"]].concat(), &env, "");
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        assert!(inert_json(&out).to_string().contains("onerror"), "{args:?}");
    }

    let wrong = format!("--x{HIDDEN}");
    let out = bigbrotr(&["--json", "event", &e.id, &wrong], &env, "");
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    let doc = inert_json(&out);
    assert_eq!(doc["type"], "/docs/problems#usage", "{doc}");
    // clap drops the controls of an argument from its error; the bidirectional and invisible characters stay.
    assert!(
        doc["detail"]
            .as_str()
            .unwrap()
            .contains("\u{202e}\u{2060}\u{2066}"),
        "{doc}"
    );
}

// Property: `relay show --json` of a relay whose share of the bodies that no other relay gave is above 25% lists the
// alert `SeenOnNoOtherHigh` with the share and with no time of its start, which no row has, also with no live socket;
// with no share, with exactly 25%, or for a relay that collect does not read, a blocked one or one that the file does not
// name, whose last share stays in its row, it lists none. Source of
// truth: docs/spec/api.md#res-relay (`alerts`), docs/spec/flow.md#alerts, the rows written here.
#[tokio::test]
async fn show_lists_seen_on_no_other() {
    let db = record::database().await;
    let now = record::now_ms();
    let shares = [
        (1, "0.31"),
        (2, "NULL"),
        (3, "0.25"),
        (4, "0.31"),
        (5, "0.31"),
    ];
    let relays = shares.map(|(id, _)| (id, format!("wss://r{id}.example")));
    let rows: Vec<R> = relays
        .iter()
        .map(|(id, url)| R {
            state: if *id == 4 { "blocked" } else { "active" },
            ..R::active(*id, url, *id, "up")
        })
        .collect();
    record::registry(&db, &rows, now).await;
    for (id, share) in shares {
        db.postgres()
            .execute(
                &format!(
                    "INSERT INTO relay_status (relay, at, socket, attempts, seen_on_no_other) \
                     VALUES ({id}, now(), 'backoff', 3, {share})"
                ),
                &[],
            )
            .await
            .unwrap();
    }
    let others = (0..6).map(|n| format!("wss://l{n}.example.net"));
    let read = relays[..4].iter().map(|(_, url)| url.clone());
    let listed: Vec<String> = read.chain(others).collect();
    let listed: Vec<&str> = listed.iter().map(String::as_str).collect();
    let file = config(&db, "alerts", &listed, None);
    let env = env(&db, &file).await;
    let mut got = Vec::new();
    for (_, url) in &relays {
        let out = bigbrotr(&["relay", "show", url, "--json"], &env, "");
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let alerts = inert_json(&out)["alerts"].take();
        got.push(
            alerts
                .as_array()
                .unwrap()
                .iter()
                .map(|a| [&a["name"], &a["value"], &a["since_ms"]].map(Clone::clone))
                .collect::<Vec<_>>(),
        );
    }
    let fires = [
        "SeenOnNoOtherHigh".into(),
        "seen on no other 31.0%".into(),
        Value::Null,
    ];
    assert_eq!(got, [vec![fires], vec![], vec![], vec![], vec![]]);
}

// Property: `relay add <url>` validates a replay relay in the CLI process: it becomes an `active` relay with a
// `validated` log row and source `operator`, with no census running; a second add of it is `known` and writes nothing.
// `relay block` then `relay unblock` leave it `active`, as it was, with the same id. With `[resources] new_connections_per_second
// = 0`, `relay add --file` of the list exits 2 with the rule of `config check` and dials nothing. Source of truth:
// docs/spec/cli.md#relay, docs/spec/census.md#validation and #life-cycle, docs/spec/config.md#resources (1 to 1,000),
// the rows read here and the upgrade counters of the replay relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn add_block_unblock() {
    let db = TempDb::new().await;
    let net = Server::spawn_on(
        RELAYS_AT,
        Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
    )
    .await
    .unwrap();
    let listed = urls(&net);
    let url = bigbrotr_core::url::canonical(&listed[0]).unwrap();
    let list = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("read")
        .join(format!("{}-urls.txt", db.name()));
    std::fs::create_dir_all(list.parent().unwrap()).unwrap();
    std::fs::write(
        &list,
        format!("# one relay\n{}\n\n{}\n", listed[0], listed[0]),
    )
    .unwrap();
    let mut env = env(
        &db,
        &config(&db, "zero", &["wss://listed.example.net"], Some(0)),
    )
    .await;
    env.push(("BB_TEST_HOSTS", hosts(&listed)));
    let out = bigbrotr(
        &["relay", "add", "--file", list.to_str().unwrap()],
        &env,
        "",
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("new_connections_per_second"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(net.counters(0).upgrades.len(), 0);
    assert_eq!(written(&db, url.as_str()).await, (0, 0, 0));

    env[0].1 = config(&db, "add", &["wss://listed.example.net"], None)
        .display()
        .to_string();
    let out = bigbrotr(&["--json", "relay", "add", &listed[0]], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["format"], "bigbrotr.relay.add/1");
    assert_eq!(doc["items"][0]["result"], "added", "{doc}");
    assert_eq!(doc["listed"]["add"][0], url.as_str(), "{doc}");
    assert_eq!(net.counters(0).upgrades.len(), 1);
    let row = db
        .postgres()
        .query_one(
            "SELECT r.id, r.state::text, r.discovered_source, (SELECT count(*) FROM relay_state_log l \
               WHERE l.relay = r.id AND l.reason = 'validated') FROM relay r WHERE r.url = $1",
            &[&url.as_str()],
        )
        .await
        .unwrap();
    let id: i32 = row.get(0);
    let (state, source, logged): (String, String, i64) = (row.get(1), row.get(2), row.get(3));
    assert_eq!(
        (state.as_str(), source.as_str(), logged),
        ("active", "operator", 1)
    );

    let out = bigbrotr(&["--json", "relay", "add", &listed[0]], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["items"][0]["result"], "known", "{doc}");
    assert_eq!(doc["items"][0]["relay_id"], id, "{doc}");
    assert_eq!(
        net.counters(0).upgrades.len(),
        1,
        "a known relay is not dialled"
    );

    let host = url.host().to_owned();
    let out = bigbrotr(
        &["relay", "block", url.as_str(), &format!("--confirm={host}")],
        &env,
        "",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = bigbrotr(&["--json", "relay", "unblock", url.as_str()], &env, "");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (doc["state"].clone(), doc["relay_id"].clone()),
        (Value::from("active"), Value::from(id))
    );
    let row = db
        .postgres()
        .query_one(
            "SELECT id, state::text FROM relay WHERE url = $1",
            &[&url.as_str()],
        )
        .await
        .unwrap();
    let (after, state): (i32, String) = (row.get(0), row.get(1));
    assert_eq!((after, state.as_str()), (id, "active"));
    let logged: Vec<String> = db
        .postgres()
        .query(
            "SELECT reason FROM relay_state_log WHERE relay = $1 ORDER BY at, reason",
            &[&id],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(logged, ["validated", "relay-block", "relay-unblock"]);
    // a URL that is no relay: exit 4
    let out = bigbrotr(&["relay", "unblock", "wss://none.example.net"], &env, "");
    assert_eq!(out.status.code(), Some(4), "{}", text(&out.stderr));
}
