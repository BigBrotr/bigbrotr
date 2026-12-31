//! The SQL recipes of v0.3 (docs/spec/api.md#sql-recipes), run from the page of the guide, docs/guide/sql-recipes.md, as the
//! user `reader` on the engines of compose.yaml. The fixture is written through the writer of collect, so the lookup
//! keys (`id_index`, `by_author`, `tags`) exist; the sightings that the writer of v0.3 cannot write (after AUTH, of an
//! import) are SQL rows. Each expected answer is computed in Rust from the fixture definition, never by a query.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{Event, EventId, Kind, KindPolicy, Level, Method, PubKey, Received, SessionId};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::migrations::Target;
use bigbrotr_store::testkit::{self, TempDb};
use sha2::{Digest, Sha256};

const DAY: u64 = 86_400;
const WEEK: u64 = 7 * DAY;
/// 2026-12-03 00:00:00 UTC: the week of recipes 6 and 8 starts here, the week of recipe 14 ends here.
const X: u64 = 1_796_256_000;
/// The start of the range of recipe 5.
const T30: u64 = X + 2 * DAY;
/// The start of the range of recipe 10.
const R10: u64 = X + DAY;
/// The restricted kinds of recipe 14 (docs/spec/collect.md#restricted).
const RESTRICTED: [u16; 4] = [4, 78, 1059, 30078];
/// The seal of the one epoch: after every arrival of the fixture.
const SEAL_MS: i64 = 1_797_000_000_000;

/// The example values of the page, and the values of the fixture that the test puts in their place. Each number has
/// one meaning in the fixture: 1796083200 ends the week of recipe 14 and starts the week of recipes 6 and 8, and 1793491200
/// starts the week of recipe 14 and the range of recipe 5.
fn table(f: &Fixture, n: u32) -> Vec<(&'static str, String)> {
    let start = if n == 5 { T30 } else { X - WEEK };
    vec![
        (
            "9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b",
            hex::encode(f.events[f.e1].event.id.0),
        ),
        (
            "74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742",
            hex::encode(PA.0),
        ),
        ("1796083200", X.to_string()),
        ("1796774400", (X + WEEK).to_string()),
        ("1793491200", start.to_string()),
        ("1790812800", R10.to_string()),
    ]
}

/// The author of recipe 4 and the key that recipe 5 looks for.
const PA: PubKey = PubKey([0xa1; 32]);
const PB: PubKey = PubKey([0xb2; 32]);
const PC: PubKey = PubKey([0xc3; 32]);
const PD: PubKey = PubKey([0xd4; 32]);

/// An author whose key starts with the 8 bytes of `PA`: `by_author` finds its rows by that prefix.
fn pa_twin() -> PubKey {
    let mut k = [0xa1; 32];
    k[31] = 0x00;
    PubKey(k)
}

/// One copy of an event: the relay (index of `Fixture::relays`), `live` or `req`, `anon` or `auth`, the import run
/// (0 for this installation) and the arrival.
#[derive(Clone, Debug)]
struct Arrival {
    relay: usize,
    method: &'static str,
    access: &'static str,
    src: u16,
    recv_ms: i64,
}

fn copy(relay: usize, method: &'static str, recv_ms: i64) -> Arrival {
    Arrival {
        relay,
        method,
        access: "anon",
        src: 0,
        recv_ms,
    }
}

/// A copy after NIP-42 AUTH: a SQL row, the writer of v0.3 writes none.
fn auth(relay: usize, recv_ms: i64) -> Arrival {
    Arrival {
        access: "auth",
        ..copy(relay, "live", recv_ms)
    }
}

/// A live copy of the import run 1: a SQL row, the writer of v0.3 writes none.
fn imported(relay: usize, recv_ms: i64) -> Arrival {
    Arrival {
        src: 1,
        ..copy(relay, "live", recv_ms)
    }
}

#[derive(Clone, Debug)]
struct Ev {
    event: Event,
    copies: Vec<Arrival>,
}

/// The fixture: 6 relays and 200 events with their copies.
struct Fixture {
    relays: Vec<String>,
    events: Vec<Ev>,
    /// The event of recipes 1 and 2.
    e1: usize,
}

/// The milliseconds of `at` seconds plus `ms`.
fn ms(at: u64, plus: i64) -> i64 {
    i64::try_from(at).unwrap() * 1_000 + plus
}

fn event(
    n: u32,
    author: PubKey,
    kind: u16,
    created_at: u64,
    tags: Vec<Vec<String>>,
    content: &str,
) -> Event {
    let mut e = Event {
        id: EventId([0; 32]),
        pubkey: author,
        created_at,
        kind: Kind(kind),
        tags,
        content: content.to_owned(),
        sig: [u8::try_from(n % 251).unwrap(); 64],
    };
    e.id = e.computed_id();
    e
}

fn tag(name: &str, value: &str) -> Vec<String> {
    vec![name.to_owned(), value.to_owned()]
}

/// `n` delays in milliseconds, ascending, multiples of 500 ms: `head`, then 2000, 2500, ... The delays on either side
/// of the index of the 50th and of the 95th percentile of `quantile` are equal, so its interpolation gives that delay
/// whatever its weights, and its rounding keeps it.
fn delays(n: usize, head: &[i64]) -> Vec<i64> {
    let mut v: Vec<i64> = head.to_vec();
    let mut next = 2_000;
    while v.len() < n {
        v.push(next);
        next += 500;
    }
    for level in [0.5, 0.95] {
        let (lo, hi) = around(level, n);
        v[hi] = v[lo];
    }
    v
}

/// The indexes on either side of `level * (n - 1)`, where `quantile` interpolates.
fn around(level: f64, n: usize) -> (usize, usize) {
    let index = level * f64::from(u32::try_from(n - 1).unwrap());
    let at = |i: usize| f64::from(u32::try_from(i).unwrap());
    let lo = (0..n).rfind(|&i| at(i) <= index).unwrap();
    let hi = (0..n).find(|&i| at(i) >= index).unwrap();
    (lo, hi)
}

/// The events of the fixture as they are added, each with an `n` of its own for its signature.
#[derive(Default)]
struct Build {
    events: Vec<Ev>,
}

impl Build {
    fn add(
        &mut self,
        author: PubKey,
        kind: u16,
        created_at: u64,
        tags: Vec<Vec<String>>,
        content: &str,
        copies: Vec<Arrival>,
    ) -> usize {
        let n = u32::try_from(self.events.len()).unwrap();
        self.events.push(Ev {
            event: event(n, author, kind, created_at, tags, content),
            copies,
        });
        self.events.len() - 1
    }
}

impl Fixture {
    fn new() -> Fixture {
        let relays = (0..6)
            .map(|i| format!("wss://recipe{i}.example.com"))
            .collect();
        let mut b = Build::default();

        // Recipes 1, 2 and 4: the author PA. The event E1 is on 6 relays by 7 copies: 3 live, 3 req, 1 imported.
        let e1_at = X - 3_600;
        let e1 = b.add(
            PA,
            1,
            e1_at,
            vec![tag("t", "nostr")],
            "the event of recipes 1 and 2, whose content is longer than 48 bytes",
            vec![
                copy(0, "live", ms(e1_at, 2_500)),
                copy(1, "live", ms(e1_at, 4_000)),
                copy(2, "live", ms(e1_at, 1_500)),
                copy(3, "req", ms(e1_at, 60_000)),
                copy(4, "req", ms(e1_at, 30_000)),
                copy(5, "req", ms(e1_at, 90_000)),
                imported(5, ms(e1_at, 500)),
            ],
        );
        for (kind, at) in [(0, X - 10 * DAY), (3, X - 5 * DAY), (7, X + 2 * DAY)] {
            b.add(
                PA,
                kind,
                at,
                Vec::new(),
                "of PA",
                vec![copy(1, "req", ms(at, 9_000))],
            );
        }
        let at = X - 9 * DAY;
        b.add(
            pa_twin(),
            1,
            at,
            Vec::new(),
            "of the twin of PA",
            vec![copy(2, "req", ms(at, 1_000))],
        );

        // Recipe 5: who tags PA with p since T30. One before T30, one with the name P, one of another key.
        let pa = hex::encode(PA.0);
        let pb = hex::encode(PB.0);
        for (author, kind, at, name, value) in [
            (PB, 1, T30 + 100, "p", &pa),
            (PC, 1, T30 + 200, "p", &pa),
            (PB, 1, T30 + DAY, "p", &pa),
            (PB, 7, T30 + 2 * DAY, "p", &pa),
            (PC, 7, T30 + 2 * DAY + 1, "p", &pa),
            (PD, 9735, T30 + 3 * DAY, "p", &pa),
            (PC, 1, T30 - DAY, "p", &pa),
            (PD, 1, T30 + DAY + 5, "P", &pa),
            (PD, 1, T30 + DAY + 6, "p", &pb),
        ] {
            let tags = vec![tag(name, value), tag("e", &"0".repeat(64))];
            b.add(
                author,
                kind,
                at,
                tags,
                "a mention",
                vec![copy(3, "req", ms(at, 7_000))],
            );
        }

        // Recipe 6: the hashtag on each day of the week, k + 1 events on day k; one just before the week, one at its
        // end, one tag in another case and one of another value.
        for k in 0..7_u64 {
            for j in 0..=k {
                let at = X + k * DAY + j * 60 + 30;
                b.add(
                    PB,
                    1,
                    at,
                    vec![tag("t", "bitcoin")],
                    "a hashtag",
                    vec![copy(4, "req", ms(at, 3_000))],
                );
            }
        }
        for (at, value) in [
            (X - 60, "bitcoin"),
            (X + WEEK, "bitcoin"),
            (X + 100, "Bitcoin"),
            (X + 200, "bitcoin2"),
        ] {
            b.add(
                PC,
                1,
                at,
                vec![tag("t", value)],
                "a hashtag",
                vec![copy(4, "req", ms(at, 3_000))],
            );
        }

        // Recipe 8: live copies of 4 kinds in the week of recipes 6 and 8, one live copy each; 2 events of kind 1 came
        // 120 s before their created_at. Recipe 10: three of kind 1 hold the word in three cases.
        let mut i = 0_u64;
        for (kind, count, head) in [
            (1, 21, &[-120_000, -120_000][..]),
            (7, 11, &[][..]),
            (6, 5, &[][..]),
            (0, 3, &[][..]),
        ] {
            for delay in delays(count, head) {
                i += 1;
                let at = X + 2 * DAY + i * 600;
                let content = match (kind, i) {
                    (1, 3) => "with Negentropy".to_owned(),
                    (1, 8) => "NEGENTROPY sync".to_owned(),
                    (1, 11) => "about negentropy".to_owned(),
                    _ => format!("live {kind} {i}"),
                };
                let author = if i.is_multiple_of(2) { PB } else { PC };
                let relay = usize::try_from(i % 6).unwrap();
                b.add(
                    author,
                    kind,
                    at,
                    Vec::new(),
                    &content,
                    vec![copy(relay, "live", ms(at, delay))],
                );
            }
        }
        // What recipe 8 leaves out in its week: a gift wrap seen live, an event seen by req only, an event seen live
        // only in an import (and by req here). Recipe 10 leaves out its word in kind 30023, after the week.
        let at = X + 3 * DAY;
        b.add(
            PB,
            1059,
            at,
            Vec::new(),
            "a gift wrap",
            vec![copy(0, "live", ms(at, 5_000))],
        );
        b.add(
            PB,
            1,
            at + 1,
            Vec::new(),
            "seen by req",
            vec![copy(1, "req", ms(at + 1, 5_000))],
        );
        let copies = vec![
            imported(2, ms(at + 2, 5_000)),
            copy(3, "req", ms(at + 2, 9_000)),
        ];
        b.add(PC, 1, at + 2, Vec::new(), "seen live in an import", copies);
        let after = X + 8 * DAY;
        b.add(
            PC,
            30023,
            after,
            Vec::new(),
            "an article on negentropy",
            vec![copy(4, "req", ms(after, 5_000))],
        );

        // Recipe 14: restricted kinds in its week. Kind 4 on relay 0 by live twice, on relay 1 by req; after AUTH on
        // relays 2 and 3; in an import on relay 4. A gift wrap live on relay 1, kind 30078 by req on relay 2. Kind 4
        // before the week and kind 78 after it.
        let p = vec![tag("p", &pa)];
        let k4a = X - 2 * DAY;
        let copies = vec![
            copy(0, "live", ms(k4a, 1_000)),
            copy(1, "req", ms(k4a, 2_000)),
            auth(3, ms(k4a, 500)),
        ];
        b.add(PD, 4, k4a, p.clone(), "a message", copies);
        let k4b = X - 3 * DAY;
        let copies = vec![copy(0, "live", ms(k4b, 3_000)), imported(4, ms(k4b, 100))];
        b.add(PD, 4, k4b, p.clone(), "a message", copies);
        let k4c = X - DAY;
        b.add(PD, 4, k4c, p, "a message", vec![auth(2, ms(k4c, 700))]);
        let gift = X - 4 * DAY;
        b.add(
            PD,
            1059,
            gift,
            Vec::new(),
            "a gift wrap",
            vec![copy(1, "live", ms(gift, 1_500))],
        );
        let app = X - 5 * DAY;
        b.add(
            PD,
            30078,
            app,
            vec![tag("d", "app")],
            "app data",
            vec![copy(2, "req", ms(app, 2_500))],
        );
        let before = X - 8 * DAY;
        b.add(
            PD,
            4,
            before,
            Vec::new(),
            "a message",
            vec![copy(0, "live", ms(before, 1_000))],
        );
        b.add(
            PD,
            78,
            after,
            Vec::new(),
            "app data",
            vec![copy(0, "live", ms(after, 1_000))],
        );

        // Filler up to 200 events: older than every range; two hold the word of recipe 10.
        let fillers = [PB, PC, PD, PubKey([0xe5; 32]), PubKey([0xf6; 32])];
        let mut f = 0_u64;
        while b.events.len() < 200 {
            f += 1;
            let at = X - 20 * DAY + f * 60;
            let content = if f <= 2 {
                "negentropy, older".to_owned()
            } else {
                format!("filler {f}")
            };
            let author = fillers[usize::try_from(f % 5).unwrap()];
            let relay = usize::try_from(f % 6).unwrap();
            b.add(
                author,
                1,
                at,
                Vec::new(),
                &content,
                vec![copy(relay, "req", ms(at, 2_000))],
            );
        }
        Fixture {
            relays,
            events: b.events,
            e1,
        }
    }

    /// The copies of the fixture as `bb.sighting` gives them: one row per event, relay, method, access and import run,
    /// with the first arrival.
    fn sightings(&self) -> Vec<Sighting<'_>> {
        let mut rows: BTreeMap<(usize, usize, &str, &str, u16), i64> = BTreeMap::new();
        for (i, ev) in self.events.iter().enumerate() {
            for c in &ev.copies {
                let first = rows
                    .entry((i, c.relay, c.method, c.access, c.src))
                    .or_insert(c.recv_ms);
                *first = (*first).min(c.recv_ms);
            }
        }
        rows.into_iter()
            .map(|((i, relay, method, access, src), first)| Sighting {
                ev: &self.events[i].event,
                relay: &self.relays[relay],
                method,
                access,
                src,
                first_ms: first,
            })
            .collect()
    }
}

struct Sighting<'f> {
    ev: &'f Event,
    relay: &'f str,
    method: &'static str,
    access: &'static str,
    src: u16,
    first_ms: i64,
}

/// The kind policy of the fixture: every kind at `full`.
fn policy() -> &'static KindPolicy {
    static POLICY: std::sync::OnceLock<KindPolicy> = std::sync::OnceLock::new();
    POLICY.get_or_init(|| KindPolicy::all(Level::Full))
}

/// The copy of `e` that `relay` served by `method`, admitted as a known id whose signature fingerprint matches: `admit`
/// checks the id and not the signature (docs/spec/collect.md#verification-chain, step 8). The tests have no signer.
fn admitted(e: &Event, relay: bigbrotr_core::RelayId, method: Method, recv_ms: i64) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_000),
        method,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    let digest: [u8; 32] = Sha256::digest(e.sig).into();
    admit(&r, policy(), 1 << 20, |_| digest[..8].try_into().ok()).unwrap()
}

/// A database with the fixture: the relays in the registry, the copies of this installation through one epoch of the
/// writer of collect, the copies after AUTH and of the import as SQL rows of `sightings`. The user `canon_loader`
/// that the relay map logs in as (docs/spec/security.md#secrets) is in `deploy/clickhouse/users.d` of an
/// installation; the shared test engine has none, so the test makes it, with its one grant on this database.
async fn database(f: &Fixture) -> TempDb {
    let db = TempDb::without_fsync().await;
    db.make_views().await;
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    let mut ids = Vec::new();
    for url in &f.relays {
        ids.push(
            db.store()
                .relay_id(&canonical(url).unwrap(), "seed")
                .await
                .unwrap(),
        );
    }
    let mut epoch = testkit::epoch(1);
    let mut rows = Vec::new();
    for ev in &f.events {
        for c in &ev.copies {
            let method = if c.method == "live" {
                Method::Live
            } else {
                Method::Req
            };
            if c.access == "anon" && c.src == 0 {
                epoch.push(
                    admitted(&ev.event, ids[c.relay], method, c.recv_ms),
                    Seen::New,
                );
            } else {
                let stored = if c.access == "auth" {
                    "live_auth"
                } else {
                    c.method
                };
                rows.push(format!(
                    "({}, unhex('{}'), {}, '{stored}', {}, fromUnixTimestamp64Milli({}), 20800, {})",
                    ev.event.created_at,
                    hex::encode(ev.event.id.0),
                    ids[c.relay].0,
                    c.src,
                    c.recv_ms,
                    ev.event.kind.0
                ));
            }
        }
    }
    testkit::seal(&mut epoch, SEAL_MS, SEAL_MS);
    db.writer().await.commit(&epoch).await.unwrap();
    db.clickhouse()
        .query(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
            rows.join(", ")
        ))
        .execute()
        .await
        .unwrap();
    db
}

/// The fenced `sql` blocks of the page, by the number of their first line `-- N.`.
fn page() -> BTreeMap<u32, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide/sql-recipes.md");
    let text = std::fs::read_to_string(path).unwrap();
    let mut out = BTreeMap::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.trim() != "```sql" {
            continue;
        }
        let block: Vec<&str> = lines.by_ref().take_while(|l| l.trim() != "```").collect();
        let first = block.first().copied().unwrap_or_default();
        let number = first
            .strip_prefix("-- ")
            .and_then(|rest| rest.split_once('.'))
            .and_then(|(n, _)| n.parse::<u32>().ok())
            .unwrap_or_else(|| {
                panic!("a sql block that does not start with its -- N. line: {first:?}")
            });
        assert!(
            out.insert(number, block.join("\n")).is_none(),
            "recipe {number} twice"
        );
    }
    out
}

/// The text of recipe `n` as it runs on the fixture: the names of the views of `db`, then the values of the fixture
/// in place of the examples. The names first: a value of the fixture is never read as a name.
fn recipe(db: &TempDb, f: &Fixture, n: u32) -> String {
    let text = &page()[&n];
    let mut sql = Target {
        database: db.name().to_owned(),
        reads_threads: 1,
    }
    .statement(text);
    for (example, value) in table(f, n) {
        sql = sql.replace(example, &value);
    }
    sql.trim_end().trim_end_matches(';').to_owned()
}

/// The rows of `sql` as `reader`, as tab-separated fields, in the time zone UTC.
async fn run(db: &TempDb, sql: &str) -> Vec<Vec<String>> {
    let bytes = db
        .clickhouse_as(&db.reader().await)
        .query(sql)
        .with_setting("session_timezone", "UTC")
        .fetch_bytes("TSV")
        .unwrap()
        .collect()
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec())
        .unwrap()
        .lines()
        .map(|l| l.split('\t').map(str::to_owned).collect())
        .collect()
}

/// The UTC date of `days` since 1970-01-01, `YYYY-MM-DD` (the civil calendar of H. Hinnant, "chrono-Compatible
/// Low-Level Date Algorithms").
fn date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn day_of(created_at: u64) -> String {
    date(i64::try_from(created_at / DAY).unwrap())
}

/// A `DateTime64(3)` in UTC as ClickHouse writes it: `YYYY-MM-DD hh:mm:ss.mmm`.
fn utc_ms(ms: i64) -> String {
    let (days, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let (h, m, s, milli) = (
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1_000 % 60,
        rest % 1_000,
    );
    format!("{} {h:02}:{m:02}:{s:02}.{milli:03}", date(days))
}

/// `round(x, places)` of ClickHouse for the values of this fixture, none of which is halfway between two results.
fn round(x: f64, places: i32) -> f64 {
    let scale = 10_f64.powi(places);
    (x * scale).round() / scale
}

/// `quantile(level)` of ClickHouse for fewer values than its reservoir holds: the sorted values, interpolated at
/// `level * (n - 1)`.
fn quantile(level: f64, mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let (lo, hi) = around(level, v.len());
    if lo == hi {
        return v[lo];
    }
    let index = level * f64::from(u32::try_from(v.len() - 1).unwrap());
    let w = index - f64::from(u32::try_from(lo).unwrap());
    v[lo] * (1.0 - w) + v[hi] * w
}

fn row(fields: &[&dyn ToString]) -> Vec<String> {
    fields.iter().map(|f| f.to_string()).collect()
}

/// Recipe 1 by its definition: the event of `id`.
fn answer_1(f: &Fixture) -> Vec<Vec<String>> {
    let e = &f.events[f.e1].event;
    let content: String = e.content.chars().take(48).collect();
    vec![row(&[
        &hex::encode(e.id.0),
        &hex::encode(e.pubkey.0),
        &e.kind.0,
        &e.created_at,
        &"full",
        &content,
    ])]
}

/// Recipe 2 by its definition: the sightings of the event, the delay for a live copy of this installation, by
/// arrival, the first 6.
fn answer_2(f: &Fixture) -> Vec<Vec<String>> {
    let e1 = &f.events[f.e1].event;
    let mut rows: Vec<(i64, Vec<String>)> = f
        .sightings()
        .into_iter()
        .filter(|s| s.ev.id == e1.id)
        .map(|s| {
            let delay = if s.method == "live" && s.src == 0 {
                let d = s.first_ms - i64::try_from(e1.created_at).unwrap() * 1_000;
                round(f64::from(i32::try_from(d).unwrap()) / 1_000.0, 2).to_string()
            } else {
                "\\N".to_owned()
            };
            (
                s.first_ms,
                row(&[&s.relay, &s.method, &utc_ms(s.first_ms), &delay]),
            )
        })
        .collect();
    rows.sort_by_key(|(first, _)| *first);
    rows.into_iter().take(6).map(|(_, r)| r).collect()
}

/// Recipe 4 by its definition: the events of PA by kind, by its whole key, the most first.
fn answer_4(f: &Fixture) -> Vec<Vec<String>> {
    let mut by_kind: BTreeMap<u16, Vec<u64>> = BTreeMap::new();
    for e in f.events.iter().map(|e| &e.event) {
        if e.pubkey == PA {
            by_kind.entry(e.kind.0).or_default().push(e.created_at);
        }
    }
    let mut rows: Vec<_> = by_kind.into_iter().collect();
    rows.sort_by_key(|(_, at)| std::cmp::Reverse(at.len()));
    rows.iter()
        .map(|(kind, at)| {
            row(&[
                kind,
                &at.len(),
                at.iter().min().unwrap(),
                at.iter().max().unwrap(),
            ])
        })
        .collect()
}

/// Recipe 5 by its definition: the events since T30 with the tag `p` = PA, by kind, the most first.
fn answer_5(f: &Fixture) -> Vec<Vec<String>> {
    let pa = hex::encode(PA.0);
    let mut by_kind: BTreeMap<u16, (usize, BTreeSet<[u8; 32]>)> = BTreeMap::new();
    for e in f.events.iter().map(|e| &e.event) {
        if e.created_at >= T30 && e.tags.iter().any(|t| t[0] == "p" && t[1] == pa) {
            let k = by_kind.entry(e.kind.0).or_default();
            k.0 += 1;
            k.1.insert(e.pubkey.0);
        }
    }
    let mut rows: Vec<_> = by_kind.into_iter().collect();
    rows.sort_by_key(|(_, (events, _))| std::cmp::Reverse(*events));
    rows.iter()
        .map(|(kind, (events, authors))| row(&[kind, events, &authors.len()]))
        .collect()
}

/// Recipe 6 by its definition: the events of the week with the tag `t` = `bitcoin`, by UTC day.
fn answer_6(f: &Fixture) -> Vec<Vec<String>> {
    let mut by_day: BTreeMap<String, usize> = BTreeMap::new();
    for e in f.events.iter().map(|e| &e.event) {
        if (X..X + WEEK).contains(&e.created_at)
            && e.tags.iter().any(|t| t[0] == "t" && t[1] == "bitcoin")
        {
            *by_day.entry(day_of(e.created_at)).or_default() += 1;
        }
    }
    by_day.iter().map(|(day, n)| row(&[day, n])).collect()
}

/// What recipes 8 and 14 leave out, each `true` as on the page; `false` takes that filter away.
#[derive(Clone, Copy)]
struct Filters {
    /// Recipe 8: no gift wrap.
    no_gift_wrap: bool,
    /// Recipe 8: live copies only.
    live_only: bool,
    /// Recipes 8 and 14: copies of this installation only.
    local_only: bool,
    /// Recipe 14: copies without AUTH only.
    anon_only: bool,
}

const PAGE: Filters = Filters {
    no_gift_wrap: true,
    live_only: true,
    local_only: true,
    anon_only: true,
};

/// Recipe 8 by its definition: per event of the week, the delay of its first copy; per kind the percentiles, the
/// events that came more than 60 s before their created_at, the events; the 5 kinds with the most events.
fn answer_8(f: &Fixture, filters: Filters) -> Vec<Vec<String>> {
    let mut first: BTreeMap<[u8; 32], (&Event, i64)> = BTreeMap::new();
    for s in f.sightings() {
        if (filters.live_only && s.method != "live")
            || (filters.local_only && s.src != 0)
            || (filters.no_gift_wrap && s.ev.kind.0 == 1059)
            || !(X..X + WEEK).contains(&s.ev.created_at)
        {
            continue;
        }
        let e = first.entry(s.ev.id.0).or_insert((s.ev, s.first_ms));
        e.1 = e.1.min(s.first_ms);
    }
    let mut by_kind: BTreeMap<u16, Vec<f64>> = BTreeMap::new();
    for (e, first_ms) in first.values() {
        let d = first_ms - i64::try_from(e.created_at).unwrap() * 1_000;
        by_kind
            .entry(e.kind.0)
            .or_default()
            .push(f64::from(i32::try_from(d).unwrap()) / 1_000.0);
    }
    let mut rows: Vec<(u16, Vec<f64>)> = by_kind.into_iter().collect();
    rows.sort_by_key(|(_, d)| std::cmp::Reverse(d.len()));
    rows.into_iter()
        .take(5)
        .map(|(kind, d)| {
            row(&[
                &kind,
                &round(quantile(0.5, d.clone()), 2),
                &round(quantile(0.95, d.clone()), 1),
                &d.iter().filter(|x| **x < -60.0).count(),
                &d.len(),
            ])
        })
        .collect()
}

/// Recipe 10 by its definition: kind 1 since R10 whose content holds the word in any case.
fn answer_10(f: &Fixture) -> Vec<Vec<String>> {
    let hits: Vec<&Event> = f
        .events
        .iter()
        .map(|e| &e.event)
        .filter(|e| {
            e.kind.0 == 1 && e.created_at >= R10 && e.content.to_lowercase().contains("negentropy")
        })
        .collect();
    let authors: BTreeSet<[u8; 32]> = hits.iter().map(|e| e.pubkey.0).collect();
    vec![row(&[&hits.len(), &authors.len()])]
}

/// The ids of one relay and kind of recipe 14, with their first and last arrival.
type Group = (BTreeSet<[u8; 32]>, i64, i64);

/// Recipe 14 by its definition: the copies of restricted kinds in its week, live or req, by relay and kind.
fn answer_14(f: &Fixture, filters: Filters) -> Vec<Vec<String>> {
    let mut by: BTreeMap<(&str, u16), Group> = BTreeMap::new();
    for s in f.sightings() {
        if !RESTRICTED.contains(&s.ev.kind.0)
            || (filters.anon_only && s.access != "anon")
            || (filters.local_only && s.src != 0)
            || !(X - WEEK..X).contains(&s.ev.created_at)
        {
            continue;
        }
        let g = by
            .entry((s.relay, s.ev.kind.0))
            .or_insert((BTreeSet::new(), i64::MAX, i64::MIN));
        g.0.insert(s.ev.id.0);
        g.1 = g.1.min(s.first_ms);
        g.2 = g.2.max(s.first_ms);
    }
    by.iter()
        .map(|((relay, kind), (ids, first, last))| {
            row(&[relay, kind, &ids.len(), &utc_ms(*first), &utc_ms(*last)])
        })
        .collect()
}

/// Runs recipe `n` and compares it with `want`.
async fn check(n: u32, answer: fn(&Fixture) -> Vec<Vec<String>>) {
    let f = Fixture::new();
    let want = answer(&f);
    assert!(!want.is_empty(), "recipe {n}: the fixture gives no row");
    let db = database(&f).await;
    assert_eq!(run(&db, &recipe(&db, &f, n)).await, want, "recipe {n}");
}

// Property: the page holds exactly the eighteen recipes, each a fenced sql block that starts with its `-- N.` line, and
// the fixture holds 200 events on 6 relays. Those of v0.4 run in the tests of the export, whose record the jobs have
// filled. Source of truth: docs/spec/api.md#sql-recipes.
#[test]
fn page_holds_the_recipes() {
    assert_eq!(
        page().into_keys().collect::<Vec<_>>(),
        Vec::from_iter(1..=18)
    );
    let f = Fixture::new();
    assert_eq!((f.events.len(), f.relays.len()), (200, 6));
}

// Property: recipe 1 gives the event of the id, its first 48 bytes of content. Source of truth: the fixture event.
#[tokio::test]
async fn recipe_1() {
    check(1, answer_1).await;
}

// Property: recipe 2 gives the first 6 of the 7 sightings of the event by arrival, the imported one first, with the
// delay of each live copy of this installation and none for the others. Source of truth: the copies of the fixture.
#[tokio::test]
async fn recipe_2() {
    let f = Fixture::new();
    assert_eq!(
        f.sightings()
            .iter()
            .filter(|s| s.ev.id == f.events[f.e1].event.id)
            .count(),
        7
    );
    check(2, answer_2).await;
}

// Property: recipe 4 gives the events of each kind of the author with their first and last time, not those of the author
// whose key shares its first 8 bytes. Source of truth: the events of the fixture.
#[tokio::test]
async fn recipe_4() {
    assert_eq!(
        answer_4(&Fixture::new()),
        [
            row(&[&0, &1, &(X - 10 * DAY), &(X - 10 * DAY)]),
            row(&[&1, &1, &(X - 3_600), &(X - 3_600)]),
            row(&[&3, &1, &(X - 5 * DAY), &(X - 5 * DAY)]),
            row(&[&7, &1, &(X + 2 * DAY), &(X + 2 * DAY)]),
        ]
    );
    check(4, answer_4).await;
}

// Property: recipe 5 gives, by kind, the events since T30 that tag the key with `p`, and their authors; not an older
// event, a tag `P` or a tag of another key. Source of truth: the tags of the fixture.
#[tokio::test]
async fn recipe_5() {
    assert_eq!(
        answer_5(&Fixture::new()),
        [
            row(&[&1, &3, &2]),
            row(&[&7, &2, &2]),
            row(&[&9735, &1, &1])
        ]
    );
    check(5, answer_5).await;
}

// Property: recipe 6 gives the events of the hashtag on each day of its week, k + 1 on day k; not just before the
// week, at its end, in another case or of another value. Source of truth: the tags of the fixture.
#[tokio::test]
async fn recipe_6() {
    let want = answer_6(&Fixture::new());
    assert_eq!(
        want.iter()
            .map(|r| r[1].parse::<u64>().unwrap())
            .collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7]
    );
    check(6, answer_6).await;
}

// Property: recipe 8 gives, for the 4 kinds of live copies of its week, the median and the 95th percentile of the
// delay of the first live copy of each event, the events that came more than 60 s early, and the events, the most
// first. Source of truth: the arrivals of the fixture and the interpolation of `quantile`.
#[tokio::test]
async fn recipe_8() {
    let want = answer_8(&Fixture::new(), PAGE);
    assert_eq!(
        want.iter().map(|r| r[0].as_str()).collect::<Vec<_>>(),
        ["1", "7", "6", "0"]
    );
    assert_eq!(want[0][3], "2", "two events of kind 1 came 120 s early");
    check(8, |f| answer_8(f, PAGE)).await;
}

// Property: recipe 10 counts the kind 1 events since its start whose content holds the word in any case, and their
// authors; not an older event or another kind. Source of truth: the contents of the fixture.
#[tokio::test]
async fn recipe_10() {
    assert_eq!(answer_10(&Fixture::new()), [row(&[&3, &2])]);
    check(10, answer_10).await;
}

// Property: recipe 14 gives, by relay and kind, the restricted events of its week served by live or req without
// AUTH, with the first and the last arrival. Source of truth: the copies of the fixture.
#[tokio::test]
async fn recipe_14() {
    assert_eq!(answer_14(&Fixture::new(), PAGE).len(), 4);
    check(14, |f| answer_14(f, PAGE)).await;
}

// Property: the fixture holds each row that recipes 8 and 14 must leave out, and their filters leave it out. Recipe 8
// as on the page counts no gift wrap, no copy by req and no imported copy; the same recipe with one of those filters
// taken away gives another answer, the one of the definition without that filter. Recipe 14 as on the page counts no
// copy after AUTH; without that filter it counts them on relays 2 and 3. Source of truth: the copies of the fixture.
#[tokio::test]
async fn confounding_rows_left_out() {
    let f = Fixture::new();
    let db = database(&f).await;
    let eight = recipe(&db, &f, 8);
    assert_eq!(run(&db, &eight).await, answer_8(&f, PAGE));
    // Without a filter the percentiles mix delays that are not on a plateau: the kinds, the early events and the
    // events tell the answers apart.
    let counts = |rows: Vec<Vec<String>>| -> Vec<[String; 3]> {
        rows.into_iter()
            .map(|r| [r[0].clone(), r[3].clone(), r[4].clone()])
            .collect()
    };
    for (filter, without) in [
        (
            "kind != 1059 AND ",
            Filters {
                no_gift_wrap: false,
                ..PAGE
            },
        ),
        (
            "method = 'live' AND ",
            Filters {
                live_only: false,
                ..PAGE
            },
        ),
        (
            "import_id IS NULL AND ",
            Filters {
                local_only: false,
                ..PAGE
            },
        ),
    ] {
        assert_eq!(eight.matches(filter).count(), 1, "{filter}");
        let want = counts(answer_8(&f, without));
        assert_ne!(
            want,
            counts(answer_8(&f, PAGE)),
            "the fixture holds a row that {filter:?} leaves out"
        );
        assert_eq!(
            counts(run(&db, &eight.replace(filter, "")).await),
            want,
            "{filter}"
        );
    }
    let fourteen = recipe(&db, &f, 14);
    assert_eq!(run(&db, &fourteen).await, answer_14(&f, PAGE));
    let filter = "access = 'anon' AND ";
    assert_eq!(fourteen.matches(filter).count(), 1);
    let want = answer_14(
        &f,
        Filters {
            anon_only: false,
            ..PAGE
        },
    );
    assert_eq!(want.len(), 6, "kind 4 after AUTH on relays 2 and 3");
    assert_eq!(run(&db, &fourteen.replace(filter, "")).await, want);
}
