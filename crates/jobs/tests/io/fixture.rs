//! One small record with every kind of row that an export writes, and the readers of a folder. The values are chosen
//! here; the tests state their expected rows from them and from the rules of docs/spec/data.md, never from an export.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use bigbrotr_core::Kind;
use bigbrotr_core::sign::{Signer, Template};
use bigbrotr_jobs::io::Error;
use bigbrotr_jobs::io::export::{Done, ExportCmd, Run, Said};
use bigbrotr_jobs::io::folder::{Form, Manifest};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::pg::rows::derived::{self, Derived, State};
use bigbrotr_store::pg::rows::governor::{self, Bulk, Governor, Guard, Live};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use nostr::prelude::FromBech32 as _;

const DAY_S: u64 = 86_400;
/// The insert days: 2026-12-09, the cut of the fixture, which is closed; a day before it; and the running day.
pub(crate) const CUT: u16 = 20_796;
pub(crate) const OLD: u16 = 20_700;
pub(crate) const TODAY: u16 = CUT + 1;
/// Noon of the running day, ms.
pub(crate) const NOON: i64 = (20_797 * 86_400 + 43_200) * 1000;
/// The last second of the cut: a tag `expiration` with it has expired in the folder.
pub(crate) const CUT_END: u64 = 20_797 * DAY_S - 1;
/// 2026-11-01 02:26:40 and 2026-10-03 04:00:00 UTC: two months of the record.
pub(crate) const NOV: u64 = 1_793_500_000;
pub(crate) const OCT: u64 = 1_791_000_000;

/// The secret of a relay URL: a path that gives access.
pub(crate) const SECRET: &str = "wss://b.example/7f3a9c51d2e84b06a1c5f09e3d7b2846";
/// The example key pair of NIP-19: the identity key of the fixture, and its npub.
const SECRET_KEY: &str = "67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa";
pub(crate) const NPUB: &str = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
/// The relay URLs by id. 2 is an alias of 1; 4 stands for the source of an import; 5 enters after the cut.
pub(crate) const RELAYS: [(u32, &str, &str); 5] = [
    (1, "wss://a.example", "clearnet"),
    (2, "ws://a.example", "clearnet"),
    (3, SECRET, "clearnet"),
    (4, "import://corpus", "import"),
    (5, "wss://late.example", "clearnet"),
];

/// An event of the record with what an export must say of it at the cut `CUT`.
#[derive(Clone, Debug)]
pub(crate) struct Stored {
    pub(crate) event: bigbrotr_core::Event,
    pub(crate) level: &'static str,
    /// The tags of the row: those of the event, but at `meta`.
    pub(crate) tags: Vec<Vec<String>>,
    pub(crate) ins: u16,
    pub(crate) deletion_requested: bool,
    pub(crate) expired: bool,
    pub(crate) vanish_requested: bool,
}

impl Stored {
    pub(crate) fn id(&self) -> String {
        hex::encode(self.event.id.0)
    }

    /// The row at `meta`, with the tags that stay there (docs/spec/data.md#levels).
    pub(crate) fn at_meta(mut self, tags: &[&[&str]]) -> Stored {
        self.level = "meta";
        self.tags = owned(tags);
        self
    }

    pub(crate) fn deleted(mut self) -> Stored {
        self.deletion_requested = true;
        self
    }

    pub(crate) fn expired(mut self) -> Stored {
        self.expired = true;
        self
    }

    fn vanished(mut self) -> Stored {
        self.vanish_requested = true;
        self
    }

    /// The row as `EVENT_LINE` writes it.
    pub(crate) fn line(&self) -> String {
        let e = &self.event;
        let meta = self.level == "meta";
        let tags: Vec<String> = self.tags.iter().map(|t| t.join("\u{1f}")).collect();
        [
            hex::encode(e.id.0),
            hex::encode(e.pubkey.0),
            e.kind.0.to_string(),
            e.created_at.to_string(),
            hex::encode_upper(tags.join("\u{1e}")),
            if self.level == "full" {
                hex::encode_upper(&e.content)
            } else {
                "-".to_owned()
            },
            if meta {
                "-".to_owned()
            } else {
                hex::encode(e.sig)
            },
            self.level.to_owned(),
            e.content.len().to_string(),
            day(self.ins),
            self.deletion_requested.to_string(),
            self.expired.to_string(),
            self.vanish_requested.to_string(),
        ]
        .join("|")
    }
}

/// `bb.event` of DuckDB as the lines of `Stored::line`.
pub(crate) const EVENT_LINE: &str = "concat_ws('|', id, pubkey, kind, created_at, \
     hex(array_to_string(list_transform(tags, lambda t: array_to_string(t, chr(31))), chr(30))), \
     coalesce(hex(content), '-'), coalesce(sig, '-'), level, received_bytes, insert_day, deletion_requested, expired, \
     vanish_requested)";

/// `YYYY-MM-DD` of an insert day, by coreutils.
pub(crate) fn day(ins: u16) -> String {
    let out = Command::new("date")
        .args(["-u", "-d", &format!("@{}", u64::from(ins) * DAY_S), "+%F"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn owned(tags: &[&[&str]]) -> Vec<Vec<String>> {
    tags.iter()
        .map(|t| t.iter().map(|v| (*v).to_owned()).collect())
        .collect()
}

/// An event signed by the key of 32 bytes `key`, at level full.
pub(crate) fn stored(
    key: u8,
    created_at: u64,
    kind: u16,
    tags: &[&[&str]],
    content: &str,
    ins: u16,
) -> Stored {
    let template = Template {
        created_at,
        kind: Kind(kind),
        tags: owned(tags),
        content: content.to_owned(),
    };
    Stored {
        event: Signer::from_secret([key; 32])
            .unwrap()
            .sign(template, [0; 32]),
        level: "full",
        tags: owned(tags),
        ins,
        deletion_requested: false,
        expired: false,
        vanish_requested: false,
    }
}

/// The events of the record: each up to `CUT` is in the folder of that cut, the last ones entered after it.
pub(crate) fn events() -> Vec<Stored> {
    let of = |key, at, kind, tags: &[&[&str]], content| stored(key, at, kind, tags, content, CUT);
    let note = of(
        1,
        NOV,
        1,
        &[&["t", "nostr"], &["p", &"b2".repeat(32), "wss://a.example"]],
        "hello \"nostr\" / \\ \n\té ✓",
    );
    let deleted = of(1, NOV + 1, 1, &[], "taken back").deleted();
    let of_another = of(2, NOV + 2, 1, &[], "still here");
    let article = of(1, NOV + 3, 30_023, &[&["d", "a:1"]], "first version").deleted();
    let request = of(
        1,
        NOV + 10,
        5,
        &[
            &["e", &deleted.id()],
            &["e", &of_another.id()], // of another author: no mark
            &["e", "not an id"],
            &[
                "a",
                &format!("30023:{}:a:1", hex::encode(article.event.pubkey.0)),
            ],
            &["a", &format!("0:{}:", hex::encode(article.event.pubkey.0))],
        ],
        "",
    );
    let of_a_request = of(1, NOV + 11, 5, &[&["e", &request.id()]], "");
    let late = of(2, NOV + 20, 1, &[], "deleted after the cut");
    let late_request = stored(2, NOV + 21, 5, &[&["e", &late.id()]], "", TODAY);
    vec![
        // text: an empty content and no tag, a zero byte in a tag, an empty tag
        of(2, NOV + 30, 1, &[], ""),
        of(2, NOV + 31, 1, &[&["t", "a\0b"], &[], &[""]], "\0"),
        // the versions of a profile and of an article: the later one is after the request
        of(1, OCT, 0, &[], "{\"name\":\"one\"}").deleted(),
        of(1, NOV + 12, 0, &[], "{\"name\":\"two\"}"),
        of(1, NOV + 13, 30_023, &[&["d", "a:1"]], "second version"),
        of(1, NOV + 3, 30_023, &[&["d", "b"]], "another article"),
        // the levels
        Stored {
            level: "lean",
            ..of(2, NOV + 40, 7, &[&["e", &note.id()]], "+")
        },
        of(2, NOV + 41, 1984, &[&["p", &"aa".repeat(32)]], "report").at_meta(&[]),
        // expiration: at the last second of the cut, one second later, past 2^64, no number, and 0, which is none
        of(
            2,
            OCT + 1,
            1,
            &[&["expiration", &CUT_END.to_string()]],
            "gone",
        )
        .expired(),
        of(
            2,
            OCT + 2,
            1,
            &[&["expiration", &(CUT_END + 1).to_string()]],
            "one second left",
        ),
        of(
            2,
            OCT + 3,
            1,
            &[&["expiration", "184467440737095516160000"]],
            "never",
        ),
        of(2, OCT + 4, 1, &[&["expiration", "tomorrow"]], "no number"),
        of(2, OCT + 13, 1, &[&["expiration", "0"]], "no expiration"),
        // a vanish request to every relay, one to a list and one with no relay
        of(3, OCT + 5, 1, &[], "before").vanished(),
        of(3, OCT + 6, 62, &[&["relay", "ALL_RELAYS"]], "").vanished(),
        of(3, OCT + 7, 1, &[], "after"),
        of(4, OCT + 8, 1, &[], "asked of one relay"),
        of(4, OCT + 9, 62, &[&["relay", "wss://a.example"]], ""),
        of(4, OCT + 10, 62, &[], ""),
        // the ends of created_at, outside every month
        of(4, 1, 1, &[], "1970"),
        of(4, u64::MAX, 1, &[], "the largest created_at"),
        stored(4, OCT + 11, 1, &[], "an earlier day", OLD),
        note,
        deleted,
        of_another,
        article,
        request,
        of_a_request,
        late,
        late_request,
        stored(4, OCT + 12, 1, &[], "an old event that entered late", TODAY),
    ]
}

/// A copy of an event: relay id, method, import run, first seen in ms, insert day.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Seen {
    pub(crate) relay: u32,
    pub(crate) method: &'static str,
    pub(crate) src: u16,
    pub(crate) at: i64,
    pub(crate) ins: u16,
}

/// The copies of the event number `n` of `events`: each came live from relay 1; some came from the alias of that relay
/// too, a little earlier, from the relay with the secret path after AUTH, or with an import.
pub(crate) fn sightings(n: usize, event: &Stored) -> Vec<Seen> {
    let at = i64::from(event.ins) * 86_400_000 + i64::try_from(n).unwrap() * 1000 + 250;
    let seen = |relay, method, src, at| Seen {
        relay,
        method,
        src,
        at,
        ins: event.ins,
    };
    let mut out = vec![seen(1, "live", 0, at)];
    if n.is_multiple_of(3) {
        out.push(seen(2, "live", 0, at - 100));
    }
    if n.is_multiple_of(4) {
        out.push(seen(3, "req_auth", 0, at + 5));
    }
    if n.is_multiple_of(5) {
        out.push(seen(4, "import", 7, at + 9));
    }
    out
}

/// The URL of a relay and its canonical relay by the map of the fixture.
pub(crate) fn urls(relay: u32) -> (&'static str, &'static str) {
    let url = |id| RELAYS.iter().find(|r| r.0 == id).unwrap().1;
    (url(relay), url(if relay == 2 { 1 } else { relay }))
}

/// The base method and the access of a method of the record.
pub(crate) fn access(method: &str) -> (&str, &'static str) {
    match method.strip_suffix("_auth") {
        Some(base) => (base, "auth"),
        None => (method, "anon"),
    }
}

pub(crate) async fn exec(db: &TempDb, sql: &str) {
    if let Err(e) = db.clickhouse().query_raw(sql).execute().await {
        panic!("{}: {e}", &sql[..sql.len().min(200)]);
    }
}

fn text(value: &str) -> String {
    let long = value.len() > 10_000;
    match value
        .chars()
        .next()
        .filter(|c| long && value.chars().all(|x| x == *c))
    {
        // One value of the largest size is too long for a literal.
        Some(c) => format!(
            "repeat(unhex('{}'), {})",
            hex::encode(c.to_string()),
            value.chars().count()
        ),
        None => format!("unhex('{}')", hex::encode(value)),
    }
}

/// Writes events as the writer of collect stores them at their level.
pub(crate) async fn put_events(db: &TempDb, events: &[Stored]) {
    let rows: Vec<String> = events
        .iter()
        .map(|s| {
            let e = &s.event;
            let tags: Vec<String> = s
                .tags
                .iter()
                .map(|t| {
                    format!(
                        "[{}]",
                        t.iter().map(|v| text(v)).collect::<Vec<_>>().join(", ")
                    )
                })
                .collect();
            format!(
                "({}, unhex('{}'), {}, unhex('{}'), unhex('{}'), [{}], {}, {}, '{}', {})",
                e.kind.0,
                hex::encode(e.pubkey.0),
                e.created_at,
                hex::encode(e.id.0),
                if s.level == "meta" {
                    "00".repeat(64)
                } else {
                    hex::encode(e.sig)
                },
                tags.join(", "),
                if s.level == "full" {
                    text(&e.content)
                } else {
                    "''".to_owned()
                },
                e.content.len(),
                s.level,
                s.ins,
            )
        })
        .collect();
    exec(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
}

pub(crate) async fn put_sightings(db: &TempDb, rows: &[(&Stored, Seen)]) {
    let rows: Vec<String> = rows
        .iter()
        .map(|(s, x)| {
            format!(
                "({}, unhex('{}'), {}, '{}', {}, fromUnixTimestamp64Milli({}), {}, {})",
                s.event.created_at,
                s.id(),
                x.relay,
                x.method,
                x.src,
                x.at,
                x.ins,
                s.event.kind.0
            )
        })
        .collect();
    exec(
        db,
        &format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
}

/// Closes the insert day `day` as the statistics job does: the checkpoint of each table of insert days in PostgreSQL
/// with its copy in ClickHouse. The rows of a locator and of `relay_health_day` say a day that no cut may take.
pub(crate) async fn close_day(db: &TempDb, day: u16) {
    for (tbl, done) in [
        ("delay_first", day),
        ("kind_day", day),
        ("replication", day + 1),
        ("relay_day", day),
        ("relay_first", day),
        ("restricted_served", day),
        ("relay_kind_month", day),
        ("relay_lag", day),
        ("relay_removal_month", day),
        ("coverage_month", day),
        ("relay_span", day),
        ("tags", 0),
        ("relay_health_day", 1),
    ] {
        let row = Derived {
            tbl: tbl.to_owned(),
            done_ins: i32::from(done),
            epoch: 1,
            canon: 1,
            canon_removed: None,
            kept_months: Vec::new(),
            moved_months: Vec::new(),
            rolled: 0,
            state: State::Ok,
            updated: SystemTime::now(),
        };
        derived::put(db.postgres(), &row).await.unwrap();
        exec(
            db,
            &format!(
                "INSERT INTO derived_state VALUES ('{tbl}', {done}, 1, 1, NULL, [], [], 'ok', now64(3))"
            ),
        )
        .await;
    }
}

/// A span of the follow graph, as `list_span` has it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Span {
    /// `None`: the row of the list itself.
    pub(crate) followed: Option<u8>,
    pub(crate) follower: u8,
    pub(crate) from: u64,
    /// `None`: the newest list names the key.
    pub(crate) to: Option<u64>,
    pub(crate) list: u8,
    pub(crate) known: bool,
}

/// The spans of the graph of the fixture: 1 has three lists (2 and 3; 2; none), 2 one of 3 and an older one of the same
/// second that never held, 4 a list at `meta`.
pub(crate) const SPANS: [Span; 11] = {
    const fn of(followed: Option<u8>, follower: u8, from: u64, to: Option<u64>, list: u8) -> Span {
        Span {
            followed,
            follower,
            from,
            to,
            list,
            known: true,
        }
    }
    [
        of(None, 1, 100, Some(200), 0x21),
        of(Some(2), 1, 100, Some(300), 0x21),
        of(Some(3), 1, 100, Some(200), 0x21),
        of(None, 1, 200, Some(300), 0x22),
        of(None, 1, 300, None, 0x23),
        of(None, 2, 150, None, 0x24),
        of(Some(3), 2, 150, None, 0x24),
        of(Some(1), 2, 150, None, 0x24),
        of(None, 2, 150, Some(150), 0x25),
        of(Some(4), 2, 150, Some(150), 0x25),
        Span {
            followed: None,
            follower: 4,
            from: 400,
            to: None,
            list: 0x26,
            known: false,
        },
    ]
};

/// Writes `spans` in two parts, the second one again with an older state of its rows, and a public mute, and closes the
/// insert day `day` for the follow lists alone.
pub(crate) async fn put_graph(db: &TempDb, spans: &[Span], day: u16) {
    let row = |s: &Span, written: u16, to: Option<u64>| {
        let key = |n: u8| format!("unhex(repeat('{n:02x}', 32))");
        let followed = s
            .followed
            .map_or_else(|| "toFixedString('', 32)".to_owned(), key);
        let to = to.unwrap_or(u64::MAX);
        format!(
            "(3, {followed}, {}, {}, {}, {to}, {OLD}, {}, {written}, 0)",
            key(s.follower),
            s.from,
            key(s.list),
            u8::from(s.known)
        )
    };
    let (one, two) = spans.split_at(spans.len() / 2);
    let old: Vec<String> = spans.iter().map(|s| row(s, OLD, None)).collect();
    exec(
        db,
        &format!("INSERT INTO list_span VALUES {}", old.join(", ")),
    )
    .await;
    for part in [one, two] {
        let rows: Vec<String> = part.iter().map(|s| row(s, CUT, s.to)).collect();
        exec(
            db,
            &format!("INSERT INTO list_span VALUES {}", rows.join(", ")),
        )
        .await;
    }
    exec(
        db,
        &format!(
            "INSERT INTO list_span VALUES (10000, unhex(repeat('02', 32)), unhex(repeat('01', 32)), 100, \
             unhex(repeat('31', 32)), 18446744073709551615, {OLD}, 1, {CUT}, 0)"
        ),
    )
    .await;
    lists_at(db, day, 1).await;
}

/// The state of the table of the follow lists: its last insert day and the rebuilds so far.
pub(crate) async fn lists_at(db: &TempDb, day: u16, rebuilds: u32) {
    let sql = format!(
        "INSERT INTO derived_state VALUES ('list_span', {day}, {rebuilds}, 1, NULL, [], [], 'ok', now64(3))"
    );
    exec(db, &sql).await;
}

/// A run of the ranking over the keys 1 to 3 with the edges of `SPANS` that are open.
pub(crate) fn ranking(run: u32, day: u16) -> Ranking {
    let key = |n: u8| [n; 32];
    let of = |n, score, rank| Ranked {
        pubkey: key(n),
        score,
        rank,
    };
    let keys = vec![of(1, 0.25, 0), of(2, 0.25, 0), of(3, 0.5, 100)];
    Ranking {
        as_of: day,
        ..Ranking::of(run, keys, vec![(key(2), key(3)), (key(2), key(1))])
    }
}

/// A database with the relay map of the fixture and no event.
pub(crate) async fn empty() -> TempDb {
    let db = TempDb::without_fsync().await;
    let at = |day: u16, ms: i64| {
        format!(
            "fromUnixTimestamp64Milli({})",
            i64::from(day) * 86_400_000 + ms
        )
    };
    let relays: Vec<String> = RELAYS
        .iter()
        .map(|(id, url, network)| {
            format!(
                "({id}, '{url}', '{network}', {}, 1, {}, {}, 'seed')",
                [1, 1, 2, 0, 3][usize::try_from(*id).unwrap() - 1],
                u8::from(*url == SECRET),
                at(if *id == 5 { TODAY } else { OLD }, 1000 * i64::from(*id))
            )
        })
        .collect();
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        format!("INSERT INTO relays VALUES {}", relays.join(", ")),
        "INSERT INTO hosts VALUES (1, 'a.example', 'clearnet'), (2, 'b.example', 'clearnet')".to_owned(),
        format!("INSERT INTO relay_canon VALUES (2, 1, 1, {}, 'alias-test')", at(OLD, 5000)),
        // relay 1 is active and goes down after the cut; 2 is an alias; the others have no state
        format!(
            "INSERT INTO relay_state_log VALUES \
             (1, {}, '', 'active', 'up', 'answered', 0, 'validated', 3), \
             (1, {}, 'active', 'dormant', 'down', 'failed', 0, 'down-7d', 9), \
             (2, {}, 'active', 'alias', 'unknown', '', 1, 'alias-test', 0)",
            at(OLD, 1), at(TODAY, 1), at(OLD, 5000)
        ),
        // three starts of collect up to the cut, two with one configuration, and one after it
        format!(
            "INSERT INTO config_log (at, config_hash, provenance, levels) VALUES \
             ({}, unhex(repeat('a1', 32)), 'all', '{{\"default\":\"full\"}}'), \
             ({}, unhex(repeat('a1', 32)), 'all', '{{\"default\":\"full\"}}'), \
             ({}, unhex(repeat('b2', 32)), 'all', '{{\"default\":\"full\",\"7\":\"lean\",\"1984\":\"meta\"}}'), \
             ({}, unhex(repeat('c3', 32)), 'off', '{{\"default\":\"meta\"}}')",
            at(OLD, 0), at(OLD, 60_000), at(CUT, 0), at(TODAY, 0)
        ),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    ] {
        exec(&db, &sql).await;
    }
    db
}

/// The record of the fixture, with the day `CUT` closed.
pub(crate) async fn record() -> TempDb {
    let db = empty().await;
    let events = events();
    put_events(&db, &events).await;
    let seen: Vec<(&Stored, Seen)> = events
        .iter()
        .enumerate()
        .flat_map(|(n, e)| sightings(n, e).into_iter().map(move |s| (e, s)))
        .collect();
    put_sightings(&db, &seen).await;
    let at = |day: u16, ms: i64| {
        format!(
            "fromUnixTimestamp64Milli({})",
            i64::from(day) * 86_400_000 + ms
        )
    };
    let id = events[0].id();
    for sql in [
        // sessions: a live one, a walk of November, a refusal, a NIP-77 round with what it did not serve; one that is
        // open, and one that ended on the day of the cut, whose row came the day after it
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, ins, found, missing, \
             remote_ids, bytes, messages, pages, rejected, unserved, tls, status, missing_known, compared) VALUES \
             (1, 1, 'anon', 'live', '{{}}', 0, 0, {d}, {e}, {CUT}, 9, 0, 0, 1000, 12, 0, map('duplicate', 2), [], 'verified', 'ok', 0, 0), \
             (2, 2, 'anon', 'req', '{{\"since\":{NOV},\"until\":{until}}}', {NOV}, {until}, {d}, {e}, {CUT}, 5, 0, 0, 500, 7, 2, map(), [], 'none', 'ok', 1, 0), \
             (3, 3, 'auth', 'req', '{{}}', {OCT}, {OCT}, {d}, {e}, {CUT}, 0, 0, 0, 50, 2, 1, map(), [], 'verified', 'refused_auth', 0, 0), \
             (4, 1, 'anon', 'neg', '{{}}', {OCT}, {NOV}, {d}, {e}, {CUT}, 3, 1, 4, 700, 9, 3, map('invalid', 1, 'too_large:1', 2), [unhex('{id}')], 'verified', 'inconsistent', 0, 5), \
             (5, 1, 'anon', 'req', '{{}}', {OCT}, {OCT}, {d}, fromUnixTimestamp64Milli(0), 0, 0, 0, 0, 0, 0, 0, map(), [], 'verified', 'open', 0, 0), \
             (6, 1, 'anon', 'req', '{{}}', {OCT}, {NOV}, {d}, {e}, {TODAY}, 1, 0, 0, 10, 1, 1, map(), [], 'verified', 'ok', 0, 0)",
            d = at(CUT, 0),
            e = at(CUT, 3_600_123),
            until = NOV + 86_400,
        ),
        format!(
            "INSERT INTO samples VALUES \
             (2, 2, unhex('{id}'), {NOV}, 1, 'known', 'served', {}, {CUT}), \
             (1, 6, unhex('{id}'), {NOV}, 1, 'elsewhere', 'not_served', {}, {TODAY})",
            at(CUT, 7),
            at(TODAY, 7)
        ),
        // two census rounds up to the cut, the second from a place that it knows, and one after it from another place
        format!(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage, \
               vantage_asn, clock_offset_s) VALUES \
             (2, 1, {o}, {o}, 'ok', 'ok', 3, 'v4', '', NULL, NULL), \
             (3, 1, {a}, {a}, 'ok', 'ok', 3, 'v4v6', 'u0', 24940, 61), \
             (9, 1, {t}, {t}, 'ok', 'ok', 3, 'v4', 'gc', NULL, NULL)",
            o = at(OLD, 7),
            a = at(CUT, 1),
            t = at(TODAY, 3)
        ),
        // an event gone from the alias address and back on the relay, one with no kind that the filter names, and one
        // after the cut; the first row is written twice
        format!(
            "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) VALUES \
             ({NOV}, unhex('{id}'), 2, {g}, {g} + toIntervalMinute(20), 'gone', 4), \
             ({NOV}, unhex('{id}'), 1, {b}, {b} + toIntervalMinute(20), 'back', 4), \
             ({OCT}, unhex('{other}'), 3, {b}, {b} + toIntervalMinute(20), 'gone', 4), \
             ({NOV}, unhex('{id}'), 1, {l}, {l} + toIntervalMinute(20), 'gone', 6)",
            other = "7e".repeat(32),
            g = at(CUT, 8),
            b = at(CUT, 9),
            l = at(TODAY, 8),
        ),
        format!(
            "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) \
             VALUES ({NOV}, unhex('{id}'), 2, {g}, {g} + toIntervalMinute(20), 'gone', 4)",
            g = at(CUT, 8)
        ),
        // a horizon in October found at the alias address, one in November, and one after the cut
        format!(
            "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n, skipped) VALUES \
             (2, {g}, {g} + toIntervalMinute(20), 4, 'anon', {OCT}, {OCT} + 5, 2, [(4, 4), (20000, 29999)]), \
             (3, {b}, {b} + toIntervalMinute(20), 3, 'auth', {OCT}, {NOV} + 1, 0, []), \
             (1, {l}, {l} + toIntervalMinute(20), 6, 'anon', {OCT}, {NOV}, 1, [])",
            g = at(CUT, 8),
            b = at(CUT, 9),
            l = at(TODAY, 8)
        ),
        // an open check of each URL, one of them written twice, a check of the host, a live bucket, one after the cut written twice
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, ms, family, ip, tcp_v4) VALUES \
             ('open', 1, 1, {a}, 3, 1, 1, 'ok', '', 40, 'v4', toIPv6('::ffff:192.0.2.1'), 'ok'), \
             ('open', 1, 1, {a}, 3, 1, 1, 'ok', '', 40, 'v4', toIPv6('::ffff:192.0.2.1'), 'ok'), \
             ('open', 2, 3, {a}, 3, 1, 1, 'fail', 'timeout', NULL, 'v6', toIPv6('2001:db8::1'), 'timeout'), \
             ('live', 1, 1, {b}, 0, 1, 128, 'ok', '', NULL, NULL, NULL, ''), \
             ('open', 1, 1, {c}, 9, 1, 1, 'fail', 'dns', NULL, NULL, NULL, ''), \
             ('open', 1, 1, {c}, 9, 1, 1, 'fail', 'dns', NULL, NULL, NULL, '')",
            a = at(CUT, 1),
            b = at(CUT, 2),
            c = at(TODAY, 3)
        ),
        format!(
            "INSERT INTO checks (type, host, at, round, monitor, method, status, a, aaaa, ns) VALUES \
             ('dns', 1, {}, 3, 1, 1, 'ok', ['192.0.2.1', '192.0.2.2'], ['2001:db8::1'], ['ns1.example'])",
            at(CUT, 4)
        ),
        // the documents of two URLs: the one of the first changed after the cut, the second URL gave none at the cut
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, doc) VALUES \
             ('nip11', 1, 1, {a}, 2, 1, 1, 'ok', '', NULL), \
             ('nip11', 1, 1, {b}, 3, 1, 1, 'ok', '', unhex(repeat('d1', 32))), \
             ('nip11', 1, 1, {c}, 9, 1, 1, 'ok', '', unhex(repeat('d2', 32))), \
             ('nip11', 2, 3, {a}, 2, 1, 1, 'ok', '', unhex(repeat('d1', 32))), \
             ('nip11', 2, 3, {b}, 3, 1, 1, 'fail', 'timeout', NULL)",
            a = at(CUT, 5),
            b = at(CUT, 6),
            c = at(TODAY, 5)
        ),
        format!(
            "INSERT INTO docs VALUES \
             (unhex(repeat('d1', 32)), '{{}}', {a}, '{{\"software\":\"https://a.example/relay\",\"version\":\"1.0\"}}', 1), \
             (unhex(repeat('d2', 32)), '{{}}', {a}, '{{\"software\":\"later\",\"version\":\"2.0\"}}', 1)",
            a = at(CUT, 5)
        ),
    ] {
        exec(&db, &sql).await;
    }
    count_days(&db).await;
    close_day(&db, CUT).await;
    db
}

/// Fills the statistics tables of a folder with every insert day of the record: the events, the pairs of an event and a
/// canonical relay, and the relays of each event, by the day they are new. The delays, the lags and the removals are rows
/// of their own, the last of each after the cut: two insert days of one bucket, an arrival before `created_at`, a late
/// one with its class, and two audits of one window; so are the first arrivals and the restricted events.
async fn count_days(db: &TempDb) {
    let pairs = "(SELECT created_at, id, any(kind) AS kind, if(relay = 2, 1, relay) AS on, min(ins) AS new \
                  FROM sightings FINAL WHERE relay != 4 GROUP BY created_at, id, on)";
    let (day, month) = (
        "toDate(toDateTime(created_at, 'UTC'))",
        "toYYYYMM(toDateTime(created_at, 'UTC'))",
    );
    for sql in [
        format!(
            "INSERT INTO kind_day SELECT {day} AS d, kind, ins, count(), sum(content_len), 0 FROM events FINAL \
             GROUP BY d, kind, ins"
        ),
        format!(
            "INSERT INTO relay_day SELECT on, {day} AS d, new, count(), 0 FROM {pairs} GROUP BY on, d, new"
        ),
        format!(
            "INSERT INTO relay_kind_month SELECT on, {month} AS m, kind, new, count() FROM {pairs} GROUP BY on, m, kind, new"
        ),
        // the n-th relay of an event takes it from n - 1 relays to n
        format!(
            "INSERT INTO replication SELECT {month} AS m, kind, change.1 AS k, new, sum(change.2) \
             FROM (SELECT *, row_number() OVER (PARTITION BY id ORDER BY new, on) AS n FROM {pairs}) \
             ARRAY JOIN [(toInt64(n), 1), (toInt64(n) - 1, -1)] AS change WHERE k > 0 GROUP BY m, kind, k, new"
        ),
        format!(
            "INSERT INTO delay_first (month, kind, b, late, ins, n) VALUES \
             (202611, 1, 3, 'no', {OLD}, 2), (202611, 1, 3, 'no', {CUT}, 1), (202611, 1, -1, 'no', {CUT}, 1), \
             (202611, 1, 13, 'backdated', {CUT}, 1), (202610, 0, 0, 'no', {CUT}, 1), (202611, 1, 3, 'no', {TODAY}, 9)"
        ),
        format!(
            "INSERT INTO relay_lag (relay, month, b, ins, n) VALUES \
             (1, 202611, 0, {OLD}, 2), (1, 202611, 0, {CUT}, 1), (3, 202611, 6, {CUT}, 1), (3, 202611, 6, {TODAY}, 9)"
        ),
        format!(
            "INSERT INTO relay_removal_month (relay, month, w_month, ins, retention, superseded, deleted, expired, \
             unexplained, back, audited) VALUES \
             (1, 202612, 202611, {OLD}, 0, 1, 0, 0, 1, 0, 6), (1, 202612, 202611, {CUT}, 0, 0, 0, 0, 0, 1, 8), \
             (1, 202612, 202610, {CUT}, 2, 0, 0, 0, 0, 0, 2), (3, 202612, 202610, {CUT}, 0, 0, 1, 1, 1, 0, 3), \
             (3, 202611, 202610, {CUT}, 1, 0, 0, 0, 0, 0, 0), (1, 202612, 202611, {TODAY}, 0, 0, 0, 0, 9, 0, 99)"
        ),
        format!(
            "INSERT INTO relay_first (relay, month, declared, ins, arrived_first, arrived_live) VALUES \
             (1, '2026-11-01', 'yes', {OLD}, 2, 2), (1, '2026-11-01', 'yes', {CUT}, 1, 2), \
             (1, '2040-01-01', 'unknown', {CUT}, 1, 1), (3, '2026-11-01', 'no', {CUT}, 0, 1), \
             (3, '2026-11-01', 'no', {TODAY}, 9, 9)"
        ),
        format!(
            "INSERT INTO restricted_served (relay, month, kind, ins, events) VALUES \
             (1, '2026-11-01', 4, {OLD}, 1), (1, '2026-11-01', 4, {CUT}, 2), (3, '1970-01-01', 1059, {CUT}, 1), \
             (3, '1970-01-01', 1059, {TODAY}, 9)"
        ),
    ] {
        exec(db, &sql).await;
    }
}

/// A new folder of this test on the big disk, removed when the test passes; a failed test keeps it.
pub(crate) struct Dir(PathBuf);

impl Dir {
    pub(crate) fn new(db: &TempDb) -> Dir {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(db.name());
        std::fs::create_dir_all(&path).unwrap();
        Dir(path)
    }

    pub(crate) fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// `bigbrotr export --out <out>` with no filter.
pub(crate) fn command(out: &Path) -> ExportCmd {
    ExportCmd {
        out: out.to_owned(),
        kinds: Vec::new(),
        since: None,
        until: None,
        month: None,
        relay: None,
        format: Form::Parquet,
        after: None,
        graph: false,
        public: false,
        dry_run: false,
    }
}

/// Who runs the installation, as `[identity]` and the key file say it.
pub(crate) struct Installation {
    pub(crate) name: Option<&'static str>,
    pub(crate) signer: Option<Signer>,
    pub(crate) licence: Option<&'static str>,
    pub(crate) networks: Vec<String>,
    /// `[rank] seeds` holds a key.
    pub(crate) ranks: bool,
}

impl Installation {
    pub(crate) fn of(
        name: Option<&'static str>,
        signer: Option<Signer>,
        licence: Option<&'static str>,
    ) -> Installation {
        Installation {
            name,
            signer,
            licence,
            networks: vec!["clearnet".to_owned()],
            ranks: true,
        }
    }

    pub(crate) fn run<'s>(&'s self, job: Job<'s>, now_ms: i64) -> Run<'s> {
        Run {
            job,
            version: "0.4.0",
            commit: "3f9c2ab",
            site: "https://bigbrotr.com",
            name: self.name,
            signer: self.signer.as_ref(),
            licence: self.licence,
            networks: &self.networks,
            ranks: self.ranks,
            now_ms,
        }
    }
}

/// The identity key of the fixture, as its key file gives it.
pub(crate) fn key() -> Signer {
    let mut secret = [0; 32];
    hex::decode_to_slice(SECRET_KEY, &mut secret).unwrap();
    Signer::from_secret(secret).unwrap()
}

/// `Verify(pk, m, sig)` of BIP-340 in whole numbers, by its text: no secp256k1 library is in it.
const BIP340: &str = include_str!("bip340.py");

/// Whether `MANIFEST.sig` of `folder` signs the SHA-256 of its `MANIFEST.json` by the key `npub`, by `BIP340`.
pub(crate) fn sig_holds(folder: &Path, npub: &str) -> bool {
    let sig = std::fs::read_to_string(folder.join("MANIFEST.sig")).unwrap();
    let sig = sig.strip_suffix('\n').unwrap();
    assert!(sig.len() == 128 && !sig.contains('\n'), "{sig:?}");
    let Ok(nostr::prelude::Nip19::Pubkey(key)) = nostr::prelude::Nip19::from_bech32(npub) else {
        panic!("{npub} is no npub");
    };
    let out = Command::new("python3")
        .args(["-c", BIP340, &key.to_hex(), sig])
        .arg(folder.join("MANIFEST.json"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim() == "true"
}

/// The installation of the fixture.
pub(crate) fn observatory() -> Installation {
    Installation::of(Some("observatory"), Some(key()), Some("CC0-1.0"))
}

/// `export` of the installation `of`.
pub(crate) async fn export_of(
    db: &TempDb,
    cmd: ExportCmd,
    of: &Installation,
) -> Result<(Option<Manifest>, String), Error> {
    let (done, said) = Box::pin(run_beside(db, cmd, of, NOON, "", async {})).await?;
    Ok((manifest(done), said))
}

/// Runs an export at `NOON`: its manifest, `None` after a plan, and the text that it said.
pub(crate) async fn export(
    db: &TempDb,
    cmd: ExportCmd,
) -> Result<(Option<Manifest>, String), Error> {
    export_run(db, cmd, NOON, "", async {}).await
}

/// `export` at the instant `now_ms`.
pub(crate) async fn export_at(
    db: &TempDb,
    cmd: ExportCmd,
    now_ms: i64,
) -> Result<(Option<Manifest>, String), Error> {
    export_run(db, cmd, now_ms, "", async {}).await
}

/// `export`, which stands still while `then` runs, once it has written the table `at`, or said its `plan`.
pub(crate) async fn export_beside(
    db: &TempDb,
    cmd: ExportCmd,
    at: &str,
    then: impl Future<Output = ()>,
) -> Result<(Option<Manifest>, String), Error> {
    export_run(db, cmd, NOON, at, then).await
}

async fn export_run(
    db: &TempDb,
    cmd: ExportCmd,
    now_ms: i64,
    at: &str,
    then: impl Future<Output = ()>,
) -> Result<(Option<Manifest>, String), Error> {
    let of = observatory();
    let (done, said) = Box::pin(run_beside(db, cmd, &of, now_ms, at, then)).await?;
    Ok((manifest(done), said))
}

/// Writes a fresh `governor` row with the go-ahead `bulk`, and with no disk guard.
pub(crate) async fn governor(pg: &tokio_postgres::Client, bulk: Bulk) {
    let row = Governor {
        at: SystemTime::now(),
        credit: 0,
        cap: 1,
        live: Live::Reading,
        bulk,
        guard: Guard::None,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 1,
        wanted: 0,
        reason: "test".to_owned(),
        stages: serde_json::json!({}),
    };
    governor::upsert(pg, &row).await.unwrap();
}

/// `work` beside collect, which gives the go-ahead: a step reads one row, and does not ask the engine for the state of the
/// server. The row comes again each second, as from collect: one older than 30 s is no go-ahead
/// (docs/spec/flow.md#governor).
pub(crate) async fn beside_collect<T>(db: &TempDb, work: impl Future<Output = T>) -> T {
    let _collect = db.store().collect_lock().await.unwrap();
    let mut work = Box::pin(work);
    loop {
        governor(db.postgres(), Bulk::MayStart).await;
        tokio::select! {
            done = &mut work => return done,
            () = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

/// Runs an export at `NOON`: its result and the text that it said.
pub(crate) async fn run(db: &TempDb, cmd: ExportCmd) -> Result<(Done, String), Error> {
    run_beside(db, cmd, &observatory(), NOON, "", async {}).await
}

async fn run_beside(
    db: &TempDb,
    cmd: ExportCmd,
    of: &Installation,
    now_ms: i64,
    at: &str,
    then: impl Future<Output = ()>,
) -> Result<(Done, String), Error> {
    let mut then = Some(Box::pin(then));
    let mut said = String::new();
    let postgres_url = db.postgres_url();
    // No disk is that full: with no collect, the go-ahead is there at once.
    let job = Job {
        store: db.store(),
        postgres_url: &postgres_url,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    };
    let run = of.run(job, now_ms);
    let done = cmd
        .run(run, &mut |line| {
            said.push_str(&line.to_string());
            let now = match line {
                Said::Plan(_) => "plan",
                Said::Table { name, .. } => name,
                _ => return,
            };
            if now == at
                && let Some(then) = then.take()
            {
                tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(then));
            }
        })
        .await?;
    Ok((done, said))
}

/// The manifest that an export gives; `None` for a plan.
pub(crate) fn manifest(done: Done) -> Option<Manifest> {
    match done {
        Done::Folder(doc) => Some(doc.manifest),
        Done::Plan(_) => None,
    }
}

/// The files below a folder with `/`, sorted.
pub(crate) fn files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![root.to_owned()];
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned(),
                );
            }
        }
    }
    out.sort();
    out
}

/// The rows of `sql` in DuckDB, started in the folder `dir` as its reader starts it, after `views.sql`: one line per
/// row, the cells joined by a comma, in the order in which DuckDB gives them.
pub(crate) fn duckdb(dir: &Path, sql: &str) -> Vec<String> {
    answers(dir, &[sql.to_owned()]).remove(0)
}

/// The rows of each of `sqls`, as `duckdb` gives them, from one start: each start makes the views again, half a second.
pub(crate) fn answers(dir: &Path, sqls: &[String]) -> Vec<Vec<String>> {
    const END: &str = "end_of_an_answer";
    let mut duckdb = Command::new("duckdb");
    duckdb
        .current_dir(dir)
        .args(["-no-agent", "-csv", "-noheader", "-init", "views.sql"])
        .args(["-c", "SET TimeZone = 'UTC'"]);
    let end = format!("SELECT '{END}'");
    for sql in sqls {
        duckdb.args(["-c", sql, "-c", &end]);
    }
    let out = duckdb.output().expect("duckdb is missing");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && !err.contains("Error"),
        "{sqls:?}: {err}"
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let mut answers = vec![Vec::new()];
    for line in text.lines() {
        if line == END {
            answers.push(Vec::new());
        } else {
            answers.last_mut().unwrap().push(line.to_owned());
        }
    }
    assert_eq!(answers.pop(), Some(Vec::new()), "{sqls:?}");
    assert_eq!(answers.len(), sqls.len(), "{sqls:?}");
    answers
}

/// The rows of `sql`, whose order says nothing, sorted.
pub(crate) fn rows(dir: &Path, sql: &str) -> Vec<String> {
    sorted(duckdb(dir, sql))
}

pub(crate) fn sorted(mut lines: Vec<String>) -> Vec<String> {
    lines.sort();
    lines
}

/// `sha256sum -c SHA256SUMS` in the folder.
pub(crate) fn sums_hold(dir: &Path) {
    let out = Command::new("sha256sum")
        .current_dir(dir)
        .args(["-c", "--quiet", "SHA256SUMS"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}
