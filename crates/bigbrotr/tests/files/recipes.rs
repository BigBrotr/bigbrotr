//! The SQL of the guide, as a person copies it: on an installation as the user `reader`, and with DuckDB in the folder of an
//! export. The record is made here with SQL, for no relay sends the keys and the ids that the pages name.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_jobs::stats::run::Job;
use bigbrotr_jobs::stats::{day, rebuild};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::Full;
use bigbrotr_store::migrations::Target;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::{Installation, by_id};
use crate::common::role::postgres_url;

/// The start of 2026-11 and of 2026-12, as `created_at`: the month of the pages.
const NOV: u64 = 1_793_491_200;
const DEC: u64 = 1_796_083_200;
/// The insert days of the record: 2026-12-01 and the day after.
const DAY: u64 = 20_788;
/// The author whom the pages name. Each other key and each id is two hex digits, 32 times.
const PA: &str = "74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742";

/// By their number. The third is another address of the first.
const RELAYS: [&str; 4] = [
    "wss://one.example.com",
    "wss://two.example.com",
    "wss://one.example.net",
    "import:corpus",
];

/// The id, the kind, the author, `created_at`, the tags and the content.
type Ev = (
    &'static str,
    u16,
    &'static str,
    u64,
    &'static str,
    &'static str,
);

const EVENTS: [Ev; 20] = [
    ("10", 0, "PA", NOV + 10, "", r#"{"name":"old"}"#),
    ("11", 0, "PA", DEC + 200, "", r#"{"name":"alice"}"#),
    ("12", 3, "cc", NOV - 4_000, "['p','PA'],['p','bb']", ""),
    ("13", 1, "bb", NOV + 1_000, "", "by mistake: nsec1qqqq"),
    (
        "14",
        30_023,
        "PA",
        NOV + 2_000,
        "['d','x'],['title','What an NSEC1 is']",
        "an article",
    ),
    ("0a", 1, "bb", NOV + 3_000, "['p','PA']", "a note"),
    ("0b", 1, "cc", NOV + 3_001, "", "a note"),
    ("0c", 1, "cc", NOV + 3_002, "", "a note"),
    ("15", 1, "cc", NOV + 3_003, "['t','ferry']", "a note"),
    // cc wants everything up to this one gone, itself too, and bb its first note
    ("16", 62, "cc", NOV + 5_000, "['relay','ALL_RELAYS']", ""),
    ("17", 5, "bb", DEC + 400, "['e','13']", ""),
    ("18", 3, "bb", DEC + 500, "['p','PA'],['p','cc']", ""),
    ("19", 4, "bb", NOV + 6_000, "['p','PA']", "private"),
    // three keys that sign once, and one that does not
    ("20", 1_059, "00", NOV + 7_000, "['p','PA']", "private"),
    ("21", 1_059, "01", NOV + 7_001, "['p','PA']", "private"),
    ("22", 1_059, "02", NOV + 7_002, "['p','PA']", "private"),
    ("23", 1, "03", NOV + 8_000, "", "a note"),
    ("24", 1, "03", NOV + 8_001, "", "a note"),
    ("25", 7, "03", NOV + 8_002, "", "+"),
    // the next month, and the first kind-1 id that is no part of the sample
    ("26", 1, "dd", DEC, "", "a note"),
];

/// A row of `copy_changes`: the event, the number of the relay, the change, how it was noticed, with a login or not, and the
/// seconds after the start of 2026-12-01.
type Copy = (&'static str, u32, u16, &'static str, bool, u64);

/// Every other event was given once by the first relay, at the start of that day.
const COPIES: [Copy; 16] = [
    ("13", 1, 0, "req", false, 0),
    ("13", 2, 0, "req", false, 60),
    ("13", 4, 0, "import", false, 0),
    ("14", 1, 0, "live", false, 5),
    ("14", 3, 0, "req", false, 3),
    ("14", 2, 0, "req", false, 10),
    // the first relay gave it to anyone, then had it no more, then again; the second one after a login alone
    ("19", 1, 0, "live", false, 20),
    ("19", 1, 1, "req", false, 3_000),
    ("19", 1, 2, "req", false, 4_000),
    ("19", 2, 0, "live", true, 30),
    ("19", 4, 0, "import", false, 0),
    ("20", 2, 0, "req", false, 40),
    // the first relay listed the id alone
    ("20", 1, 0, "neg", false, 45),
    ("21", 2, 0, "live", false, 50),
    ("21", 4, 0, "import", false, 0),
    ("22", 3, 0, "live", false, 70),
];

/// Where a page says that its query runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum On {
    Both,
    Installation,
    Folder,
}

/// The rows of each query of the guide, found by its page and the start of its first line.
const ANSWERS: [(&str, &str, On, &str); 17] = [
    (
        "sql-recipes.md",
        "-- Events of 2026-11 that their author wants deleted",
        On::Both,
        "1|7|1|3\n1059|3|0|0\n0|1|0|0\n4|1|0|0\n7|1|0|0\n62|1|0|1\n30023|1|0|0",
    ),
    (
        "sql-recipes.md",
        "-- Relays that gave private kinds",
        On::Both,
        "wss://one.example.com|4|1|2026-12-01 00:00:20|2026-12-01 01:06:40\n\
         wss://one.example.com|1059|1|2026-12-01 00:01:10|2026-12-01 00:01:10\n\
         wss://two.example.com|1059|2|2026-12-01 00:00:40|2026-12-01 00:00:50",
    ),
    (
        "sql-recipes.md",
        "-- Kinds of which more than 95 %",
        On::Both,
        "1059|3|1|0.75",
    ),
    ("sql-recipes.md", "-- One note in 16", On::Both, "3|0.3333"),
    ("reference-analyses.md", "-- A01.", On::Both, "20|2|24"),
    ("reference-analyses.md", "-- A02.", On::Both, "1|1|1"),
    ("reference-analyses.md", "-- A03.", On::Both, "30023|1|1"),
    ("reference-analyses.md", "-- A04.", On::Both, "2|2"),
    (
        "reference-analyses.md",
        "-- A05.",
        On::Both,
        "{PA}|3|1793491210|1796083400\n{bb}|5|1793492200|1796083700",
    ),
    (
        "reference-analyses.md",
        "-- A06. ",
        On::Installation,
        "{PA}|2\n{bb}|1",
    ),
    (
        "reference-analyses.md",
        "-- A06, DuckDB form",
        On::Folder,
        "{PA}|2\n{bb}|1",
    ),
    (
        "reference-analyses.md",
        "-- A07.",
        On::Both,
        "{PA}|1796083400|{11}|0",
    ),
    (
        "reference-analyses.md",
        "-- A08.",
        On::Both,
        "{PA}|3\n{bb}|5",
    ),
    ("graph.md", "-- 1.", On::Folder, "{cc}|1793487200|\\N"),
    (
        "graph.md",
        "-- 2.",
        On::Folder,
        "source,target\n{bb},{PA}\n{bb},{cc}\n{cc},{PA}\n{cc},{bb}",
    ),
    ("graph.md", "-- 3.", On::Folder, "1"),
    // Its rows are those of the page "SCHEMA": a test of the schema holds them.
    ("mcp.md", "SELECT * FROM bb.help", On::Installation, ""),
];

/// The two queries of a page that make lines for an import, and the files that they write.
const LINES: [&str; 2] = ["my-archive.jsonl.zst", "lines.jsonl.zst"];

fn hex(short: &str) -> String {
    match short {
        "PA" => PA.to_owned(),
        short => short.repeat(32),
    }
}

/// `text` with the hex of each `{name}`.
fn whole(text: &str) -> String {
    let mut parts = text.split(['{', '}']);
    let mut out = parts.next().unwrap().to_owned();
    while let (Some(name), Some(rest)) = (parts.next(), parts.next()) {
        out += &hex(name);
        out += rest;
    }
    out
}

/// Every `sql` block of the guide, with its page.
fn blocks() -> Vec<(String, String)> {
    let guide = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide");
    let mut all = Vec::new();
    for file in fs::read_dir(guide).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|of| of != "md") {
            continue;
        }
        let page = path.file_name().unwrap().to_str().unwrap().to_owned();
        let text = fs::read_to_string(&path).unwrap();
        let blocks = text.split("```sql\n").skip(1);
        all.extend(blocks.map(|rest| {
            let sql = rest.split_once("```").unwrap().0.trim_end();
            (page.clone(), sql.trim_end_matches(';').to_owned())
        }));
    }
    all
}

async fn ch(db: &TempDb, sql: &str) {
    let done = db.clickhouse().query_raw(sql).execute().await;
    done.unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Writes the record, and lets the job of the day count it.
async fn fill(db: &TempDb) {
    let urls = (1..).zip(RELAYS).map(|(n, url): (u32, &str)| {
        let network = if url.starts_with("import:") {
            "import"
        } else {
            "clearnet"
        };
        format!("({n}, '{url}', '{network}', {n})")
    });
    let urls = urls.collect::<Vec<_>>().join(", ");
    ch(
        db,
        &format!("INSERT INTO relay_urls (id, url, network, host) VALUES {urls}"),
    )
    .await;
    for sql in [
        "INSERT INTO relay_of_url VALUES (3, 1, 1, now64(3), 'recipes')",
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'",
        &format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", db.name()),
        &format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    ] {
        ch(db, sql).await;
    }
    let (mut events, mut copies) = (Vec::new(), Vec::new());
    for (id, kind, author, at, tags, content) in EVENTS {
        let named = ["PA", "bb", "cc", "13"];
        let tags = named.iter().fold(tags.to_owned(), |tags, name| {
            tags.replace(&format!("'{name}'"), &format!("'{}'", hex(name)))
        });
        let given: Vec<&Copy> = COPIES.iter().filter(|copy| copy.0 == id).collect();
        let (id, author, length) = (hex(id), hex(author), content.len());
        events.push(format!(
            "({kind}, unhex('{author}'), {at}, unhex('{id}'), unhex(repeat('{id}', 2)), [{tags}], '{content}', {length}, \
              'full', {DAY})"
        ));
        let by_default = [&("", 1, 0, "req", false, 0)];
        for (_, relay, change, method, with_auth, after) in match given.as_slice() {
            [] => &by_default[..],
            given => given,
        } {
            let import = u8::from(*method == "import");
            let noticed = DAY * 86_400 + after;
            copies.push(format!(
                "({at}, unhex('{id}'), {relay}, {change}, '{method}', {with_auth}, {import}, \
                  ({DAY}, toDateTime64({noticed}, 3, 'UTC'), ''), {kind})"
            ));
        }
    }
    for (into, rows) in [
        (
            "events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day)",
            events,
        ),
        (
            "copy_changes (created_at, id, relay_url_id, change_number, method, with_auth, import_id, first, kind)",
            copies,
        ),
    ] {
        ch(
            db,
            &format!("INSERT INTO {into} VALUES {}", rows.join(", ")),
        )
        .await;
    }
    let batches = format!(
        "UPDATE collect_stop SET clean = true; \
         INSERT INTO batch (epoch, writer, w, insert_day, rows, chain_ms) \
           SELECT n * 2 + w, CASE w WHEN 0 THEN 'live' ELSE 'bulk' END, now(), n, 9, 1 \
           FROM generate_series({DAY}, {DAY} + 1) AS n, generate_series(0, 1) AS w"
    );
    db.postgres().batch_execute(&batches).await.unwrap();
    let url = postgres_url(db);
    let job = Job {
        store: db.store(),
        postgres_url: &url,
        disk_free_min: DiskFreeMin::Bytes(1),
        full: Full::Waits,
    };
    let now = UNIX_EPOCH + Duration::from_secs((DAY + 2) * 86_400 + 900);
    Box::pin(rebuild::trigger(job, now, 1_000)).await.unwrap();
    Box::pin(day::run(job, now, 1_000)).await.unwrap();
}

/// The rows of `text`, without what the two programs write differently: a zero at the end of a number or of a time, and
/// the zone of a time.
fn rows(text: &str) -> String {
    let plain = |field: &str| {
        let field = field.strip_suffix("+00").unwrap_or(field);
        let is_number = field
            .chars()
            .all(|c| c.is_ascii_digit() || "-:. ".contains(c));
        match field.contains('.') && is_number {
            true => field.trim_end_matches('0').trim_end_matches('.').to_owned(),
            false => field.to_owned(),
        }
    };
    let rows = text.lines().map(|line| {
        let fields: Vec<String> = line.split('\t').map(plain).collect();
        fields.join("|")
    });
    rows.collect::<Vec<_>>().join("\n")
}

async fn on_the_installation(db: &TempDb, user: &str, sql: &str) -> String {
    let of = Target {
        database: db.name().to_owned(),
    };
    let asked = db.clickhouse_as(user).query_raw(&of.statement(sql));
    let bytes = asked.fetch_bytes("TSVRaw").unwrap().collect().await;
    rows(std::str::from_utf8(&bytes.unwrap_or_else(|e| panic!("{sql}: {e}"))).unwrap())
}

fn in_the_folder(folder: &Path, sql: &str) -> String {
    let run = Command::new("duckdb")
        .args(["-no-agent", "-init", "views.sql", "-batch", "-noheader"])
        .args(["-list", "-separator", "\t", "-nullvalue", "\\N"])
        .args(["-c", "SET TimeZone = 'UTC'", "-c", sql])
        .current_dir(folder)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{sql}: {said}");
    rows(std::str::from_utf8(&run.stdout).unwrap())
}

/// The lines of a packed file, in the order of their ids, and the relays of each in the order of their URLs.
fn lines(file: &Path) -> Vec<Value> {
    let text = zstd::decode_all(fs::File::open(file).unwrap()).unwrap();
    let text = String::from_utf8(text).unwrap();
    in_order(
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
    )
}

fn in_order(mut lines: Vec<Value>) -> Vec<Value> {
    for line in &mut lines {
        let relays = line["relays"].as_array_mut().unwrap();
        relays.sort_by_key(|relay| relay["url"].as_str().unwrap().to_owned());
    }
    by_id(lines)
}

// Property: each SQL block of the guide runs as it stands, where its page says, and gives the right rows; no block is without
// rows here, and no rows are without a block. The two queries that make lines of tables make the lines of the export, with the
// relays and their times. Source of truth: the rows, written by hand from `EVENTS` and `COPIES`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_query_of_the_guide_gives_its_rows() {
    let here = Installation::new().await;
    fill(&here.db).await;
    let reader = here.db.reader().await;
    let (_, code) = here.doc(&["export", "--to", "tables"]);
    assert_eq!(code, Some(0));
    let folder = here.folder.join("tables");
    let blocks = blocks();
    let mut wrong = Vec::new();
    let mut ran = BTreeSet::new();
    for (page, sql) in &blocks {
        let first = sql.lines().next().unwrap();
        let of = ANSWERS
            .iter()
            .position(|(of, starts, ..)| of == page && sql.starts_with(starts));
        let Some(at) = of else {
            assert!(
                LINES.iter().any(|to| sql.contains(to)),
                "{page}: {first}: no rows"
            );
            continue;
        };
        let (_, _, on, want) = ANSWERS[at];
        assert!(ran.insert(at), "{page}: {first}: two blocks");
        let mut got = Vec::new();
        if on != On::Folder {
            got.push(on_the_installation(&here.db, &reader, sql).await);
        }
        if on != On::Installation {
            let printed = in_the_folder(&folder, sql);
            // The one that writes a file prints nothing.
            got.push(match fs::read_to_string(folder.join("edges.csv")) {
                Ok(edges) if sql.contains("edges.csv") => rows(&edges),
                _ => printed,
            });
        }
        let is_wrong = |got: &String| *got != whole(want) && !(want.is_empty() && !got.is_empty());
        wrong.extend(
            (got.into_iter().filter(is_wrong))
                .map(|got| format!("{page} {first}\n--- got\n{got}\n--- want\n{}", whole(want))),
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    assert_eq!(ran.len(), ANSWERS.len());

    let (exported, _) = here.lines(&["--with-relays"]);
    let exported = in_order(exported);
    assert_eq!(exported.len(), EVENTS.len());
    // What a person has of elsewhere: one row for each event on each relay, with the second of it.
    let theirs = "COPY (SELECT e.id, e.pubkey, e.created_at, e.kind, to_json(e.tags)::VARCHAR AS tags, e.content, e.sig, \
                               c.url AS relay, epoch(c.noticed_at)::BIGINT AS seen \
                        FROM bb.events AS e JOIN bb.copy_changes AS c ON c.id = e.id \
                        WHERE c.import_id IS NULL AND c.state <> 'not_found') \
                  TO 'copies.parquet'";
    in_the_folder(&folder, theirs);
    for to in LINES {
        let (_, sql) = blocks.iter().find(|(_, sql)| sql.contains(to)).unwrap();
        in_the_folder(&folder, sql);
        assert_eq!(lines(&folder.join(to)), exported, "{to}");
    }
}
