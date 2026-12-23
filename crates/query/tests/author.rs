//! The document of one author (docs/spec/api.md#res-author): the outbox check, the relays where the events are, and the
//! parts that the statistics tables do not give yet.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use bigbrotr_core::doc::{AuthorDoc, DeclaredRelay, FoundOn, Marker, MissingWord, Stored};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level, PubKey};
use bigbrotr_query::{Query, ReadError};
use bigbrotr_store::pg::rows::marked_day::Locator;
use bigbrotr_store::testkit::TempDb;

use common::{ANSWER, budget, database, done, query, query_storing, rebuild, run, too_broad};

/// The insert day 2026-12-09, the last closed one.
const D: u16 = 20_796;
const DAY: u64 = 86_400;
const A: [u8; 32] = [0xaa; 32];
const TABLES: [&str; 6] = [
    "author_kind",
    "author_relay",
    "coverage_span",
    "relay_declared",
    "relay_list",
    "write_relay_span",
];

/// 12:00 UTC of the day `days` before `D`.
fn ago(days: u64) -> u64 {
    (u64::from(D) - days) * DAY + DAY / 2
}

/// 00:00 UTC of the day `days` before `D`.
fn start(days: u64) -> u64 {
    ago(days) - DAY / 2
}

/// A stored event: its id is the byte `n` 32 times.
async fn event(db: &TempDb, n: u8, key: [u8; 32], kind: u16, created_at: u64, tags: &str) {
    insert(db, n, key, kind, created_at, tags, "full", D).await;
}

#[allow(clippy::too_many_arguments)] // the columns of one row
async fn insert(
    db: &TempDb,
    n: u8,
    key: [u8; 32],
    kind: u16,
    created_at: u64,
    tags: &str,
    level: &str,
    ins: u16,
) {
    run(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES \
             ({kind}, unhex('{}'), {created_at}, unhex(repeat('{n:02x}', 32)), unhex(repeat('00', 64)), {tags}, 'x', 1, \
              '{level}', {ins})",
            hex::encode(key)
        ),
    )
    .await;
    run(
        db,
        &format!(
            "INSERT INTO by_author VALUES (unhex('{}'), {created_at}, {kind}, unhex(repeat('{n:02x}', 8)))",
            hex::encode(&key[..8])
        ),
    )
    .await;
}

/// A sighting of the event `n` on the address `relay` at noon of the insert day `ins`.
async fn seen(db: &TempDb, n: u8, relay: u32, ins: u16) {
    run(
        db,
        &format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, {relay}, 'req', 0, fromUnixTimestamp64Milli({}), {ins}, kind FROM events \
             WHERE id = unhex(repeat('{n:02x}', 32))",
            (u64::from(ins) * DAY + DAY / 2) * 1_000
        ),
    )
    .await;
}

/// The registry `wss://r<id>.example` of these addresses.
async fn relays(db: &TempDb, ids: impl IntoIterator<Item = u32>) {
    let rows: Vec<String> = ids
        .into_iter()
        .map(|id| format!("({id}, 'wss://r{id}.example', 'clearnet', 0, now64(3), 'seed')"))
        .collect();
    run(
        db,
        &format!(
            "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
}

/// What the job of the day `day` writes of the relay lists: one version for each of `versions`, `(created_at, id, the
/// addresses for writes)`, and the current list of the key.
async fn lists(db: &TempDb, key: [u8; 32], versions: &[(u64, u8, &[u32])], reads: &[u32]) {
    let key = hex::encode(key);
    let mut rows = Vec::new();
    for (i, (from, n, writes)) in versions.iter().enumerate() {
        let to = versions.get(i + 1).map_or(u64::MAX, |next| next.0);
        let urls = writes.iter().map(|id| format!("wss://r{id}.example"));
        for url in urls.chain([String::new()]) {
            rows.push(format!(
                "(unhex('{key}'), '{url}', {from}, {to}, unhex(repeat('{n:02x}', 32)), 1)"
            ));
        }
    }
    run(
        db,
        &format!("INSERT INTO write_relay_span VALUES {}", rows.join(", ")),
    )
    .await;
    let writes = versions.last().unwrap().2.iter().map(|id| (id, "write"));
    let rows: Vec<String> = writes
        .chain(reads.iter().map(|id| (id, "read")))
        .map(|(id, marker)| format!("(unhex('{key}'), 'wss://r{id}.example', '{marker}')"))
        .collect();
    run(
        db,
        &format!("INSERT INTO relay_list VALUES {}", rows.join(", ")),
    )
    .await;
}

/// The row of a relay in `coverage_span` by the job of the day `day`: `spans` as `(from, to, skipped)`.
async fn covered(db: &TempDb, relay: u32, spans: &[(u64, u64, &str)], holes: &[u64], day: u16) {
    let spans: Vec<String> = spans
        .iter()
        .map(|(from, to, skipped)| format!("({from}, {to}, [{skipped}])"))
        .collect();
    run(
        db,
        &format!(
            "INSERT INTO coverage_span VALUES ({relay}, 'anon', 'req', [{}], {holes:?}, [], {day})",
            spans.join(", ")
        ),
    )
    .await;
}

/// A session of collect on the address `relay` that ended on the day `day`.
async fn session(db: &TempDb, relay: u32, day: u16) {
    let started = u64::from(day) * DAY + 100;
    run(
        db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES ({relay}, {relay}, 'anon', 'req', '{{}}', 0, 0, {started}, {}, 'ok')",
            started + 10
        ),
    )
    .await;
}

/// The rows of the steps `current` and `author_kind` of the day job, from the events of the days up to `day`, and the
/// checkpoint of every table that the document reads.
async fn close(db: &TempDb, day: u16) {
    for sql in [
        "TRUNCATE TABLE author_kind".to_owned(),
        format!(
            "INSERT INTO author_kind SELECT pubkey, kind, count(), min(created_at), max(created_at), min(ins) \
             FROM events FINAL WHERE ins <= {day} GROUP BY pubkey, kind"
        ),
        format!(
            "INSERT INTO current SELECT kind, pubkey, '', max((created_at, bitNot(id))), 1 \
             FROM events FINAL WHERE ins <= {day} AND kind IN (0, 3, 10002) GROUP BY kind, pubkey"
        ),
    ] {
        run(db, &sql).await;
    }
    for table in TABLES {
        done(db, table, day, "ok").await;
    }
}

async fn author(q: &Query, key: [u8; 32]) -> AuthorDoc {
    q.author(&PubKey(key), ANSWER).await.unwrap()
}

fn missing(doc: &AuthorDoc) -> Vec<(&str, MissingWord)> {
    let words = doc.missing.0.iter();
    words.map(|(field, word)| (field.as_str(), *word)).collect()
}

/// `relay seen/expected`, or the reason, of each item of `relay_list`, in its order.
fn outbox(doc: &AuthorDoc) -> Vec<String> {
    let line = |r: &DeclaredRelay| {
        let relay = r
            .relay
            .trim_start_matches("wss://")
            .trim_end_matches(".example");
        match (r.reason, r.share) {
            (None, Some(share)) => {
                format!(
                    "{relay} {}/{} {share}",
                    r.seen.unwrap(),
                    r.expected.unwrap()
                )
            }
            (Some(reason), None) => format!("{relay} {reason:?}"),
            other => panic!("{relay}: {other:?}"),
        }
    };
    doc.relay_list.iter().flatten().map(line).collect()
}

const TAGS: &str = "[]";
/// The kinds that a session of history always skips.
const EPHEMERAL: &str = "(20000, 29999)";

/// The author `A` with a list of the day before the window and one of 20 days ago:
///
/// | event | kind | days ago | |
/// |---|---|---|---|
/// | 1, 2 | 1 | 60, 50 | in 2026-10, under the first list |
/// | 3 | 1 | 30 | under the first list |
/// | 4 | 4 | 30 | restricted |
/// | 5 | 10002 | 20 | the second list itself |
/// | 6, 7 | 1, 7 | 15, 10 | |
/// | 8 | 1 | 5 | in the gap of r1 |
/// | 9 | 1 | 2 | the saturated second of r1 |
/// | 10 | 30023 | 3 | a kind that r1 skips |
/// | 11 | 1 | 91 | before the window |
/// | 12 | 1 | 1 | a day before the end, and it came after the last closed day |
///
/// The first list names r1, r4, r6 and r10; the second also r3 and r5, and r9 for reads.
async fn outbox_record() -> TempDb {
    let db = database().await;
    relays(&db, (1..=10).chain([20, 21, 22])).await;
    run(
        &db,
        "INSERT INTO relay_canon VALUES (8, 1, 1, now64(3), 'alias-test')",
    )
    .await;
    run(
        &db,
        &format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    )
    .await;
    let first: &[u32] = &[1, 4, 6, 10];
    let second: &[u32] = &[1, 3, 4, 5, 6, 10];
    for (n, kind, days) in [
        (0xf1, 10_002, 100),
        (1, 1, 60),
        (2, 1, 50),
        (3, 1, 30),
        (4, 4, 30),
        (5, 10_002, 20),
        (6, 1, 15),
        (7, 7, 10),
        (8, 1, 5),
        (9, 1, 2),
        (10, 30_023, 3),
        (11, 1, 91),
    ] {
        event(&db, n, A, kind, ago(days), "[['r', 'wss://r1.example']]").await;
    }
    insert(&db, 12, A, 1, ago(1), TAGS, "full", D + 1).await;
    lists(
        &db,
        A,
        &[(ago(100), 0xf1, first), (ago(20), 5, second)],
        &[9],
    )
    .await;
    // Another key with the first 8 bytes of `A`: an event that no read of `A` counts.
    let mut near = A;
    near[31] = 0;
    event(&db, 13, near, 1, ago(12), TAGS).await;

    let end = start(0) + DAY;
    let both = format!("{EPHEMERAL}, (30023, 30023)");
    let spans = [
        (start(100), start(6), EPHEMERAL),
        (start(4), end, both.as_str()),
    ];
    covered(&db, 1, &spans, &[ago(2)], D).await;
    for relay in [3, 4, 10] {
        covered(&db, relay, &[(0, end, EPHEMERAL)], &[], D).await;
    }
    covered(&db, 6, &[], &[], D).await;
    for relay in [1, 3, 4, 6, 10] {
        session(&db, relay, D - 1).await;
    }
    // r5: collect stopped to read it before the window, and the census still checks it
    session(&db, 5, D - 95).await;
    run(
        &db,
        &format!(
            "INSERT INTO checks (type, host, relay, at, method, status) VALUES ('open', 5, 5, {}, 1, 'ok')",
            ago(3)
        ),
    )
    .await;
    // the events up to 12 days ago are below the horizon of r4, all are below the one of r10
    for (relay, t_min) in [(4, start(12)), (10, end)] {
        run(
            &db,
            &format!(
                "INSERT INTO retention VALUES ({relay}, {}, {relay}, 'anon', 0, {t_min}, 1)",
                ago(1)
            ),
        )
        .await;
    }
    // On r1, of 1, 2, 3, 5, 6 and 7: all but 3, one through its other address, one after the last closed day.
    for (n, relay, ins) in [
        (1, 1, D),
        (2, 8, D),
        (5, 1, D),
        (6, 1, D),
        (7, 1, D + 1),
        (4, 1, D),
        (8, 1, D),
        (12, 1, D + 1),
        (13, 1, D),
        // On r3, of 5 to 10: only 6. The event 1 is older than the list that names r3.
        (1, 3, D),
        (6, 3, D),
        // On r4, of 7 to 10: only 10.
        (10, 4, D),
        (3, 4, D),
        (1, 10, D),
    ] {
        seen(&db, n, relay, ins).await;
    }
    db
}

/// The rows of `author_relay` and `relay_declared`: `(relay, events of A, declared share in percent)`.
async fn found(db: &TempDb, rows: &[(u32, u64, u64)]) {
    let key = hex::encode(&A[..8]);
    for (relay, events, share) in rows {
        for sql in [
            // in two insert days, the later one first
            format!("INSERT INTO author_relay VALUES (unhex('{key}'), {relay}, {D}, 1)"),
            format!(
                "INSERT INTO author_relay VALUES (unhex('{key}'), {relay}, {}, {})",
                D - 7,
                events - 1
            ),
            format!("INSERT INTO relay_declared VALUES ({relay}, 100, {share}, 10, 5)"),
        ] {
            run(db, &sql).await;
        }
    }
}

// Property: the outbox check counts for each declared relay only the events that the relay was expected to hold, and
// says why it expects none; a prune of the sightings of a month takes its events out of `expected`, with the same answer
// before and after the job cuts the month out of the covered windows; a relay that holds 90 % of the events and whose
// events seldom come from authors who declare it is not listed. Source of truth: the counts by hand from the rows of
// `outbox_record`, by the five tests and the order of the reasons of docs/spec/api.md#res-author.
#[tokio::test]
async fn outbox_share_direct() {
    let db = outbox_record().await;
    close(&db, D).await;
    // `A` has 13 stored events, 12 of them up to the last closed day.
    found(&db, &[(1, 12, 90), (20, 11, 49), (21, 11, 50), (22, 10, 0)]).await;
    let q = query(&db).await;

    let doc = author(&q, A).await;
    let whole = [
        "r1 5/6 0.8333",
        "r10 BelowRetention",
        "r3 1/6 0.1667",
        "r4 1/4 0.25",
        "r5 NotCollected",
        "r6 NotCovered",
        "r9 NotDeclaredForWrites",
    ];
    assert_eq!(outbox(&doc), whole);
    let list = doc.relay_list.as_ref().unwrap();
    assert_eq!(list[6].marker, Marker::Read);
    for (i, since) in [(0, Some(ago(100))), (2, Some(ago(20))), (6, None)] {
        assert_eq!(list[i].declared_since, since, "{}", list[i].relay);
    }
    assert_eq!(doc.last, "90d");
    assert_eq!(doc.complete_to.as_deref(), Some("2026-12-09"));

    // 11 of 12 is over 90 %, 10 of 12 is not
    assert_eq!(doc.events.unwrap().total, 12);
    let ids =
        |found: Vec<&FoundOn>| -> Vec<String> { found.iter().map(|f| f.relay.clone()).collect() };
    let all = [1, 20, 21, 22].map(|id| format!("wss://r{id}.example"));
    assert_eq!(ids(doc.found_on.iter().flatten().collect()), all);
    assert_eq!(
        ids(doc.listed().collect()),
        [0, 2, 3].map(|i: usize| all[i].clone())
    );

    // An author with every event of the window in 2026-10, and one whose only event of the window is restricted.
    let (b, c) = ([0xbb; 32], [0xcc; 32]);
    for (key, n, kind) in [(b, 0x21, 1), (c, 0x31, 4)] {
        event(&db, n, key, kind, ago(55), TAGS).await;
        event(
            &db,
            n + 1,
            key,
            10_002,
            ago(120),
            "[['r', 'wss://r1.example']]",
        )
        .await;
        lists(&db, key, &[(ago(120), n + 1, &[1])], &[]).await;
    }
    close(&db, D).await;
    assert_eq!(outbox(&author(&q, b).await), ["r1 0/1 0"]);
    assert_eq!(outbox(&author(&q, c).await), ["r1 NoEvents"]);

    // `prune --provenance --month 2026-10`, first still running
    for (state, step) in [("running", 0), ("done", 3)] {
        run(
            &db,
            &format!(
                "INSERT INTO prune_log VALUES (1, {}, 'provenance', '[202610]', ['sightings'], '{state}', {step}, 4, \
                 now64(3))",
                ago(0)
            ),
        )
        .await;
        let removed = [
            "r1 3/4 0.75",
            "r10 BelowRetention",
            "r3 1/6 0.1667",
            "r4 1/4 0.25",
            "r5 NotCollected",
            "r6 NotCovered",
            "r9 NotDeclaredForWrites",
        ];
        assert_eq!(outbox(&author(&q, A).await), removed, "{state}");
        assert_eq!(outbox(&author(&q, b).await), ["r1 Removed"], "{state}");
        run(
            &db,
            "ALTER TABLE sightings DELETE WHERE toYYYYMM(toDateTime(created_at, 'UTC')) = 202610 \
             SETTINGS mutations_sync = 1",
        )
        .await;
        assert_eq!(outbox(&author(&q, A).await), removed, "{state}");
    }

    // The next day closes: its job cuts the month out of the spans, and the rest of the day is not covered yet.
    let (october, november) = (start(69), start(38));
    let spans = [
        (start(100), october, EPHEMERAL),
        (november, start(6), EPHEMERAL),
        (start(4), start(2), "(20000, 29999), (30023, 30023)"),
    ];
    covered(&db, 1, &spans, &[], D + 1).await;
    close(&db, D + 1).await;
    assert_eq!(outbox(&author(&q, b).await), ["r1 Removed"]);
    assert_eq!(outbox(&author(&q, A).await)[0], "r1 3/4 0.75");
}

// Property (the race: the day closes between two reads): while the job writes the tables of the next day, the rows of
// that day stand beside the checkpoint of the day before. A window that only the new row covers makes no miss of an
// event that the relay gave on that day. Source of truth: the relay served every event of the author, by the rows
// written here.
#[tokio::test]
async fn day_closes_beside_the_check() {
    let db = database().await;
    relays(&db, [1]).await;
    event(&db, 1, A, 10_002, ago(3), "[['r', 'wss://r1.example']]").await;
    event(&db, 2, A, 1, ago(2), TAGS).await;
    lists(&db, A, &[(ago(3), 1, &[1])], &[]).await;
    session(&db, 1, D).await;
    covered(&db, 1, &[(0, start(2), "")], &[], D).await;
    seen(&db, 1, 1, D).await;
    close(&db, D).await;
    let q = query(&db).await;
    assert_eq!(outbox(&author(&q, A).await), ["r1 1/1 1"]);

    // a session of the next day gives the event 2; its step has ended, its checkpoint is not written
    seen(&db, 2, 1, D + 1).await;
    covered(&db, 1, &[(0, start(0) + 2 * DAY, "")], &[], D + 1).await;
    let doc = author(&q, A).await;
    assert_eq!(outbox(&doc), ["r1 2/2 1"]);
    assert_eq!(doc.complete_to.as_deref(), Some("2026-12-09"));
}

// Property (the restricted cases): an event whose copies were not written, because provenance was off on or after its
// insert day, is never a miss: the reason says "not recorded", and `found_on` is `null` with the same word while it is
// off. Turned on again, the events that came after that day count. Source of truth: the periods of `config_log` written
// here, and docs/spec/config.md#provenance ("not recorded", never "zero relays").
#[tokio::test]
async fn provenance_off_is_no_miss() {
    let db = database().await;
    relays(&db, [1]).await;
    event(&db, 1, A, 10_002, ago(80), "[['r', 'wss://r1.example']]").await;
    lists(&db, A, &[(ago(80), 1, &[1])], &[]).await;
    session(&db, 1, D).await;
    covered(&db, 1, &[(0, start(0) + DAY, "")], &[], D).await;
    close(&db, D).await;
    let config = async |at: u64, provenance: &str| {
        run(
            &db,
            &format!(
                "INSERT INTO config_log (at, provenance, levels, since) VALUES ({at}, '{provenance}', '{{}}', 0)"
            ),
        )
        .await;
    };
    let q = query(&db).await;
    config(ago(90), "all").await;
    let doc = author(&q, A).await;
    assert_eq!(
        (outbox(&doc), missing(&doc)),
        (vec!["r1 0/1 0".to_owned()], vec![])
    );
    assert_eq!(doc.found_on, Some(vec![]));

    // off since the insert day of the event
    config(ago(0), "off").await;
    let doc = author(&q, A).await;
    assert_eq!(outbox(&doc), ["r1 NotRecorded"]);
    assert_eq!(doc.found_on, None);
    assert_eq!(missing(&doc), [("found_on", MissingWord::NotRecorded)]);

    // on again from the next day: an event of that day may miss sightings, one of the day after does not
    config(ago(0) + DAY, "all").await;
    insert(&db, 2, A, 1, ago(5), TAGS, "full", D + 1).await;
    insert(&db, 3, A, 1, ago(4), TAGS, "full", D + 2).await;
    covered(&db, 1, &[(0, start(0) + 3 * DAY, "")], &[], D + 2).await;
    close(&db, D + 2).await;
    let doc = author(&q, A).await;
    assert_eq!(
        (outbox(&doc), missing(&doc)),
        (vec!["r1 0/1 0".to_owned()], vec![])
    );
}

mod document {
    use super::*;

    // Property: a key with only kind 1059 events is a gift-wrap key and still shows its kinds; any other key is counted
    // without them. A key with no stored event is `404`, and `503` while `by_author` can lack rows, also when the key
    // shares its first 8 bytes with a stored author. `declared_since` is the version from which each list named the
    // relay, `first_insert_day` the first day of a sighting on it. Source of truth: the events written here, and a
    // direct query over the sightings.
    #[tokio::test]
    async fn gift_wrap_key() {
        let db = database().await;
        relays(&db, [1, 2]).await;
        let wraps = [0xbb; 32];
        for n in 1..=3 {
            event(&db, n, wraps, 1059, ago(n.into()), TAGS).await;
        }
        event(&db, 0x11, A, 10_002, ago(70), "[['r', 'wss://r1.example']]").await;
        event(&db, 0x12, A, 10_002, ago(40), "[['r', 'wss://r2.example']]").await;
        event(
            &db,
            0x13,
            A,
            10_002,
            ago(10),
            "[['r', 'wss://r1.example'], ['r', 'wss://r2.example']]",
        )
        .await;
        event(&db, 0x14, A, 1059, ago(9), TAGS).await;
        event(&db, 0x15, A, 1, ago(200), TAGS).await;
        // r1 left the list and came back
        let versions: &[(u64, u8, &[u32])] = &[
            (ago(70), 0x11, &[1]),
            (ago(40), 0x12, &[2]),
            (ago(10), 0x13, &[1, 2]),
        ];
        lists(&db, A, versions, &[]).await;
        for (n, relay, ins) in [
            (0x11, 1, D - 3),
            (0x12, 1, D - 8),
            (0x13, 1, D),
            (0x15, 2, D - 1),
        ] {
            seen(&db, n, relay, ins).await;
        }
        run(
            &db,
            "INSERT INTO author_relay SELECT substring(e.pubkey, 1, 8), s.relay, s.ins, count() \
             FROM sightings AS s INNER JOIN events AS e ON e.id = s.id GROUP BY 1, 2, 3",
        )
        .await;
        close(&db, D).await;
        rebuild_by_author(&db).await;
        let q = query(&db).await;

        let doc = author(&q, wraps).await;
        assert!(doc.gift_wrap_key);
        let kinds = |doc: &AuthorDoc| -> Vec<(u16, u64, Option<Stored>)> {
            let kinds = doc.kinds.iter().flatten();
            kinds.map(|k| (k.kind, k.events, k.level)).collect()
        };
        assert_eq!(kinds(&doc), [(1059, 3, Some(Stored::Full))]);
        assert_eq!(doc.events.unwrap().total, 3);
        assert_eq!(doc.months.as_ref().unwrap()[0].events, 3);
        // no statistic holds its relays, which is not "found nowhere"
        assert_eq!(doc.found_on, None);
        assert_eq!(missing(&doc), [("found_on", MissingWord::NotMeasured)]);

        let doc = author(&q, A).await;
        assert!(!doc.gift_wrap_key);
        assert_eq!(
            kinds(&doc),
            [(10_002, 3, Some(Stored::Full)), (1, 1, Some(Stored::Full))]
        );
        let events = doc.events.unwrap();
        assert_eq!(
            (
                events.total,
                events.first_created_at,
                events.last_created_at
            ),
            (4, ago(200), ago(10))
        );
        let since: Vec<Option<u64>> = doc
            .relay_list
            .iter()
            .flatten()
            .map(|r| r.declared_since)
            .collect();
        assert_eq!(since, [Some(ago(10)), Some(ago(40))]);
        let first: Vec<(String, String)> = db
            .clickhouse()
            .query(
                "SELECT concat('wss://r', toString(relay), '.example'), toString(toDate(min(ins))) FROM sightings \
                 GROUP BY relay ORDER BY relay",
            )
            .fetch_all()
            .await
            .unwrap();
        let found = doc.found_on.iter().flatten();
        let found: Vec<(String, String)> = found
            .map(|f| (f.relay.clone(), f.first_insert_day.clone()))
            .collect();
        assert_eq!(found, first);

        let mut near = A;
        near[31] = 0;
        for key in [near, [0xee; 32]] {
            let e = q.author(&PubKey(key), ANSWER).await.unwrap_err();
            assert_eq!(e.problem().status, 404, "{e:?}");
        }
        bigbrotr_store::pg::rows::marked_day::mark(
            db.postgres(),
            Locator::ByAuthor,
            D.into(),
            std::time::SystemTime::now(),
        )
        .await
        .unwrap();
        let e = q.author(&PubKey([0xee; 32]), ANSWER).await.unwrap_err();
        assert!(matches!(e, ReadError::IndexIncomplete { .. }), "{e:?}");
        assert_eq!(author(&q, A).await.months, None);
    }

    // Property: the profile, the follows and the relay list are those of the newest version by the rule of the current
    // state, and each part that is `null` for a known cause has its word: a kind at `skip`, a version at `meta`, and an
    // author, or a list, that came after the last closed insert day. A count that does not fit the budget is refused as
    // a whole. Source of truth: the versions written here and docs/spec/api.md#res-author.
    #[tokio::test]
    async fn parts_and_their_words() {
        let db = database().await;
        relays(&db, [1]).await;
        let [p, q_] = ["11", "22"].map(|b| b.repeat(32));
        let me = hex::encode(A);
        // twice the same, not a key, the zero key, the author itself
        let follows = format!(
            "[['p', '{p}'], ['p', '{q_}', 'wss://r1.example'], ['p', '{p}'], ['p', 'x'], ['p'], \
              ['p', repeat('0', 64)], ['p', '{me}'], ['e', '{p}']]"
        );
        event(&db, 1, A, 0, ago(9), TAGS).await;
        event(&db, 2, A, 0, ago(8), TAGS).await;
        event(&db, 3, A, 3, ago(9), TAGS).await;
        event(&db, 4, A, 3, ago(8), &follows).await;
        event(
            &db,
            5,
            A,
            10_002,
            ago(8),
            "[['r', 'http://no.relay'], ['r']]",
        )
        .await;
        // a list at `meta`, a list that came after the last closed day, and an author who came after it
        let (b, c, d) = ([0xbb; 32], [0xcc; 32], [0xdd; 32]);
        for (n, kind) in [(0x21, 0), (0x22, 3), (0x23, 10_002)] {
            insert(&db, n, b, kind, ago(8), TAGS, "meta", D).await;
        }
        event(&db, 0x31, c, 1, ago(8), TAGS).await;
        insert(&db, 0x32, c, 10_002, ago(8), TAGS, "full", D + 1).await;
        insert(&db, 0x41, d, 1, ago(8), TAGS, "full", D + 1).await;
        rebuild_by_author(&db).await;

        // before the first closed day
        let q = query(&db).await;
        let doc = author(&q, A).await;
        assert_eq!(doc.complete_to, None);
        assert_eq!(
            (doc.events, doc.kinds.clone(), doc.found_on.clone()),
            (None, None, None)
        );
        let months = doc.months.iter().flatten();
        let months: Vec<(&str, u64)> = months.map(|m| (m.month.as_str(), m.events)).collect();
        assert_eq!(months, [("2026-11", 2), ("2026-12", 3)]);
        let not_measured = [
            "events",
            "kinds",
            "profile",
            "follows",
            "relay_list",
            "found_on",
        ]
        .map(|field| (field, MissingWord::NotMeasured));
        assert_eq!(missing(&doc), not_measured);

        close(&db, D).await;
        let doc = author(&q, A).await;
        let profile = doc.profile.as_ref().unwrap();
        assert_eq!(
            (
                profile.id.clone(),
                profile.versions.get(),
                profile.content.as_deref()
            ),
            ("02".repeat(32), 2, Some("x"))
        );
        assert_eq!(doc.follows, Some(2));
        // the list names no relay by the URL rules
        assert_eq!(doc.relay_list, Some(vec![]));
        assert_eq!(missing(&doc), []);

        let doc = author(&q, b).await;
        let profile = doc.profile.as_ref().unwrap();
        assert_eq!(
            (profile.content.as_deref(), profile.level),
            (None, Stored::Meta)
        );
        assert_eq!((doc.follows, doc.relay_list.clone()), (None, None));
        let at_meta = ["follows", "relay_list"].map(|field| (field, MissingWord::NotMeasured));
        assert_eq!(missing(&doc), at_meta);

        let doc = author(&q, c).await;
        assert_eq!((&doc.profile, doc.follows), (&None, None));
        assert_eq!(missing(&doc), [("relay_list", MissingWord::NotMeasured)]);
        let doc = author(&q, d).await;
        assert_eq!((doc.events, doc.found_on.clone()), (None, Some(vec![])));

        let skipped =
            KindPolicy::new(&[(Selector::Kind(Kind(3)), Level::Skip)], Level::Full).unwrap();
        let doc = author(&query_storing(&db, skipped).await, c).await;
        assert_eq!(
            missing(&doc),
            [
                ("follows", MissingWord::NotCollected),
                ("relay_list", MissingWord::NotMeasured)
            ]
        );

        let e = q.author(&PubKey(A), budget(1)).await.unwrap_err();
        assert_eq!(too_broad(&e).1, ["use SQL for scans"]);
    }

    /// `by_author` from the stored events, as maintain rebuilds it.
    async fn rebuild_by_author(db: &TempDb) {
        rebuild(db, &[Locator::ByAuthor]).await;
    }
}
