//! The document of one author (docs/spec/api.md#res-author): the outbox check, the relays where the events are, and the
//! parts that the statistics tables do not give yet.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

#[allow(dead_code)]
#[path = "../../store/tests/lookup/fixture.rs"]
mod fixture;

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    AuthorDoc, AuthorMarked, DeclaredRelay, DeletionRequest, DeletionRequests, DeletionTarget,
    Marker, MissingWord, OutboxReason, PresenceWord, RankState, RelaysBucket, RelaysPerEvent,
    Stored, UnknownReason,
};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{EventId, Kind, Level, PubKey, nip19};
use bigbrotr_query::{Budget, EventRelayFilter, Query, ReadError};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};
use bigbrotr_store::testkit::{self, TempDb};
use serde_json::json;

use common::whole::Whole as _;
use common::{
    ANSWER, Reads, anonymous, budget, database, done, maintain_says, query, query_storing,
    rebuild_day, rows, run, too_broad,
};
use fixture::{Rec, Ss, instant};

/// The insert day 2026-12-09, the last closed one.
const D: u16 = 20_796;
const DAY: u64 = 86_400;
const A: [u8; 32] = [0xaa; 32];
const TABLES: [&str; 8] = [
    "author_counts",
    "author_kind",
    "author_relay",
    "current",
    "deletion",
    "list_span",
    "relay_declared",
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

/// The registry `wss://r<id>.example` of these addresses, each on the host of its number.
async fn relays(db: &TempDb, ids: impl IntoIterator<Item = u32>) {
    let rows: Vec<String> = ids
        .into_iter()
        .map(|id| format!("({id}, 'wss://r{id}.example', 'clearnet', {id}, now64(3), 'seed')"))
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

/// The relay lists of `key`, whose events are there: one version for each of `versions`, `(created_at, id, the addresses
/// for writes)`, the newest one with the addresses `reads` too. It gives the events these tags, and writes what the job
/// makes of them.
async fn lists(db: &TempDb, key: [u8; 32], versions: &[(u64, u8, &[u32])], reads: &[u32]) {
    let key = hex::encode(key);
    let mut rows = Vec::new();
    for (i, (from, n, writes)) in versions.iter().enumerate() {
        let to = versions.get(i + 1).map_or(u64::MAX, |next| next.0);
        let reads = if to == u64::MAX { reads } else { &[] };
        let of = |ids: &[u32], marker: &'static str| -> Vec<_> {
            let url = |id| (format!("wss://r{id}.example"), marker);
            ids.iter().map(url).collect()
        };
        let itself = vec![(String::new(), "")];
        for (url, marker) in [of(writes, "write"), of(reads, "read"), itself].concat() {
            rows.push(format!(
                "(unhex('{key}'), '{url}', '{marker}', {from}, unhex(repeat('{n:02x}', 32)), {to}, 1)"
            ));
        }
        let tags = [of(writes, "write"), of(reads, "read")].concat();
        let tags = tags
            .iter()
            .map(|(url, marker)| format!("['r', '{url}', '{marker}']"));
        let tags = tags.collect::<Vec<_>>().join(", ");
        run(
            db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT kind, pubkey, created_at, id, sig, [{tags}], content, content_len, level, ins FROM events \
                 WHERE id = unhex(repeat('{n:02x}', 32)) LIMIT 1"
            ),
        )
        .await;
    }
    run(
        db,
        &format!("INSERT INTO write_relay_span (pubkey, url, marker, t_from, list, t_to, tags_known) VALUES {}", rows.join(", ")),
    )
    .await;
}

/// An `ok` session of collect on the address `relay`, which ended on the day `day`: it asked and covered `[from, to)`
/// for every kind but the ephemeral ones.
fn walk(id: u64, relay: u32, (from, to): (u64, u64), day: u16) -> Ss {
    let ended = i64::from(day) * 86_400_000 + 110_000;
    let mut s = Ss::ok(id, relay, "req", from, to, ended);
    s.started = ended - 10_000;
    s.skipped = vec![EPHEMERAL];
    s
}

/// `s` with this status, which covered nothing of what it asked.
fn failed(status: &'static str, s: Ss) -> Ss {
    Ss {
        t_to: s.t_from,
        status,
        ..s
    }
}

async fn sessions(db: &TempDb, sessions: Vec<Ss>) {
    let rec = Rec {
        sessions,
        ..Rec::default()
    };
    rec.write(db).await;
}

/// The rows of the steps `current`, `author_kind` and `deletion` of the day job, from the events of the days up to `day`,
/// and the checkpoint of every table that the document reads. An event arrived at noon of its insert day.
async fn close(db: &TempDb, day: u16) {
    for sql in [
        "TRUNCATE TABLE author_kind".to_owned(),
        format!(
            "INSERT INTO author_kind SELECT pubkey, kind, count(), min(created_at), max(created_at), min(ins) \
             FROM events FINAL WHERE ins <= {day} GROUP BY pubkey, kind"
        ),
        format!(
            "INSERT INTO current \
             SELECT kind, pubkey, if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '') AS dt, \
                    max((created_at, bitNot(id))), 1 \
             FROM events FINAL \
             WHERE ins <= {day} AND created_at <= toUInt64(ins) * 86400 + 43200 + 86400 \
               AND (kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999) \
             GROUP BY kind, pubkey, dt"
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) \
             SELECT if(t[1] = 'e', 'e', 'a') AS tk, if(t[1] = 'e', unhex(t[2]), t[2]) AS target, pubkey, '', \
                    max(created_at) \
             FROM events FINAL ARRAY JOIN tags AS t \
             WHERE kind = 5 AND ins <= {day} AND t[1] IN ('e', 'a') GROUP BY tk, target, pubkey"
        ),
        format!(
            "INSERT INTO deletion (tk, target, author, scope, del_ca) \
             SELECT 'v', substring(pubkey, 1, 32), pubkey, \
                    multiIf(empty(r), 'none', has(r, 'ALL_RELAYS'), '', arrayStringConcat(r, ' ')) AS scope, \
                    max(created_at) \
             FROM (SELECT pubkey, created_at, \
                          arraySort(arrayMap(t -> t[2], arrayFilter(t -> t[1] = 'relay', tags))) AS r \
                   FROM events FINAL WHERE kind = 62 AND ins <= {day}) GROUP BY pubkey, scope"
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

/// The word of an author with events, of which no sighting names a relay.
const NO_RELAY: (&str, MissingWord) = ("relays_per_event", MissingWord::NotRecorded);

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
                let (seen, expected) = (r.seen.unwrap(), r.expected.unwrap());
                let of = f64::from(u32::try_from(seen).unwrap())
                    / f64::from(u32::try_from(expected).unwrap());
                assert_eq!(share, of, "{relay}");
                format!("{relay} {seen}/{expected}")
            }
            (Some(reason), None) => format!("{relay} {reason:?}"),
            other => panic!("{relay}: {other:?}"),
        }
    };
    doc.relay_list.iter().flatten().map(line).collect()
}

const TAGS: &str = "[]";

/// The tags of an event that expires at `at`.
fn expires(at: impl std::fmt::Display) -> String {
    format!("[['expiration', '{at}']]")
}

/// The kinds that a session of history always skips.
const EPHEMERAL: (u16, u16) = (20_000, 29_999);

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
/// | 14, 15 | 0 | 25, 14 | the profile, and the version that replaced it |
/// | 16, 17 | 1, 5 | 13, 12 | a note, and the request to delete it |
/// | 18 | 1 | 11 | expired |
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
    for (n, kind, days, tags) in [
        (14, 0, 25, TAGS),
        (15, 0, 14, TAGS),
        (16, 1, 13, TAGS),
        (17, 5, 12, &format!("[['e', '{}']]", "10".repeat(32))),
        (18, 1, 11, &expires(ago(1))),
    ] {
        event(&db, n, A, kind, ago(days), tags).await;
    }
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
    let whole = |relay: u32| walk(relay.into(), relay, (0, end), D - 1);
    let mut read = vec![
        walk(1, 1, (start(100), start(6)), D - 1),
        Ss {
            skipped: vec![EPHEMERAL, (30_023, 30_023)],
            saturated: vec![ago(2)],
            ..walk(2, 1, (start(4), end), D - 1)
        },
        failed("refused_auth", whole(6)),
        // r5: collect stopped to read it before the window, and the census still checks it
        walk(5, 5, (0, start(96)), D - 95),
    ];
    read.extend([3, 4, 10].map(whole));
    sessions(&db, read).await;
    run(
        &db,
        &format!(
            "INSERT INTO checks (type, host, relay, at, method, status) VALUES ('open', 5, 5, {}, 1, 'ok')",
            ago(3)
        ),
    )
    .await;
    // Nor does the row of a month that a restore lost.
    run(
        &db,
        &format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             VALUES (50, 5, 'anon', 'req', '{{\"since\":0,\"lost\":true}}', 0, 0, {at}, {at}, 'ok')",
            at = ago(3)
        ),
    )
    .await;
    // the events up to 12 days ago are below the horizon of r4, all are below the one of r10, and below one of r4 whose
    // audit asked none of their kinds
    for (relay, t_min, skipped) in [
        (4, start(12), "[]"),
        (4, end, "[(0, 65535)]"),
        (10, end, "[]"),
    ] {
        run(
            &db,
            &format!(
                "INSERT INTO retention (relay, at, session, access, t_from, t_min, n, skipped) \
                 VALUES ({relay}, {}, {relay}, 'anon', 0, {t_min}, 1, {skipped})",
                ago(1)
            ),
        )
        .await;
    }
    // On r1, of 1, 2, 3, 5, 6, 7, 15 and 17: all but 3 and 17, one through its other address, one after the last closed
    // day. The events that it does not have to hold any more, 14, 16 and 18, are on r1 and r3.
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
        (15, 1, D),
        (14, 1, D),
        (16, 1, D),
        (18, 1, D),
        // On r3, of 5 to 10, 15 and 17: only 6. The event 1 is older than the list that names r3.
        (1, 3, D),
        (6, 3, D),
        (14, 3, D),
        (16, 3, D),
        (18, 3, D),
        // On r4, of 7 to 10 and 17: only 10.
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
            format!("INSERT INTO author_relay VALUES (unhex('{key}'), {relay}, {D}, 0, 1)"),
            format!(
                "INSERT INTO author_relay VALUES (unhex('{key}'), {relay}, {}, 0, {})",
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
// says why it expects none; a prune of the sightings of a month takes its events out of `expected`, from its first row
// on; each relay is in the one list, with the share of its events that come from authors who declare it.
// Source of truth: the counts by hand from the rows of `outbox_record`, by the six tests and the order of the reasons of
// docs/spec/api.md#res-author.
#[tokio::test]
async fn outbox_share_direct() {
    let db = outbox_record().await;
    close(&db, D).await;
    // `A` has 18 stored events, 17 of them up to the last closed day.
    found(&db, &[(1, 17, 90), (20, 16, 49), (21, 16, 50), (22, 15, 0)]).await;
    let q = query(&db).await;

    let doc = author(&q, A).await;
    let whole = [
        "r1 6/8",
        "r10 BelowRetention",
        "r3 1/8",
        "r4 1/5",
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

    // The events of the 90 days that are not restricted: 9 and 17 are on no relay, 1 on three, and 6, 14, 16 and 18 on
    // two. Each came under a list that names a relay which holds it, but for 9 and 17.
    let held = |relays, events| RelaysBucket {
        relays_min: relays,
        relays_max: relays,
        events,
    };
    assert_eq!(
        doc.relays_per_event,
        Some(RelaysPerEvent {
            events: 14,
            of_events: 14,
            not_recorded: 2,
            buckets: vec![held(1, 7), held(2, 4), held(3, 1)],
            on_one_relay: 7,
            declared: Some(12),
            on_no_declared: Some(0),
        })
    );

    assert_eq!(doc.events.unwrap().total, 17);
    let found = doc.found_on.iter().flatten();
    let found: Vec<_> = found
        .map(|f| (f.relay.as_str(), f.declared_share))
        .collect();
    let all = [(1, 0.9), (20, 0.49), (21, 0.5), (22, 0.0)];
    let all = all.map(|(id, share)| (format!("wss://r{id}.example"), Some(share)));
    assert_eq!(
        found,
        all.each_ref().map(|(url, share)| (url.as_str(), *share))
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
    assert_eq!(outbox(&author(&q, b).await), ["r1 0/1"]);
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
            "r1 4/6",
            "r10 BelowRetention",
            "r3 1/8",
            "r4 1/5",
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

    // The next day closes, with the event 12, which r1 gave.
    close(&db, D + 1).await;
    assert_eq!(outbox(&author(&q, b).await), ["r1 Removed"]);
    assert_eq!(outbox(&author(&q, A).await)[0], "r1 5/7");
}

// Property: the newest requests to delete each say of what they name which relays did not return it when asked after the
// request, which still gave it, which gave its id alone, and of which none is known: a transition before the request decides
// nothing, the last one after it does, and with none a sighting that began since does. A `back` of a walk gave the event,
// one of a set of ids announced it, and a horizon above the event is a removal. A coordinate names the newest version up
// to the request; an id that is not stored, one of another author and a request at `meta` name no event. Source of truth:
// docs/spec/api.md#res-author ("deletions") and the rows written here.
#[tokio::test]
async fn deletions_and_what_followed() {
    let db = database().await;
    relays(&db, 1..=8).await;
    let long = "[['d', 'draft:1']]";
    for (n, kind, days, tags) in [
        (1, 1, 30, TAGS),
        (2, 30_023, 30, long),
        (3, 30_023, 2, long),
    ] {
        event(&db, n, A, kind, ago(days), tags).await;
    }
    event(&db, 4, [0xbb; 32], 1, ago(30), TAGS).await;
    let audit = |id, relay, method| Ss {
        id,
        relay,
        method,
        ..walk(id, relay, (0, start(0)), D)
    };
    sessions(&db, vec![audit(1, 2, "req"), audit(2, 6, "neg")]).await;
    let id = |n: u8| hex::encode([n; 32]);
    let draft = format!("30023:{}:draft:1", hex::encode(A));
    let names = |ids: &[String]| {
        let ids = ids.iter().map(|id| format!("['e', '{id}']"));
        format!(
            "[{}, ['a', '{draft}'], ['k', '1']]",
            ids.collect::<Vec<_>>().join(", ")
        )
    };
    event(&db, 5, A, 5, ago(10), &names(&[id(1), id(4), id(9)])).await;
    insert(&db, 6, A, 5, ago(11), TAGS, "meta", D).await;
    run(
        &db,
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events",
    )
    .await;
    // The note is on six relays from the start, r8 gave it 8 days ago and r5 2 days ago; the draft is on r1.
    for (n, relay, ins) in [
        (1, 1, D - 30),
        (1, 2, D - 30),
        (1, 3, D - 30),
        (1, 4, D - 30),
        (1, 5, D - 2),
        (1, 6, D - 30),
        (1, 7, D - 30),
        (1, 8, D - 8),
        (2, 1, D - 30),
    ] {
        seen(&db, n, relay, ins).await;
    }
    // Each session ran for a minute, half of it before the time below and half after it.
    let began = 30_000;
    // r1 dropped it after the request, or while the audit that found it gone ran, r2 gave it again, r3 dropped it long
    // before, and r6 announced it again
    for (relay, days, state, session) in [
        (1, 10, "gone", 1),
        (2, 8, "gone", 1),
        (2, 4, "back", 1),
        (3, 20, "gone", 1),
        (6, 8, "gone", 2),
        (6, 4, "back", 2),
    ] {
        run(
            &db,
            &format!(
                "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) \
                 VALUES ({}, unhex('{}'), {relay}, fromUnixTimestamp64Milli({}), fromUnixTimestamp64Milli({}), '{state}', \
                         {session})",
                ago(30),
                id(1),
                ago(days) * 1_000 - began,
                ago(days) * 1_000 + began
            ),
        )
        .await;
    }
    // r7 and r8 hold nothing as old as the note since, r7 by an audit that ran when the request came; so did r4, before it
    for (relay, days) in [(4, 12), (7, 10), (8, 3)] {
        run(
            &db,
            &format!(
                "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n, skipped) \
                 VALUES ({relay}, fromUnixTimestamp64Milli({}), fromUnixTimestamp64Milli({}), 3, 'anon', 0, {}, 1, [])",
                ago(days) * 1_000 - began,
                ago(days) * 1_000 + began,
                ago(29)
            ),
        )
        .await;
    }
    close(&db, D).await;
    let doc = author(&query(&db).await, A).await;
    let of = |target: &str, found: Option<(u8, u16)>, relays: Option<[u64; 4]>| DeletionTarget {
        target: target.to_owned(),
        event: found.map(|(n, _)| id(n)),
        kind: found.map(|(_, kind)| kind),
        not_returned: relays.map(|[gone, ..]| gone),
        still_served: relays.map(|[_, served, ..]| served),
        still_announced: relays.map(|[.., named, _]| named),
        not_known: relays.map(|[.., unknown]| unknown),
    };
    let targets = vec![
        of(&id(1), Some((1, 1)), Some([3, 2, 1, 2])),
        of(&id(4), None, None),
        of(&id(9), None, None),
        of(&draft, Some((2, 30_023)), Some([0, 0, 0, 1])),
    ];
    let request = |n, days, named, targets| DeletionRequest {
        id: id(n),
        created_at: ago(days),
        named,
        targets,
    };
    let items = vec![
        request(5, 10, Some(4), targets),
        request(6, 11, None, Vec::new()),
    ];
    assert_eq!(doc.deletions, Some(DeletionRequests { requests: 2, items }));
    assert_eq!(missing(&doc), []);
}

// Property: a tag of a request that is longer than a statement may be takes nothing from the document, nor from the other
// targets of the request; and with kind 5 at `skip` and none stored, the requests are not known, never 0. Source of truth:
// docs/spec/api.md#res-author ("deletions"), and the 262,144 bytes that the engine takes as the text of a statement.
#[tokio::test]
async fn a_long_tag_of_a_request_and_none_collected() {
    let db = database().await;
    relays(&db, [1]).await;
    event(&db, 1, A, 1, ago(30), TAGS).await;
    let id = "01".repeat(32);
    let tags = format!("[['a', repeat('x', 200000)], ['e', '{id}']]");
    event(&db, 2, A, 5, ago(10), &tags).await;
    let b = [0xbb; 32];
    event(&db, 3, b, 1, ago(30), TAGS).await;
    run(
        &db,
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events",
    )
    .await;
    seen(&db, 1, 1, D - 30).await;
    seen(&db, 3, 1, D - 30).await;
    close(&db, D).await;
    let doc = author(&query(&db).await, A).await;
    let request = &doc.deletions.as_ref().unwrap().items[0];
    let found: Vec<_> = request
        .targets
        .iter()
        .map(|t| (t.target.len(), t.event.clone(), t.not_known))
        .collect();
    assert_eq!(found, [(200_000, None, None), (64, Some(id), Some(1))]);

    let skipped = KindPolicy::new(&[(Selector::Kind(Kind(5)), Level::Skip)], Level::Full).unwrap();
    let q = query_storing(&db, skipped).await;
    let doc = author(&q, b).await;
    assert_eq!(doc.deletions, None);
    let word = ("deletions", MissingWord::NotCollected);
    assert!(missing(&doc).contains(&word), "{:?}", doc.missing);
    // what is stored stands
    assert_eq!(author(&q, A).await.deletions.unwrap().requests, 1);
}

// Property: the relays of the events and the requests to delete are each `null` alone, with `over_budget`, when they do
// not fit, and every other part stands. Source of truth: docs/spec/api.md#res-author and the number of rows written here.
#[tokio::test]
async fn holders_over_the_budget() {
    let db = database().await;
    let (notes, requests) = ([0xbb; 32], [0xcc; 32]);
    for (key, kind, from) in [(notes, 1, ago(60)), (requests, 5, 1_700_000_000)] {
        run(
            &db,
            &format!(
                "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
                 SELECT {kind}, unhex('{}'), {from} + number, SHA256(concat('{kind}', toString(number))), 'full', {D} \
                 FROM numbers(50000)",
                hex::encode(key)
            ),
        )
        .await;
    }
    close(&db, D).await;
    located(&db).await;
    let q = query(&db).await;
    for (key, field) in [(notes, "relays_per_event"), (requests, "deletions")] {
        let doc = q.author(&PubKey(key), budget(30_000)).await.unwrap();
        let of_both = missing(&doc);
        let of_both: Vec<_> = of_both
            .iter()
            .filter(|(field, _)| ["relays_per_event", "deletions"].contains(field))
            .collect();
        assert_eq!(of_both, [&(field, MissingWord::OverBudget)]);
        assert_eq!(doc.events.unwrap().total, 50_000);
    }
}

/// A key that ends in a zero byte, as an id of zero bytes does: a cast of a fixed string to a text loses them.
const Z: [u8; 32] = {
    let mut key = A;
    key[31] = 0;
    key
};

/// A record in which collect read r1, r2 and r3 over the 90 days; r8 is another address of r1.
async fn read_whole() -> TempDb {
    let db = database().await;
    relays(&db, [1, 2, 3, 8]).await;
    for sql in [
        "INSERT INTO relay_canon VALUES (8, 1, 1, now64(3), 'alias-test')".to_owned(),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    ] {
        run(&db, &sql).await;
    }
    let end = start(0) + DAY;
    let all = [1, 2, 3].map(|r| walk(r.into(), r, (0, end), D));
    sessions(&db, all.into()).await;
    db
}

/// The events `(n, kind, created_at, tags)` of `key`, each seen on r1, under the list `list` from before the window,
/// which names `writes`.
async fn on_r1(
    db: &TempDb,
    key: [u8; 32],
    list: u8,
    writes: &[u32],
    events: &[(u8, u16, u64, impl AsRef<str>)],
) {
    event(db, list, key, 10_002, ago(100), TAGS).await;
    lists(db, key, &[(ago(100), list, writes)], &[]).await;
    for (n, kind, at, tags) in events {
        event(db, *n, key, *kind, *at, tags.as_ref()).await;
        seen(db, *n, 1, D).await;
    }
}

// Property: of the versions of a coordinate, the check counts the current one alone, also when the relay holds an older
// one: the author and the relay did nothing wrong. A version from the future never is the current one, and a list says
// where the events of its time belong also when a list of the same day replaced it. Source of truth: the cases of
// docs/spec/api.md#outbox-counted, counted by hand.
#[tokio::test]
async fn expected_is_the_current_version() {
    let db = &read_whole().await;
    // five profiles, the newest with an id of zero bytes, and a note; r2 holds the note and an older profile
    on_r1(
        db,
        Z,
        0xf0,
        &[1, 2],
        &[
            (1, 0, ago(60), TAGS),
            (2, 0, ago(50), TAGS),
            (3, 0, ago(40), TAGS),
            (4, 0, ago(30), TAGS),
            (0, 0, ago(20), TAGS),
            (5, 1, ago(10), TAGS),
        ],
    )
    .await;
    for n in [4, 5] {
        seen(db, n, 2, D).await;
    }
    // two versions of the article `a` and one of `b`; r2 holds the current ones of both
    let b = [0xbb; 32];
    let [first, second] = ["a", "b"].map(|d| format!("[['d', '{d}'], ['d', 'c']]"));
    on_r1(
        db,
        b,
        0xf1,
        &[1, 2, 3],
        &[
            (0x10, 30_023, ago(30), &first),
            (0x11, 30_023, ago(20), &first),
            (0x12, 30_023, ago(40), &second),
        ],
    )
    .await;
    for n in [0x11, 0x12] {
        seen(db, n, 2, D).await;
    }
    // at one second the lowest id is the current version
    let c = [0xcc; 32];
    on_r1(
        db,
        c,
        0xf2,
        &[1, 2],
        &[(0x21, 3, ago(9), TAGS), (0x20, 3, ago(9), TAGS)],
    )
    .await;
    seen(db, 0x21, 2, D).await;
    // a profile dated two days after its arrival, and one within a day of it
    let d = [0xdd; 32];
    on_r1(db, d, 0xf3, &[1, 2], &[(0x30, 0, ago(9), TAGS)]).await;
    insert(db, 0x31, d, 0, ago(1), TAGS, "full", D - 3).await;
    seen(db, 0x31, 1, D - 3).await;
    insert(db, 0x32, d, 3, ago(2), TAGS, "full", D - 3).await;
    seen(db, 0x32, 1, D - 3).await;
    // in the morning a list names r1, at noon a profile, in the evening a list names r1 and r2
    let e = [0xee; 32];
    let day = start(20);
    for (n, kind, hour) in [(0x40, 10_002, 8), (0x41, 0, 12), (0x42, 10_002, 20)] {
        event(db, n, e, kind, day + hour * 3_600, TAGS).await;
        seen(db, n, 1, D).await;
    }
    seen(db, 0x42, 2, D).await;
    let versions: &[(u64, u8, &[u32])] = &[
        (day + 8 * 3_600, 0x40, &[1]),
        (day + 20 * 3_600, 0x42, &[1, 2]),
    ];
    lists(db, e, versions, &[]).await;
    close(db, D).await;
    let q = query(db).await;

    assert_eq!(outbox(&author(&q, Z).await), ["r1 2/2", "r2 1/2"]);
    assert_eq!(outbox(&author(&q, b).await), ["r1 2/2", "r2 2/2", "r3 0/2"]);
    assert_eq!(outbox(&author(&q, c).await), ["r1 1/1", "r2 0/1"]);
    assert_eq!(outbox(&author(&q, d).await), ["r1 2/2", "r2 0/2"]);
    assert_eq!(outbox(&author(&q, e).await), ["r1 2/2", "r2 1/1"]);
}

// Property: an event that its author asked to delete, or that expired, is in neither number, also when the relay holds
// it, and brings no older version back; the request to delete counts as any other event. A request takes out only what
// NIP-09 lets it: the events of its own author, no other request, and of a coordinate the versions up to its time. Source
// of truth: docs/spec/api.md#outbox-counted, counted by hand; r1 holds every event and r2 none, so the two numbers of
// each case are read apart.
#[tokio::test]
async fn deleted_and_expired_leave_both_numbers() {
    let db = &read_whole().await;
    let hex = |n: u8| hex::encode([n; 32]);
    let e = |n: u8| format!("[['e', '{}']]", hex(n));
    let a =
        |kind: u16, key: [u8; 32], d: &str| format!("[['a', '{kind}:{}:{d}']]", hex::encode(key));
    let key = |n: u8| [n; 32];
    let article = "[['d', 'x:y']]".to_owned();
    type Event = (u8, u16, u64, String);
    let none = || TAGS.to_owned();
    let cases: Vec<(&str, [u8; 32], Vec<Event>, u8)> = vec![
        (
            "a note named by its id",
            Z,
            vec![(0, 1, ago(20), none()), (1, 5, ago(10), e(0))],
            1,
        ),
        (
            "an id in a request that is older than the event",
            key(0xa1),
            vec![(2, 1, ago(10), none()), (3, 5, ago(20), e(2))],
            1,
        ),
        (
            "a coordinate, at the second of the request",
            key(0xa2),
            vec![
                (4, 30_023, ago(10), article.clone()),
                (5, 5, ago(10), a(30_023, key(0xa2), "x:y")),
            ],
            1,
        ),
        (
            "a coordinate of a replaceable kind",
            key(0xa3),
            vec![
                (6, 0, ago(20), none()),
                (7, 5, ago(10), a(0, key(0xa3), "")),
            ],
            1,
        ),
        (
            "a version newer than the request for its coordinate",
            key(0xa4),
            vec![
                (8, 30_023, ago(9), article.clone()),
                (9, 5, ago(10), a(30_023, key(0xa4), "x:y")),
            ],
            2,
        ),
        (
            "another `d` of the kind",
            key(0xa5),
            vec![
                (10, 30_023, ago(20), article.clone()),
                (11, 5, ago(10), a(30_023, key(0xa5), "x")),
            ],
            2,
        ),
        (
            "a note, whose kind has no coordinate",
            key(0xa6),
            vec![
                (12, 1, ago(20), none()),
                (13, 5, ago(10), a(1, key(0xa6), "")),
            ],
            2,
        ),
        (
            "a note and a profile, for the next author to name",
            key(0xa7),
            vec![(14, 1, ago(20), none()), (15, 0, ago(20), none())],
            2,
        ),
        (
            "requests for the events of another author",
            key(0xa8),
            vec![
                (16, 5, ago(10), e(14)),
                (17, 5, ago(10), a(0, key(0xa7), "")),
            ],
            2,
        ),
        (
            "a request that names a request",
            key(0xa9),
            vec![(18, 5, ago(20), none()), (19, 5, ago(10), e(18))],
            2,
        ),
        (
            "the current version: the older one does not come back",
            key(0xaa),
            vec![
                (20, 0, ago(30), none()),
                (21, 0, ago(20), none()),
                (22, 5, ago(10), e(21)),
            ],
            1,
        ),
        (
            "an expired current version",
            key(0xab),
            vec![
                (23, 0, ago(30), none()),
                (24, 0, ago(20), expires(ago(10))),
                (25, 1, ago(5), none()),
            ],
            1,
        ),
        (
            "an expired request",
            key(0xac),
            vec![(26, 5, ago(20), expires(ago(10))), (27, 1, ago(5), none())],
            1,
        ),
        (
            "no expiration, and one that is not over",
            key(0xad),
            vec![
                (28, 1, ago(20), expires(0)),
                (29, 1, ago(20), expires(-1)),
                (30, 1, ago(20), expires("soon")),
                (31, 1, ago(20), expires(u64::MAX)),
                (32, 1, ago(20), expires("99999999999999999999")),
                (33, 1, ago(20), "[['expiration']]".to_owned()),
            ],
            6,
        ),
        (
            "only expired events",
            key(0xae),
            vec![
                (34, 1, ago(20), expires(ago(10))),
                (35, 1, ago(9), expires(1)),
            ],
            0,
        ),
    ];
    for (i, (_, key, events, _)) in cases.iter().enumerate() {
        let list = 0xe0 + u8::try_from(i).unwrap();
        on_r1(db, *key, list, &[1, 2], events).await;
    }
    close(db, D).await;
    let q = query(db).await;
    for (case, key, _, n) in cases {
        let doc = author(&q, key).await;
        let want = if n == 0 {
            ["r1 NoEvents".to_owned(), "r2 NoEvents".to_owned()]
        } else {
            [format!("r1 {n}/{n}"), format!("r2 0/{n}")]
        };
        assert_eq!(outbox(&doc), want, "{case}");
        if n == 0 {
            for r in doc.relay_list.iter().flatten() {
                assert_eq!((r.seen, r.expected, r.share), (Some(0), Some(0), None));
            }
        }
    }
}

// Property: a request to vanish takes out the events of its author up to its time, its requests to delete too, on the
// relays that it names by any of their addresses: every relay with `ALL_RELAYS`, none without a `relay` tag. The request
// counts on no relay, and an event after it does. Source of truth: docs/spec/api.md#outbox-counted, counted by hand; r1
// holds every event and r2 none.
#[tokio::test]
async fn vanish_counts_by_its_relays() {
    let db = &read_whole().await;
    let relay = |urls: &[&str]| {
        let tags: Vec<String> = urls.iter().map(|u| format!("['relay', '{u}']")).collect();
        format!("[{}]", tags.join(", "))
    };
    let (r1, r2, r8) = ("wss://r1.example", "wss://r2.example", "wss://r8.example");
    // Before the request: a note, a deletion request, and a note of the same second; after it a note.
    let cases = [
        ("every relay", Z, relay(&["ALL_RELAYS"]), [1, 1, 1]),
        (
            "every relay and one",
            [0xb1; 32],
            relay(&[r2, "ALL_RELAYS"]),
            [1, 1, 1],
        ),
        ("one relay", [0xb2; 32], relay(&[r2]), [4, 1, 4]),
        ("another address", [0xb3; 32], relay(&[r8]), [1, 4, 4]),
        ("two relays", [0xb4; 32], relay(&[r2, r1]), [1, 1, 4]),
        (
            "a relay that no list names",
            [0xb5; 32],
            relay(&["wss://x.example"]),
            [4, 4, 4],
        ),
        ("no relay", [0xb6; 32], TAGS.to_owned(), [4, 4, 4]),
    ];
    for (i, (_, key, tags, _)) in cases.iter().enumerate() {
        let first = u8::try_from(i * 5).unwrap();
        let events: &[(u8, u16, u64, &str)] = &[
            (first, 1, ago(30), TAGS),
            (first + 1, 5, ago(20), TAGS),
            (first + 2, 1, ago(10), TAGS),
            (first + 3, 62, ago(10), tags),
            (first + 4, 1, ago(5), TAGS),
        ];
        // the list names r1 by its two addresses in turn
        let r1 = if i % 2 == 0 { 1 } else { 8 };
        on_r1(db, *key, 0xe0 + first / 5, &[r1, 2, 3], events).await;
    }
    // two requests of one author: the later one is for r2 alone; and one with nothing after it
    let (two, last) = ([0xb7; 32], [0xb8; 32]);
    let (all, one) = (relay(&["ALL_RELAYS"]), relay(&[r2]));
    on_r1(
        db,
        two,
        0xf0,
        &[1, 2],
        &[
            (0x40, 1, ago(30), TAGS),
            (0x41, 62, ago(20), &all),
            (0x42, 1, ago(15), TAGS),
            (0x43, 62, ago(10), &one),
            (0x44, 1, ago(5), TAGS),
        ],
    )
    .await;
    on_r1(
        db,
        last,
        0xf1,
        &[1, 2],
        &[(0x45, 1, ago(30), TAGS), (0x46, 62, ago(20), &one)],
    )
    .await;
    close(db, D).await;
    let q = query(db).await;
    for (i, (case, key, _, [on_1, on_2, on_3])) in cases.into_iter().enumerate() {
        let want = [
            format!("r2 0/{on_2}"),
            format!("r3 0/{on_3}"),
            format!("r{} {on_1}/{on_1}", if i % 2 == 0 { 1 } else { 8 }),
        ];
        let mut got = outbox(&author(&q, key).await);
        got.sort_by_key(|line| !line.contains(" 0/"));
        assert_eq!(got, want, "{case}");
    }
    assert_eq!(outbox(&author(&q, two).await), ["r1 2/2", "r2 0/1"]);
    assert_eq!(outbox(&author(&q, last).await), ["r1 1/1", "r2 NoEvents"]);
}

// Property (the race: a day closes table by table): the document is of the last day that `current` and `deletion` have
// too, so an event that a request or a version of the next day takes out is no miss of a day that knows of neither.
// Source of truth: the checkpoints written here.
#[tokio::test]
async fn cut_waits_for_current_and_deletion() {
    let db = &read_whole().await;
    on_r1(db, A, 0xf0, &[1], &[(1, 0, ago(9), TAGS)]).await;
    close(db, D).await;
    let q = query(db).await;
    // a profile of the next day, which `author_kind` counts and `current` does not know yet
    insert(db, 2, A, 0, ago(0) + DAY, TAGS, "full", D + 1).await;
    for behind in ["current", "deletion"] {
        for table in TABLES {
            let day = if table == behind { D } else { D + 1 };
            done(db, table, day, "ok").await;
        }
        let doc = author(&q, A).await;
        assert_eq!(doc.complete_to.as_deref(), Some("2026-12-09"), "{behind}");
        assert_eq!(outbox(&doc), ["r1 1/1"], "{behind}");
    }
    close(db, D + 1).await;
    let doc = author(&q, A).await;
    assert_eq!(doc.complete_to.as_deref(), Some("2026-12-10"));
    // no session has covered the new version yet, and the old one is not the current one any more
    assert_eq!(outbox(&doc), ["r1 NotCovered"]);
}

/// What the outbox check says of the one event of an author on each relay: `seen`, `missed`, or the reason.
fn verdicts(doc: &AuthorDoc) -> BTreeMap<String, String> {
    let list = doc.relay_list.iter().flatten();
    list.map(|r| {
        let word = match (r.reason, r.seen) {
            (Some(reason), _) => format!("{reason:?}"),
            (None, Some(1)) => "seen".to_owned(),
            (None, _) => "missed".to_owned(),
        };
        (r.relay.clone(), word)
    })
    .collect()
}

/// The presence of the event `n` on each relay that collect read, as the outbox check has to say it.
async fn presences(q: &Query, n: u8) -> BTreeMap<String, String> {
    let (id, at) = (EventId([n; 32]), i64::from(D + 1) * 86_400_000);
    let mut out = BTreeMap::new();
    let all = EventRelayFilter::Words(vec![
        PresenceWord::Served,
        PresenceWord::Announced,
        PresenceWord::Absent,
        PresenceWord::Unknown,
    ]);
    let page = q.relays_of(&id, instant(at), &all, 100, None, ANSWER);
    for item in page.await.unwrap().items {
        let word = match (item.presence, item.reason) {
            (PresenceWord::Served | PresenceWord::Announced, _) => "seen",
            (PresenceWord::Absent, _) => "missed",
            (PresenceWord::Unknown, Some(UnknownReason::Removed)) => "Removed",
            // it is no event of the check
            (PresenceWord::Unknown, Some(UnknownReason::RestrictedKind)) => "NoEvents",
            (PresenceWord::Unknown, _) => "NotCovered",
        };
        out.insert(item.relay, word.to_owned());
    }
    out
}

// Property: the outbox check misses an event exactly where the presence of that event on that relay is `absent`, and
// expects none of it where the presence is `unknown`, for every reason of it, and also when the event came again after
// a prune took it. Two differences are meant: an event of a restricted kind, or that a prune removed, is not expected on
// a relay that holds it either (`NOT_EXPECTED`), and an event that no relay has to hold any more is in neither number,
// whether it is seen or absent (`NOT_HELD`). A replaced version of a removed month is removed. Source of truth: the
// answers of the event `1` by hand, and for each pair of an event and a relay the answer of `Query::event_relays`,
// which `every_reason_of_the_rule` holds against the rule of docs/spec/data.md#presence.
#[tokio::test]
async fn a_miss_is_an_absence() {
    const ALL: [u32; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 16, 18];
    /// The event of a restricted kind, and those that a prune removed, each stored again since.
    const NOT_EXPECTED: [(u8, &str); 7] = [
        (2, "NoEvents"),
        (3, "Removed"),
        (4, "Removed"),
        (5, "Removed"),
        (7, "Removed"),
        (9, "Removed"),
        (14, "Removed"),
    ];
    /// A replaced version, a deleted event and an expired one.
    const NOT_HELD: [u8; 3] = [11, 12, 13];
    let db = database().await;
    relays(&db, 1..=18).await;
    // 14 is another address of 15; a table of an older relay map says that 16 covered all
    for sql in [
        "INSERT INTO relay_canon VALUES (14, 15, 2, now64(3), 'alias-test')".to_owned(),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
        format!(
            "INSERT INTO coverage_span VALUES (16, 'anon', 'req', [(0, {}, [])], [], [], {D})",
            start(0)
        ),
    ] {
        run(&db, &sql).await;
    }

    // One event for each author; 2 is of a restricted kind.
    let key = |n: u8| [0x80 + n; 32];
    let events = [
        (1, 1, 20),
        (2, 4, 20),
        // by its author, its id, its kind; by the kind, and newer than the prune
        (3, 1, 20),
        (4, 1, 20),
        (5, 9, 20),
        (6, 9, 3),
        // by a kind before 2026-11, and in 2026-11; by its month; by the author, and newer than the prune
        (7, 11, 50),
        (8, 11, 20),
        (9, 1, 80),
        (10, 1, 3),
        // replaced, deleted, expired; replaced, and of a month that is removed
        (11, 0, 20),
        (12, 1, 20),
        (13, 1, 20),
        (14, 0, 80),
    ];
    // What replaced or deleted them is dated after the cut, so the event is the one of its author in the window.
    let after = start(0) + DAY + 3_600;
    let named = format!("[['e', '{}']]", hex::encode([12; 32]));
    for (n, kind, tags) in [(11, 0, TAGS), (12, 5, &named), (14, 0, TAGS)] {
        event(&db, 0x60 + n, key(n), kind, after, tags).await;
    }
    let expired = expires(ago(1));
    for (n, kind, days) in events {
        let tags = if n == 13 { &expired } else { TAGS };
        event(&db, n, key(n), kind, ago(days), tags).await;
        event(
            &db,
            0x40 + n,
            key(n),
            10_002,
            ago(100),
            "[['r', 'wss://r1.example']]",
        )
        .await;
        lists(&db, key(n), &[(ago(100), 0x40 + n, &ALL)], &[]).await;
        seen(&db, n, 1, D).await;
    }
    run(
        &db,
        "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events",
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, 2, 'neg', 0, fromUnixTimestamp64Milli({}), {D}, kind FROM events \
             WHERE id = unhex(repeat('01', 32))",
            ago(0) * 1_000
        ),
    )
    .await;

    let end = start(0) + DAY;
    let whole = |relay: u32| walk(relay.into(), relay, (0, end), D);
    // ids that the relay announced and did not serve: those listed, and how many in all
    let unserved = |ids: &[u8], missing: u64, s: Ss| Ss {
        method: "neg",
        unserved: ids.iter().map(|n| hex::encode([*n; 32])).collect(),
        missing,
        ..s
    };
    let skipping = |kind: u16, s: Ss| Ss {
        skipped: vec![(kind, kind), EPHEMERAL],
        ..s
    };
    let keeping = |kind: u16, s: Ss| Ss {
        kept: Some(vec![(kind, kind)]),
        ..s
    };
    sessions(
        &db,
        vec![
            whole(1),
            whole(2),
            whole(3),
            unserved(&[1], 1, whole(4)),
            unserved(&[0x77], 2, whole(5)),
            unserved(&[1], 1, whole(6)),
            walk(106, 6, (start(30), start(10)), D),
            skipping(1, whole(7)),
            keeping(7, whole(8)),
            keeping(1, whole(9)),
            Ss {
                saturated: vec![ago(20)],
                ..whole(10)
            },
            failed("inconsistent", whole(11)),
            failed("refused_age", whole(12)),
            walk(13, 13, (start(95), start(94)), D),
            whole(14),
            walk(16, 16, (start(95), start(94)), D),
        ],
    )
    .await;
    run(
        &db,
        &format!(
            "INSERT INTO checks (type, host, relay, at, method, status) VALUES ('open', 18, 18, {}, 1, 'ok')",
            ago(3)
        ),
    )
    .await;
    close(&db, D).await;
    let q = query(&db).await;

    for state in ["running", "done"] {
        let hex = |n: u8| hex::encode([n; 32]);
        for (id, what, arg) in [
            (1, "author", format!("\"{}\"", hex(0x83))),
            (2, "id", format!("[\"{}\"]", hex(4))),
            (3, "kind", "{\"kinds\":[9]}".to_owned()),
            (4, "kind", "{\"kinds\":[11],\"before\":202611}".to_owned()),
            (5, "provenance", "[202609]".to_owned()),
            (6, "author", format!("\"{}\"", hex(0x8a))),
        ] {
            run(
                &db,
                &format!(
                    "INSERT INTO prune_log VALUES ({id}, {}, '{what}', '{arg}', ['sightings', 'events'], '{state}', 0, \
                     0, now64(3))",
                    ago(5)
                ),
            )
            .await;
        }
        for (n, ..) in events {
            let checked = verdicts(&author(&q, key(n)).await);
            let mut want = presences(&q, n).await;
            // the document names a relay by the address of the list, the presence by the canonical one
            let canonical = want.remove("wss://r15.example").unwrap();
            want.insert("wss://r14.example".to_owned(), canonical);
            want.insert("wss://r18.example".to_owned(), "NotCollected".to_owned());
            if let Some((_, word)) = NOT_EXPECTED.iter().find(|(of, _)| *of == n) {
                let given = want.insert("wss://r1.example".to_owned(), (*word).to_owned());
                assert_eq!(given.as_deref(), Some("seen"), "the event {n}, {state}");
                let all = want.values().filter(|w| *w != "NotCollected");
                assert!(
                    all.clone().all(|w| w == word),
                    "the event {n}, {state}: {want:?}"
                );
            }
            if NOT_HELD.contains(&n) {
                let on = |id: u8| want[&format!("wss://r{id}.example")].as_str();
                // the silence of a relay says nothing of a replaced version
                let lacks = if n == 11 { "NotCovered" } else { "missed" };
                assert_eq!((on(1), on(3)), ("seen", lacks), "the event {n}");
                for word in want.values_mut().filter(|w| *w != "NotCollected") {
                    "NoEvents".clone_into(word);
                }
            }
            assert_eq!(checked, want, "the event {n}, {state}");
            if n == 1 {
                let by_hand: Vec<&str> = ALL
                    .iter()
                    .map(|id| checked[&format!("wss://r{id}.example")].as_str())
                    .collect();
                assert_eq!(
                    by_hand,
                    [
                        "seen",
                        "seen",
                        "missed",
                        "NotCovered",
                        "NotCovered",
                        "missed",
                        "NotCovered",
                        "NotCovered",
                        "missed",
                        "NotCovered",
                        "NotCovered",
                        "NotCovered",
                        "NotCovered",
                        "missed",
                        "NotCovered",
                        "NotCollected",
                    ]
                );
            }
        }
    }
}

// Property: the rows that the check reads do not grow with the checks of other relays. Source of truth: the rows read
// in the log of the engine, against the rows of `checks` written here.
#[tokio::test]
async fn checks_by_their_key() {
    let db = database().await;
    relays(&db, 1..=100).await;
    event(&db, 1, A, 10_002, ago(8), "[['r', 'wss://r1.example']]").await;
    lists(&db, A, &[(ago(8), 1, &[1])], &[]).await;
    run(
        &db,
        &format!(
            "INSERT INTO checks (type, host, relay, at, method, status) \
             SELECT 'live', 1 + number % 100, 1 + number % 100, \
                    fromUnixTimestamp64Milli(toInt64({} + intDiv(number, 100) * 60) * 1000), 128, 'ok' \
             FROM numbers(1000000)",
            start(9)
        ),
    )
    .await;
    close(&db, D).await;
    let q = query(&db).await;
    // read by the checks alone: collected, and no session covered the event
    assert_eq!(outbox(&author(&q, A).await), ["r1 NotCovered"]);
    let read: Vec<u64> = db
        .query_log(
            "SELECT read_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND log_comment = 'query outbox check of the author'",
            1,
        )
        .await;
    // the 10,000 rows of the relay, by granules of 8,192
    assert!((10_000..50_000).contains(&read[0]), "{read:?} rows");
}

// Property (the race: the day closes between two reads): while the job writes the tables of the next day, that day is
// in the record beside the checkpoint of the day before. Its sessions make no miss of an event that no session of the
// closed days covered, and its sightings take a miss away. Source of truth: the relay served every event of the author
// in the end, by the rows written here.
#[tokio::test]
async fn day_closes_beside_the_check() {
    let db = database().await;
    relays(&db, [1]).await;
    event(&db, 1, A, 10_002, ago(4), "[['r', 'wss://r1.example']]").await;
    event(&db, 2, A, 1, ago(3), TAGS).await;
    event(&db, 3, A, 1, ago(2), TAGS).await;
    lists(&db, A, &[(ago(4), 1, &[1])], &[]).await;
    sessions(&db, vec![walk(1, 1, (0, start(2)), D)]).await;
    seen(&db, 1, 1, D).await;
    close(&db, D).await;
    let q = query(&db).await;
    assert_eq!(outbox(&author(&q, A).await), ["r1 1/2"]);

    // a session of the next day covers all, and has given the event 2 only so far
    sessions(&db, vec![walk(2, 1, (0, start(0)), D + 1)]).await;
    seen(&db, 2, 1, D + 1).await;
    let doc = author(&q, A).await;
    assert_eq!(outbox(&doc), ["r1 2/2"]);
    assert_eq!(doc.complete_to.as_deref(), Some("2026-12-09"));
}

// Property (the restricted cases): an event whose copies were not written, because provenance was off on or after its
// insert day, is never a miss: the reason says "not recorded", and the events that came after that day count. `found_on`
// is `null` with the same word for the author of an event that was first written on such a day, also when provenance is on
// again, and for no other author. Source of truth: the periods of `config_log` written here, and
// docs/spec/config.md#provenance ("not recorded", never "zero relays").
#[tokio::test]
async fn provenance_off_is_no_miss() {
    let db = database().await;
    relays(&db, [1]).await;
    event(&db, 1, A, 10_002, ago(80), "[['r', 'wss://r1.example']]").await;
    lists(&db, A, &[(ago(80), 1, &[1])], &[]).await;
    sessions(&db, vec![walk(1, 1, (0, start(0) + DAY), D)]).await;
    close(&db, D).await;
    let config = async |at: u64, provenance: &str| {
        run(
            &db,
            &format!(
                "INSERT INTO config_log (at, provenance, levels, since) VALUES \
                 ({at}, '{provenance}', '{{\"default\":\"full\"}}', 0)"
            ),
        )
        .await;
    };
    let q = query(&db).await;
    config(ago(90), "all").await;
    let doc = author(&q, A).await;
    assert_eq!(
        (outbox(&doc), missing(&doc)),
        (vec!["r1 0/1".to_owned()], vec![NO_RELAY])
    );
    assert_eq!(doc.found_on, Some(vec![]));

    // off since the insert day of the event
    let not_recorded = [("found_on", MissingWord::NotRecorded), NO_RELAY];
    config(ago(0), "off").await;
    let doc = author(&q, A).await;
    assert_eq!(outbox(&doc), ["r1 NotRecorded"]);
    assert_eq!(doc.found_on, None);
    assert_eq!(missing(&doc), not_recorded);

    // on again from the next day: an event of that day may miss sightings, one of the day after does not
    config(ago(0) + DAY, "all").await;
    insert(&db, 2, A, 1, ago(5), TAGS, "full", D + 1).await;
    insert(&db, 3, A, 1, ago(4), TAGS, "full", D + 2).await;
    // Two authors with no event of these two days: `b` has one that was stored again on the first, and a gift wrap; of
    // `c`, one came on such a day after the last closed one.
    let [b, c] = [[0xbb; 32], [0xcc; 32]];
    for (n, key, kind, ins) in [
        (4, b, 1, D - 1),
        (4, b, 1, D),
        (5, b, 1059, D),
        (6, c, 1, D + 2),
        (7, c, 1, D + 4),
    ] {
        insert(&db, n, key, kind, ago(3), TAGS, "full", ins).await;
    }
    close(&db, D + 2).await;
    let doc = author(&q, A).await;
    assert_eq!(outbox(&doc), ["r1 0/1"]);
    assert_eq!(doc.found_on, None);
    assert_eq!(missing(&doc), not_recorded);
    config(ago(0) + 4 * DAY, "off").await;
    config(ago(0) + 4 * DAY + 1, "all").await;
    for key in [b, c] {
        let doc = author(&q, key).await;
        assert_eq!(
            (&doc.found_on, missing(&doc)),
            (&Some(vec![]), vec![NO_RELAY])
        );
    }

    // `c` when that day is closed
    close(&db, D + 4).await;
    let doc = author(&q, c).await;
    assert_eq!(missing(&doc), not_recorded);
}

// Property: a key with only events of kinds 445 and 1059 is a one-time key and still shows its kinds; any other key is
// counted without them. A one-time key has no count and no follower, also when a follow list names it. A key with no
// stored event is `404`, and `503` while `by_author` can lack rows, also when the key shares its first 8 bytes with a
// stored author. `declared_since` is the version from which each list named the relay, `first_insert_day` the first day
// of a sighting on it. Source of truth: the events written here, and a direct query over the sightings.
#[tokio::test]
async fn one_time_key() {
    let db = database().await;
    relays(&db, [1, 2]).await;
    let wraps = [0xbb; 32];
    for n in 1..=3 {
        event(&db, n, wraps, 1059, ago(n.into()), TAGS).await;
    }
    event(&db, 4, wraps, 445, ago(2), TAGS).await;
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
    event(&db, 0x16, A, 445, ago(8), TAGS).await;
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
        "INSERT INTO author_relay SELECT substring(e.pubkey, 1, 8), s.relay, s.ins, 0, count() \
         FROM sightings AS s INNER JOIN events AS e ON e.id = s.id GROUP BY 1, 2, 3",
    )
    .await;
    // A follows the one-time key too.
    named(&db, 3, A, &[(ago(9), 0x17, &[wraps], D)]).await;
    close(&db, D).await;
    rebuild_by_author(&db).await;
    let q = query(&db).await;

    let doc = author(&q, wraps).await;
    assert!(doc.one_time_key);
    let kinds = |doc: &AuthorDoc| -> Vec<(u16, u64, Option<Stored>)> {
        let kinds = doc.kinds.iter().flatten();
        kinds.map(|k| (k.kind, k.events, k.level)).collect()
    };
    let full = Some(Stored::Full);
    assert_eq!(kinds(&doc), [(1059, 3, full), (445, 1, full)]);
    assert_eq!(doc.events.unwrap().total, 4);
    assert_eq!(doc.months.as_ref().unwrap()[0].events, 4);
    // No statistic holds its relays, which is not "found nowhere", nor a count of it, though others name it.
    assert_eq!(doc.found_on, None);
    assert_eq!((&doc.counts, &doc.follows_change), (&None, &None));
    assert_eq!(
        missing(&doc),
        ["found_on", "counts", "follows_change", "relays_per_event"]
            .map(|field| (field, MissingWord::NotMeasured))
    );

    let doc = author(&q, A).await;
    assert!(!doc.one_time_key);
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
    testkit::is_whole(db.postgres(), Locator::ByAuthor, false).await;
    let e = q.author(&PubKey([0xee; 32]), ANSWER).await.unwrap_err();
    assert!(matches!(e, ReadError::IndexIncomplete { .. }), "{e:?}");
    let doc = author(&q, A).await;
    assert_eq!(doc.months, None);
    assert_eq!(missing(&doc), [("months", MissingWord::NotMeasured)]);
}

// Property: the profile, the follows and the relay list are those of the newest version by the rule of the current
// state, also before the first closed day and for an author, or a list, that came after the last one, whose relays wait
// for their first check. Each part that is `null` for a known cause has its word: a kind at `skip`, a version at `meta`,
// a count that comes with the next closed day: of a key with no event up to it, the counts of its own events; the relays
// of events that no sighting names, and the declared ones while the list is at `meta`. A count that does not fit the budget is refused as a whole. Source of truth: the versions written here and docs/spec/api.md#res-author.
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
    seen(&db, 0x21, 1, D).await;
    event(&db, 0x31, c, 1, ago(8), TAGS).await;
    let list = "[['r', 'wss://r1.example'], ['r', 'wss://new.example', 'read']]";
    insert(&db, 0x32, c, 10_002, ago(8), list, "full", D + 1).await;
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
    let not_yet = [
        "events",
        "kinds",
        "found_on",
        "counts",
        "follows_change",
        "marked",
        "relays_per_event",
    ]
    .map(|field| (field, MissingWord::NotYet));
    assert_eq!(missing(&doc), not_yet);
    assert_eq!((doc.rank, doc.rank_state), (None, Some(RankState::NoSeeds)));
    let before = (doc.profile, doc.follows, doc.relay_list);

    close(&db, D).await;
    let doc = author(&q, A).await;
    let now = (doc.profile.clone(), doc.follows, doc.relay_list.clone());
    assert_eq!(before, now);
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
    // the record names no relay of its events, which is no 0
    assert_eq!(missing(&doc), [NO_RELAY]);
    assert_eq!(doc.deletions.unwrap().requests, 0);

    let doc = author(&q, b).await;
    let profile = doc.profile.as_ref().unwrap();
    assert_eq!(
        (profile.content.as_deref(), profile.level),
        (None, Stored::Meta)
    );
    assert_eq!((doc.follows, doc.relay_list.clone()), (None, None));
    // one of its three events was seen on a relay; which relays it declares is not known
    let at_meta = [
        "follows",
        "relay_list",
        "relays_per_event.declared",
        "relays_per_event.on_no_declared",
    ];
    let at_meta = at_meta.map(|field| (field, MissingWord::NotMeasured));
    assert_eq!(missing(&doc), at_meta);
    let held = doc.relays_per_event.unwrap();
    assert_eq!(
        (held.events, held.not_recorded, held.on_one_relay),
        (3, 2, 1)
    );
    assert_eq!((held.declared, held.on_no_declared), (None, None));

    let doc = author(&q, c).await;
    assert_eq!((&doc.profile, doc.follows), (&None, None));
    let waits: Vec<_> = doc.relay_list.iter().flatten().collect();
    let waits: Vec<_> = waits.iter().map(|r| (r.relay.as_str(), r.reason)).collect();
    let (new, read) = (OutboxReason::NotYet, OutboxReason::NotDeclaredForWrites);
    let list = [
        ("wss://new.example", Some(read)),
        ("wss://r1.example", Some(new)),
    ];
    assert_eq!(waits, list);
    assert_eq!(missing(&doc), [NO_RELAY]);
    let doc = author(&q, d).await;
    assert_eq!((doc.events, doc.found_on.clone()), (None, None));
    let of_its_own = [
        "events",
        "kinds",
        "found_on",
        "counts.reports_sent",
        "counts.notes",
        "counts.replies",
        "marked",
        "relays_per_event",
    ];
    assert_eq!(
        missing(&doc),
        of_its_own.map(|field| (field, MissingWord::NotYet))
    );
    // what others wrote of it up to the closed day is counted
    let counts = doc.counts.unwrap();
    assert_eq!((counts.followers, counts.notes), (Some(0), None));

    let skipped = KindPolicy::new(&[(Selector::Kind(Kind(3)), Level::Skip)], Level::Full).unwrap();
    let doc = author(&query_storing(&db, skipped).await, c).await;
    assert_eq!(
        missing(&doc),
        [
            ("follows", MissingWord::NotCollected),
            ("counts.followers", MissingWord::NotCollected),
            ("follows_change", MissingWord::NotCollected),
            NO_RELAY,
        ]
    );
    let skipped = KindPolicy::new(&[(Selector::Kind(Kind(5)), Level::Skip)], Level::Full).unwrap();
    let doc = author(&query_storing(&db, skipped).await, c).await;
    assert_eq!(doc.deletions, None);
    assert_eq!(
        missing(&doc),
        [
            ("marked.deletion_requested", MissingWord::NotCollected),
            NO_RELAY,
            ("deletions", MissingWord::NotCollected),
        ]
    );

    let e = q.author(&PubKey(A), budget(1)).await.unwrap_err();
    assert_eq!(too_broad(&e).1, ["use SQL for scans"]);
}

// Property: the published count of an author holds each event, and beside it stands how many of the same events carry
// each mark: 100 events, 10 of them that the author asked to delete by id or by coordinate, 2 expired and 3 replaced.
// Marked by nothing are an event that another author asked to delete, a request that a request names, a version newer
// than the request for its coordinate, a target that is no id, and an `expiration` that is no number. An event on a later
// day is in no number, nor one of a kind that one-time keys sign; a request to vanish at every relay marks what is not
// newer, and one to some relays marks nothing. With kind 5 at `meta` its count alone is not known. Source of truth:
// docs/spec/data.md#current-state, read by hand against the events below.
#[tokio::test]
async fn counts_with_marks() {
    let db = database().await;
    let (b, id) = ([0xbb; 32], |n: u8| hex::encode([n; 32]));
    let me = hex::encode(A);
    // notes 1 to 85, of which 80 is named by the other author, 81 expired, 82 expired with a request, and 83 to 85 do not
    // expire: a time to come, no number, 0
    for n in 1..=85 {
        let tags = match n {
            81 | 82 => expires(ago(1)),
            83 => expires(4_000_000_000_u64),
            84 => expires("soon"),
            85 => expires(0),
            _ => TAGS.to_owned(),
        };
        event(&db, n, A, 1, ago(20), &tags).await;
    }
    // two coordinates: one of three versions, with a request between the second and the third, and one of two
    for (n, d, days) in [
        (90, "a", 19),
        (91, "a", 18),
        (92, "a", 10),
        (93, "b", 19),
        (94, "b", 18),
    ] {
        event(&db, n, A, 30_023, ago(days), &format!("[['d', '{d}']]")).await;
    }
    // the requests: 7 notes and the expired one by id, then the versions of `a` up to it; the last names another request
    let named: Vec<String> = [1, 2, 3, 4, 5, 6, 7, 82]
        .map(|n| format!("['e', '{}']", id(n)))
        .to_vec();
    let requests = [
        (
            100,
            format!(
                "[{}, ['e', 'x'], ['e'], ['p', '{}']]",
                named.join(", "),
                id(9)
            ),
        ),
        (101, format!("[['a', '30023:{me}:a']]")),
        (102, format!("[['e', '{}'], ['a', '']]", id(100))),
    ];
    for (n, tags) in &requests {
        event(&db, *n, A, 5, ago(15), tags).await;
    }
    for n in 103..=109 {
        event(&db, n, A, 7, ago(3), TAGS).await;
    }
    event(
        &db,
        200,
        b,
        5,
        ago(5),
        &format!("[['e', '{}'], ['a', '30023:{me}:b']]", id(80)),
    )
    .await;
    // after the last closed day, and of the kinds that one-time keys sign
    insert(&db, 201, A, 1, ago(1), &expires(ago(1)), "full", D + 1).await;
    for (n, kind) in [(202, 445), (203, 1059)] {
        event(&db, n, A, kind, ago(4), &expires(ago(1))).await;
    }
    // two authors who asked to vanish: from every relay, and from one
    let (c, d) = ([0xcc; 32], [0xdd; 32]);
    for (key, first, relay) in [(c, 210, "ALL_RELAYS"), (d, 220, "wss://r1.example")] {
        event(&db, first, key, 1, ago(9), TAGS).await;
        event(
            &db,
            first + 1,
            key,
            62,
            ago(8),
            &format!("[['relay', '{relay}']]"),
        )
        .await;
        event(&db, first + 2, key, 1, ago(7), TAGS).await;
    }
    // a request to delete the request to vanish has no effect
    let of_vanish = format!("[['e', '{}']]", id(211));
    event(&db, 213, c, 5, ago(6), &of_vanish).await;
    close(&db, D).await;
    rebuild_by_author(&db).await;

    let q = query(&db).await;
    let doc = author(&q, A).await;
    assert_eq!(doc.events.unwrap().total, 100);
    let marked = |deletion_requested, vanish_requested, expired, replaced| AuthorMarked {
        deletion_requested,
        vanish_requested,
        expired,
        replaced,
    };
    assert_eq!(doc.marked, Some(marked(Some(10), Some(0), 2, 3)));
    assert_eq!(missing(&doc), [NO_RELAY]);
    // the note and the request itself, not the note after it
    assert_eq!(
        author(&q, c).await.marked,
        Some(marked(Some(0), Some(2), 0, 0))
    );
    assert_eq!(
        author(&q, d).await.marked,
        Some(marked(Some(0), Some(0), 0, 0))
    );

    // a period with kind 5 at `meta`: a request without its tags can name any event
    run(
        &db,
        "INSERT INTO config_log (at, provenance, levels, since) VALUES \
         (now64(3), 'all', '{\"default\":\"full\",\"5\":\"meta\"}', 0)",
    )
    .await;
    let doc = author(&q, A).await;
    assert_eq!(doc.marked, Some(marked(None, Some(0), 2, 3)));
    let words = [
        ("marked.deletion_requested", MissingWord::NotMeasured),
        NO_RELAY,
    ];
    assert_eq!(missing(&doc), words);
}

// Property: an author with more events than the budget reads has every part of the document but `months` and `marked`,
// which are `null` with `over_budget`. Source of truth: the same document with a budget for all of its rows, and the number
// of rows written here.
#[tokio::test]
async fn months_over_the_budget() {
    let db = database().await;
    relays(&db, [1]).await;
    event(&db, 1, A, 10_002, ago(8), "[['r', 'wss://r1.example']]").await;
    event(&db, 2, A, 1, ago(7), TAGS).await;
    lists(&db, A, &[(ago(8), 1, &[1])], &[]).await;
    sessions(&db, vec![walk(1, 1, (0, start(0)), D)]).await;
    seen(&db, 1, 1, D).await;
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
             SELECT 1, unhex('{}'), 1700000000 + number, SHA256(toString(number)), 'meta', {D} FROM numbers(200000)",
            hex::encode(A)
        ),
    )
    .await;
    run(
        &db,
        "INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events \
         WHERE level = 'meta'",
    )
    .await;
    close(&db, D).await;
    rebuild_by_author(&db).await;
    let q = query(&db).await;
    let mut whole = author(&q, A).await;
    let events: u64 = whole.months.iter().flatten().map(|m| m.events).sum();
    assert_eq!(events, 200_002);
    let mut cut = q.author(&PubKey(A), budget(100_000)).await.unwrap();
    assert_eq!(cut.months, None);
    assert_eq!(cut.marked, None);
    let over = ["months", "marked"].map(|field| (field, MissingWord::OverBudget));
    assert_eq!(missing(&cut), over);
    assert_eq!(outbox(&cut), ["r1 1/2"]);
    assert_eq!(whole.marked.map(|m| (m.expired, m.replaced)), Some((0, 0)));
    whole.months = None;
    whole.marked = None;
    whole.missing = cut.missing.clone();
    cut.as_of_ms = whole.as_of_ms;
    assert_eq!(cut, whole);
}

// Property: where the levels of the kinds do not fit the budget, each kind stands with its number and no level, and
// `missing` says why. Source of truth: the rows written here: 300 kinds of the author, each among 299 events of others,
// more than one granule of `events` has.
#[tokio::test]
async fn levels_over_the_budget() {
    let db = database().await;
    event(&db, 1, A, 0, ago(8), "[]").await;
    run(
        &db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
             SELECT 2000 + number % 300, if(number < 300, unhex('{}'), SHA256(toString(number))), {}, \
                    SHA256(concat('e', toString(number))), 'full', {D} FROM numbers(90000)",
            hex::encode(A),
            ago(7)
        ),
    )
    .await;
    located(&db).await;
    close(&db, D).await;
    let q = query(&db).await;
    let levels = |doc: AuthorDoc| -> Vec<(u16, u64, Option<Stored>)> {
        let kinds = doc.kinds.unwrap().into_iter();
        kinds.map(|k| (k.kind, k.events, k.level)).collect()
    };
    let mut whole = levels(author(&q, A).await);
    let is_whole = |(_, events, level): &(u16, u64, Option<Stored>)| {
        (*events, *level) == (1, Some(Stored::Full))
    };
    assert_eq!(whole.len(), 301);
    assert!(whole.iter().all(is_whole), "{whole:?}");
    let cut = q.author(&PubKey(A), budget(40_000)).await.unwrap();
    let word = ("kinds.level", MissingWord::OverBudget);
    assert!(missing(&cut).contains(&word), "{:?}", cut.missing);
    for (_, _, level) in &mut whole {
        *level = None;
    }
    assert_eq!(levels(cut), whole);
}

/// `n` notes of `key`, one a minute back from the end of the window; those from the number `tie` on are of one second. A
/// third of them was seen on r1. A version of its relay list `days` before names r1 for writes.
async fn notes(db: &TempDb, key: [u8; 32], (list, days): (u8, u64), n: u64, tie: u64) {
    event(db, list, key, 10_002, ago(days), TAGS).await;
    lists(db, key, &[(ago(days), list, &[1])], &[]).await;
    let key = hex::encode(key);
    let last = start(0) + DAY - 60;
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
             SELECT 1, unhex('{key}'), {last} - 60 * least(number, {tie}), SHA256(concat('{key}', toString(number))), \
                    'full', {D} FROM numbers({n})"
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, 1, 'req', 0, fromUnixTimestamp64Milli({last}000), {D}, kind FROM events \
             WHERE pubkey = unhex('{key}') AND kind = 1 AND cityHash64(id) % 3 = 0"
        ),
    ] {
        run(db, &sql).await;
    }
}

/// `by_author` of every event of the record.
async fn located(db: &TempDb) {
    run(
        db,
        "INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events",
    )
    .await;
}

// Property: the outbox check takes at most the newest 1,000 events of the 90 days, the largest ids first in one second,
// and the document says from when it counts exactly when it leaves out older ones. An author with 1,000 or none has the
// check of all of them. More events cost no more rows, and hidden kinds change nothing, for a reader with no token
// neither. Source of truth: the events and the sightings written here, in the order of a direct query, and
// `system.query_log`, as admin.
#[tokio::test]
async fn outbox_of_the_newest_events() {
    const BOUND: u64 = 1_000;
    let db = database().await;
    relays(&db, [1]).await;
    let (just, over, tied, none, many) = ([1; 32], [2; 32], [3; 32], [4; 32], [5; 32]);
    let mixed = [6; 32];
    notes(&db, just, (0xe1, 80), BOUND - 1, u64::MAX).await;
    notes(&db, over, (0xe2, 80), BOUND, u64::MAX).await;
    notes(&db, tied, (0xe3, 80), BOUND + 50, BOUND - 50).await;
    notes(&db, none, (0xe4, 120), 0, 0).await;
    notes(&db, many, (0xe5, 80), 40 * BOUND, u64::MAX).await;
    // 2,500 events of three kinds in one second, none of the kinds with more than the bound
    notes(&db, mixed, (0xe6, 80), 0, 0).await;
    let of_mixed = hex::encode(mixed);
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
             SELECT [1, 6, 7][number % 3 + 1], unhex('{of_mixed}'), {}, SHA256(concat('mixed', toString(number))), 'full', {D} \
             FROM numbers(2500)",
            ago(1)
        ),
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT created_at, id, 1, 'req', 0, fromUnixTimestamp64Milli({}000), {D}, kind FROM events \
             WHERE pubkey = unhex('{of_mixed}') AND kind != 10002 AND cityHash64(id) % 3 = 0",
            ago(1)
        ),
    ] {
        run(&db, &sql).await;
    }
    let window = (0, start(0) + DAY);
    sessions(&db, vec![walk(1, 1, window, D)]).await;
    let hidden = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
         SELECT 4, unhex('{}'), {} - number, SHA256(concat('hidden', toString(number))), 'full', {D} FROM numbers(500)",
        hex::encode(over),
        start(0)
    );
    run(&db, &hidden).await;
    close(&db, D).await;
    located(&db).await;
    let (operator, visitor) = (query(&db).await, anonymous(&db).await);
    let mut costs = BTreeMap::new();
    for (name, key, is_cut) in [
        ("just", just, false),
        ("over", over, true),
        ("tied", tied, true),
        ("none", none, false),
        ("many", many, true),
        ("mixed", mixed, true),
    ] {
        let newest = format!(
            "SELECT count(), countIf(is_seen), min(created_at) FROM ( \
               SELECT created_at, (created_at, id) IN (SELECT created_at, id FROM sightings) AS is_seen FROM events FINAL \
               WHERE pubkey = unhex('{}') AND kind != 4 AND created_at >= {} \
               ORDER BY created_at DESC, kind DESC, id DESC LIMIT {BOUND})",
            hex::encode(key),
            start(0) + DAY - 90 * DAY
        );
        let (expected, seen, from): (u64, u64, u64) =
            db.clickhouse().query(&newest).fetch_one().await.unwrap();
        for q in [&operator, &visitor] {
            let reads = Reads::from_now(&db).await;
            let doc = author(q, key).await;
            let want = match expected {
                0 => "r1 NoEvents".to_owned(),
                _ => format!("r1 {seen}/{expected}"),
            };
            assert_eq!(outbox(&doc), [want], "{name}");
            assert_eq!(doc.checked_from, is_cut.then_some(from), "{name}");
            let mut sent = reads.all_so_far(&db).await;
            sent.retain(|r| r.sql.contains("is_kept_list") || r.sql.contains("OFFSET 999"));
            // the log names no statement of a visitor
            if !sent.is_empty() {
                costs.insert(name, (sent.len(), rows(&sent)));
            }
        }
    }
    // `author_kind` says of an author with few events that no bound is to be found
    let sent = costs.iter().map(|(name, (sent, _))| (*name, *sent));
    let want = [
        ("just", 1),
        ("many", 2),
        ("mixed", 2),
        ("none", 1),
        ("over", 2),
        ("tied", 2),
    ];
    assert_eq!(sent.collect::<Vec<_>>(), want);
    // 40 times the events: the limit ends a read in the order of the key at the end of a block of 8,192 rows
    assert!(costs["many"].1 <= costs["over"].1 + 8_192, "{costs:?}");
}

// Property: only events that the check counts take a place among its newest 1,000: none that arrived after the last
// closed day, and none that a prune removed and `by_author` still names. Source of truth: the events and the sightings
// written here, without the ones that arrived later and the removed ones.
#[tokio::test]
async fn outbox_bound_of_counted_events() {
    let db = database().await;
    relays(&db, [1]).await;
    let (late, gone) = ([2; 32], [3; 32]);
    for (key, list, ins) in [(late, 0xe2, D + 1), (gone, 0xe3, D)] {
        notes(&db, key, (list, 80), 500, u64::MAX).await;
        let newer = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
             SELECT 7, unhex('{}'), {} - intDiv(number, 1000), SHA256(concat('newer{list}', toString(number))), 'full', {ins} \
             FROM numbers(1100)",
            hex::encode(key),
            start(0) + DAY - 1
        );
        run(&db, &newer).await;
    }
    sessions(&db, vec![walk(1, 1, (0, start(0) + DAY), D)]).await;
    close(&db, D).await;
    located(&db).await;
    let remove = format!(
        "DELETE FROM events WHERE kind = 7 AND pubkey = unhex('{}') SETTINGS mutations_sync = 2",
        hex::encode(gone)
    );
    run(&db, &remove).await;
    let q = query(&db).await;
    for (name, key) in [("late", late), ("gone", gone)] {
        let counted = format!(
            "SELECT count(), countIf((created_at, id) IN (SELECT created_at, id FROM sightings)) FROM events FINAL \
             WHERE pubkey = unhex('{}') AND ins <= {D}",
            hex::encode(key)
        );
        let (expected, seen): (u64, u64) =
            db.clickhouse().query(&counted).fetch_one().await.unwrap();
        assert_eq!(expected, 501, "{name}");
        let doc = author(&q, key).await;
        assert_eq!(outbox(&doc), [format!("r1 {seen}/{expected}")], "{name}");
        assert_eq!(doc.checked_from, None, "{name}");
    }
}

// Property: a check that does not fit the budget of the request takes nothing else from the document: each relay that the
// author declares for writes says why it has no counts. Source of truth: the same document with a budget for all.
#[tokio::test]
async fn outbox_over_the_budget() {
    let db = database().await;
    relays(&db, [1, 2]).await;
    notes(&db, A, (0xe1, 80), 5_000, u64::MAX).await;
    lists(&db, A, &[(ago(80), 0xe1, &[1])], &[2]).await;
    sessions(&db, vec![walk(1, 1, (0, start(0) + DAY), D)]).await;
    close(&db, D).await;
    located(&db).await;
    let q = query(&db).await;
    let whole = author(&q, A).await;
    assert_eq!(whole.relay_list.as_ref().unwrap().len(), 2);
    let cut = q.author(&PubKey(A), budget(2_500)).await.unwrap();
    assert_eq!(outbox(&cut), ["r1 OverBudget", "r2 NotDeclaredForWrites"]);
    assert_eq!((cut.checked_from, cut.events), (None, whole.events));
    assert_eq!((cut.found_on, cut.follows), (whole.found_on, whole.follows));
}

/// What the job writes of the lists of `author` of the kind `kind` that hold one after the other: `(created_at, id, the
/// named keys, insert day)`, no list without a row of its own.
async fn named(db: &TempDb, kind: u16, author: [u8; 32], versions: &[(u64, u8, &[[u8; 32]], u16)]) {
    let from = |i: usize| versions.get(i).map_or(u64::MAX, |version| version.0);
    let mut rows = Vec::new();
    for (i, (at, id, keys, ins)) in versions.iter().enumerate() {
        rows.push((ZERO, *at, *id, from(i + 1), *ins));
        for key in *keys {
            let names = |j: usize| {
                versions
                    .get(j)
                    .is_some_and(|version| version.2.contains(key))
            };
            if i > 0 && names(i - 1) {
                continue; // the span goes on
            }
            let end = (i + 1..=versions.len()).find(|j| !names(*j)).unwrap();
            rows.push((*key, *at, *id, from(end), *ins));
        }
    }
    let author = hex::encode(author);
    let rows: Vec<String> = rows
        .iter()
        .map(|(target, at, id, to, ins)| {
            let target = hex::encode(target);
            format!(
                "({kind}, unhex('{target}'), unhex('{author}'), {at}, unhex(repeat('{id:02x}', 32)), {to}, {ins}, 1, {D}, 0)"
            )
        })
        .collect();
    run(
        db,
        &format!("INSERT INTO list_span VALUES {}", rows.join(", ")),
    )
    .await;
}

const ZERO: [u8; 32] = [0; 32];

/// The row of `key` in `author_counts` for the insert day `ins`: the first `created_at`, posts, replies, reactions and
/// reports received, reports sent.
async fn counted(db: &TempDb, key: [u8; 32], ins: u16, [first, counts @ ..]: [u64; 6]) {
    let counts = counts.map(|n| n.to_string()).join(", ");
    let key = hex::encode(key);
    let sql =
        format!("INSERT INTO author_counts VALUES (unhex('{key}'), {ins}, {first}, {counts})");
    run(db, &sql).await;
}

// Property (`author::rank_and_counts`): a key of the graph has its rank, score and position with the run, and the counts
// that the run took; a key outside it has `not_in_graph` with the counts at the cut of the run, and no follower. Both
// have the public mutes at that cut, not those of today. With no seeds, and with seeds before the first run and over the
// bound, the counts are those of the last closed day, with the followers of today, and the state says why there is no
// rank. A count of a kind that is not stored has its word. Source of truth: the rows written here, counted by hand, and
// `named_at`, the view that the ranking reads, at every cut.
#[tokio::test]
async fn rank_and_counts() {
    let db = database().await;
    relays(&db, [1]).await;
    let [b, c, f, g] = [[0xbb; 32], [0xcc; 32], [0xf1; 32], [0xf2; 32]];
    for (n, key) in [(1, A), (2, b), (3, c), (4, f), (5, g)] {
        event(&db, n, key, 1, ago(9), TAGS).await;
    }
    rebuild_by_author(&db).await;
    // F names A and B from the day 5 before D, and B alone from the day before D; G names B since that day.
    let day = |days: u16| D - days;
    for kind in [3, 10_000] {
        named(
            &db,
            kind,
            f,
            &[
                (ago(5), 0x31, &[A, b], day(5)),
                (ago(1), 0x32, &[b], day(1)),
            ],
        )
        .await;
        named(
            &db,
            kind,
            g,
            &[(ago(5), 0x33, &[], day(5)), (ago(1), 0x34, &[b], day(1))],
        )
        .await;
    }
    counted(&db, A, day(3), [500, 7, 2, 40, 3, 1]).await;
    counted(&db, b, day(3), [900, 1, 1, 10, 0, 0]).await;
    counted(&db, b, day(1), [800, 4, 2, 5, 2, 1]).await;
    close(&db, D).await;

    let none = query(&db).await;
    let q = query(&db).await.ranking(true);
    let numbers = |doc: &AuthorDoc| {
        let c = doc.counts.clone().unwrap();
        let known = [
            c.followers,
            c.muted_by,
            c.reports_recd,
            c.reports_sent,
            c.notes,
            c.replies,
            c.reactions_recd,
            c.first_created_at,
        ];
        (c.as_of, known.map(|n| n.unwrap_or(u64::MAX)))
    };
    let of_today = [
        (A, [0, 0, 3, 1, 9, 2, 40, 500]),
        (b, [2, 2, 2, 1, 8, 3, 15, 800]),
        (c, [0, 0, 0, 0, 0, 0, 0, u64::MAX]),
    ];
    for (key, expected) in of_today {
        let doc = author(&none, key).await;
        assert_eq!(numbers(&doc), ("2026-12-09".to_owned(), expected));
        assert_eq!((doc.rank, doc.rank_state), (None, Some(RankState::NoSeeds)));
        let doc = author(&q, key).await;
        assert_eq!(numbers(&doc).1, expected);
        assert_eq!(doc.rank_state, Some(RankState::NoConvergedRun));
        assert_eq!(missing(&doc), [NO_RELAY]);
    }
    let over = json!({"as_of": "2026-12-09", "nodes": 6, "edges": 9, "need_bytes": 180, "bound_bytes": 100});
    let over = json!({"state": "over_memory_bound", "in_force": null, "last": null, "over": over});
    maintain_says(&db, &over).await;
    let doc = author(&q, A).await;
    assert_eq!(doc.rank_state, Some(RankState::OverTheMemoryBound));
    assert_eq!(numbers(&doc).1, of_today[0].1);

    // the last run has no key any more, as after a restore, and maintain has not read the runs yet
    let lost = "INSERT INTO rank_runs (run, as_of, passes, converged) VALUES (40, toUInt16(toDate('2026-12-09')), 80, 1)";
    run(&db, lost).await;
    maintain_says(&db, &json!(null)).await;
    let doc = author(&q, A).await;
    assert_eq!(doc.rank_state, Some(RankState::ComputedAnew));
    assert_eq!(numbers(&doc).1, of_today[0].1);

    // the run read the graph two days before D
    let key = |pubkey, score, rank| Ranked {
        pubkey,
        score,
        rank,
    };
    let keys = vec![key(f, 0.2, 0), key(A, 0.5, 100), key(b, 0.3, 0)];
    let ranking = Ranking {
        as_of: day(2),
        ..Ranking::of(41, keys, vec![(f, A), (f, b)])
    };
    ranking.write(&db).await;
    run(
        &db,
        &format!(
            "ALTER TABLE rank UPDATE first_ca = 500, posts = 7, replies = 2, reactions_recd = 40, reports_recd = 3, \
             reports_sent = 1 WHERE pubkey = unhex('{}') SETTINGS mutations_sync = 2",
            hex::encode(A)
        ),
    )
    .await;
    let doc = author(&q, A).await;
    assert_eq!(
        numbers(&doc),
        ("2026-12-07".to_owned(), [1, 1, 3, 1, 9, 2, 40, 500])
    );
    let rank = doc.rank.unwrap();
    assert_eq!(
        (rank.rank, rank.score, rank.position, doc.rank_state),
        (100, 0.5, 1, None)
    );
    let run_of = &rank.run;
    assert_eq!(
        (run_of.run, run_of.as_of.as_str(), run_of.converged),
        (41, "2026-12-07", true)
    );
    assert_eq!(
        (
            run_of.nodes,
            run_of.listed,
            run_of.dangling,
            run_of.edges,
            run_of.passes
        ),
        (3, 1, 2, 2, 41)
    );
    let seed = nip19::encode(&nip19::Input::Author(PubKey(f)));
    assert_eq!(run_of.seeds, [seed]);
    // not in the graph: the counts of the days up to the cut
    counted(&db, c, day(3), [700, 1, 0, 0, 0, 0]).await;
    counted(&db, c, day(1), [600, 1, 0, 0, 0, 0]).await;
    let doc = author(&q, c).await;
    assert_eq!(
        (&doc.rank, doc.rank_state),
        (&None, Some(RankState::NotInTheGraph))
    );
    assert_eq!(
        numbers(&doc),
        ("2026-12-07".to_owned(), [0, 0, 0, 0, 1, 0, 0, 700])
    );
    // left out by the run as a one-time key, with its first note a day later: one list at the cut names it, another one only after it
    let h = [0xf3; 32];
    named(&db, 3, h, &[(ago(5), 0x35, &[c], day(5))]).await;
    named(&db, 3, [0xf4; 32], &[(ago(1), 0x36, &[c], day(1))]).await;
    let doc = author(&q, c).await;
    assert_eq!(doc.rank_state, Some(RankState::NotInTheGraph));
    assert_eq!(numbers(&doc).1[0], 1);
    // the run of an earlier file, whose seeds are gone
    assert_eq!(author(&none, A).await.rank_state, Some(RankState::NoSeeds));

    // a newer run for each later cut
    for days in (0..=6).rev() {
        let ranking = Ranking {
            run: 60 - u32::from(days),
            as_of: day(days),
            ..ranking.clone()
        };
        ranking.write(&db).await;
        for key in [A, b] {
            let sql = format!(
                "SELECT count() FROM named_at(kind = 10000, cut = {}) WHERE target = unhex('{}')",
                day(days),
                hex::encode(key)
            );
            let of_the_view: u64 = db.clickhouse().query(&sql).fetch_one().await.unwrap();
            let counts = author(&q, key).await.counts.unwrap();
            assert_eq!(counts.muted_by, Some(of_the_view), "{days} days before");
        }
    }
}

// Property (`author::follows_change`): the followers gained and lost in the 30 days up to the last closed day. A
// follower is gained when a list names the key and the list before it did not, never by a first list, and lost by the
// next list, an empty one too; a list before the window counts in neither, and one follower can count in both. Source of
// truth: the counts of the fixture of docs/spec/statistics.md#list-span (B 1 and 1, C 0 and 1, D 1 and 1), and the
// edges of the window counted by hand.
#[tokio::test]
async fn follows_change() {
    let db = database().await;
    relays(&db, [1]).await;
    let key = |n: u8| [n; 32];
    let [a, b, c, d, e, f, z] = [1, 11, 12, 13, 5, 6, 0x77].map(key);
    for (n, key) in [(1, b), (2, c), (3, d), (4, z)] {
        event(&db, n, key, 1, ago(20), TAGS).await;
    }
    rebuild_by_author(&db).await;
    let versions: [(u64, u8, &[[u8; 32]], u16); 3] = [
        (ago(9), 0x41, &[b, c], D - 9),
        (ago(8), 0x42, &[b, d], D - 8),
        (ago(7), 0x43, &[], D - 7),
    ];
    named(&db, 3, a, &versions).await;
    named(
        &db,
        3,
        e,
        &[(ago(9), 0x44, &[f], D - 9), (ago(8), 0x45, &[f, b], D - 6)],
    )
    .await;
    named(&db, 3, f, &[(ago(9), 0x46, &[c], D - 9)]).await;
    // Z: a gain one second before the window and a loss at its first second; the first second after it counts not
    let from = start(29);
    let edges: [(u64, u8, &[[u8; 32]], u16); 5] = [
        (from - 9, 0x51, &[], D - 30),
        (from - 1, 0x52, &[z], D - 30),
        (from, 0x53, &[], D - 29),
        (start(0) + DAY - 1, 0x54, &[z], D),
        (start(0) + DAY, 0x55, &[], D),
    ];
    named(&db, 3, key(7), &edges).await;
    close(&db, D).await;

    let q = query(&db).await;
    for (key, gained, lost) in [(b, 1, 1), (c, 0, 1), (d, 1, 1), (z, 1, 1)] {
        let change = author(&q, key).await.follows_change.unwrap();
        let expected = ("2026-11-09", gained, lost);
        assert_eq!(
            (change.since.as_str(), change.gained, change.lost),
            expected
        );
    }
}

// Property (`author::a_lowered_list`): when `prune --marked --to meta` took the tags of the contact list of X, only what
// that list carried is not there. X has no `follows` and its word, and its counts stand. Y, whom nothing was lowered of,
// has its follows. B, whom X named until that list, has the followers whose lists are read: Y and Z. X is no loss of B, as
// nobody can say whom that list named, and Z, whose list came after one without tags, is no gain. Source of truth: the
// lists written here, by hand, with the rows that a rebuild makes of them (docs/spec/api.md#res-author).
#[tokio::test]
async fn a_lowered_list() {
    let db = database().await;
    relays(&db, [1]).await;
    let [b, x, y, z] = [0xb1, 0xa1, 0xa2, 0xa3].map(|n| [n; 32]);
    event(&db, 1, b, 1, ago(9), TAGS).await;
    let names_b = format!("[['p', '{}']]", hex::encode(b));
    insert(&db, 0x62, x, 3, ago(5), "[]", "meta", D - 5).await;
    event(&db, 0x63, y, 3, ago(4), &names_b).await;
    event(&db, 0x65, z, 3, ago(3), &names_b).await;
    rebuild_by_author(&db).await;
    let of_x: [(u64, u8, &[[u8; 32]], u16); 2] =
        [(ago(9), 0x61, &[b], D - 9), (ago(5), 0x62, &[], D - 5)];
    let of_z: [(u64, u8, &[[u8; 32]], u16); 2] =
        [(ago(6), 0x64, &[], D - 6), (ago(3), 0x65, &[b], D - 3)];
    named(&db, 3, x, &of_x).await;
    named(&db, 3, y, &[(ago(4), 0x63, &[b], D - 4)]).await;
    named(&db, 3, z, &of_z).await;
    run(
        &db,
        "INSERT INTO list_span SELECT * REPLACE (0 AS tags_known, written + 1 AS written) FROM list_span \
         WHERE target = toFixedString('', 32) AND list IN (unhex(repeat('62', 32)), unhex(repeat('64', 32)))",
    )
    .await;
    run(
        &db,
        "INSERT INTO prune_log VALUES (1, now64(3), 'level', '{\"marked\":true,\"to\":\"meta\"}', ['events'], 'done', \
         3, 2, now64(3))",
    )
    .await;
    close(&db, D).await;

    let q = query(&db).await;
    let unknown = |doc: &AuthorDoc| {
        let words = missing(doc).into_iter().map(|(field, _)| field.to_owned());
        let others = ["profile", "relay_list", "relays_per_event"];
        let of_lists = words.filter(|field| !others.contains(&field.as_str()));
        of_lists.collect::<Vec<_>>()
    };
    for (key, follows, followers) in [(b, None, 2), (x, None, 0), (y, Some(1), 0)] {
        let doc = author(&q, key).await;
        let counts = doc.counts.as_ref().unwrap();
        assert_eq!((doc.follows, counts.followers), (follows, Some(followers)));
        let rest = [
            counts.muted_by,
            counts.reports_recd,
            counts.notes,
            counts.reactions_recd,
        ];
        assert!(rest.iter().all(Option::is_some), "{counts:?}");
        let change = doc.follows_change.as_ref().unwrap();
        assert_eq!((change.gained, change.lost), (0, 0));
        let expected = if key == x { vec!["follows"] } else { vec![] };
        assert_eq!(unknown(&doc), expected);
    }
}

/// `by_author` from the stored events, as maintain rebuilds it.
async fn rebuild_by_author(db: &TempDb) {
    rebuild_day(db, &[Locator::ByAuthor], D.into()).await;
}

// Property: the document opens the parts of the months that have an event of the author, and none of the others: 24 more
// months of other keys, whose parts begin and end around every key, add no part to it and change nothing. A key with the
// same first eight bytes, which `by_author` cannot tell from the author, changes nothing either. Source of truth: the
// document and its parts before the other months came, from `system.query_log`.
#[tokio::test]
async fn only_the_months_of_the_author() {
    let db = database().await;
    relays(&db, [1]).await;
    run(&db, "SYSTEM STOP MERGES events").await;
    event(&db, 1, A, 0, ago(8), TAGS).await;
    event(&db, 2, A, 3, ago(8), "[['p', repeat('11', 32)]]").await;
    event(&db, 3, A, 10_002, ago(8), TAGS).await;
    event(&db, 4, A, 1, ago(3), TAGS).await;
    let request = format!("[['e', '{}']]", "04".repeat(32));
    event(&db, 5, A, 5, ago(1), &request).await;
    lists(&db, A, &[(ago(8), 3, &[1])], &[]).await;
    seen(&db, 4, 1, D).await;
    let mut twin = A;
    twin[31] = 0;
    event(&db, 6, twin, 0, ago(2), TAGS).await;
    sessions(&db, vec![walk(1, 1, (0, start(0) + DAY), D)]).await;
    close(&db, D).await;
    let read = async || {
        rebuild_by_author(&db).await;
        let q = query(&db).await;
        let reads = Reads::from_now(&db).await;
        let mut doc = author(&q, A).await;
        doc.as_of_ms = 0;
        let sent = reads.all_so_far(&db).await;
        let of_events = sent.iter().filter(|r| r.reads("events"));
        (doc, of_events.map(|r| r.parts).sum::<u64>())
    };
    let (doc, parts) = read().await;
    assert_eq!(doc.profile.as_ref().map(|p| p.versions.get()), Some(1));
    assert_eq!(
        doc.marked.as_ref().map(|m| m.deletion_requested),
        Some(Some(1))
    );
    assert_eq!(doc.deletions.as_ref().map(|d| d.requests), Some(1));

    let others = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, level, ins) \
         SELECT [0, 1, 3, 5, 10002][number % 5 + 1], SHA256(toString(number)), \
                {} - 2592000 * (1 + intDiv(number, 500)), SHA256(concat('other', toString(number))), 'full', {D} \
         FROM numbers(12000)",
        ago(30)
    );
    run(&db, &others).await;
    let months = "SELECT uniqExact(partition) FROM system.parts \
                  WHERE database = currentDatabase() AND table = 'events' AND active";
    let months: u64 = db.clickhouse().query(months).fetch_one().await.unwrap();
    assert!(months >= 24, "{months} months");
    let (after, more) = read().await;
    assert_eq!(after, doc);
    // one statement that opens them adds a part for each
    assert!(more < parts + 24, "{parts} parts, then {more}");
}

// Property: a relay of the author is declared or not only by a stored list: without one that is not known, and never "no".
// A first list that came after the last closed day has its word. Source of truth: docs/spec/api.md#res-author and the
// lists written here.
#[tokio::test]
async fn declared_is_not_known_without_a_list() {
    let db = database().await;
    relays(&db, [1, 2]).await;
    event(&db, 1, A, 1, ago(3), TAGS).await;
    let pk8 = hex::encode(&A[..8]);
    let held = format!(
        "INSERT INTO author_relay VALUES (unhex('{pk8}'), 1, {D}, 0, 2), (unhex('{pk8}'), 2, {D}, 0, 1)"
    );
    run(&db, &held).await;
    close(&db, D).await;
    let q = query(&db).await;
    let field = "found_on.declared";
    let declared = async || {
        let doc = author(&q, A).await;
        let found = doc.found_on.iter().flatten().map(|f| f.declared);
        let word = missing(&doc).into_iter().find(|(of, _)| *of == field);
        (found.collect::<Vec<_>>(), word.map(|(_, word)| word))
    };
    assert_eq!(declared().await, (vec![None, None], None));

    let list = "[['r', 'wss://r1.example']]";
    insert(&db, 2, A, 10_002, ago(2), list, "full", D + 1).await;
    let not_yet = Some(MissingWord::NotYet);
    assert_eq!(declared().await, (vec![None, None], not_yet));

    lists(&db, A, &[(ago(2), 2, &[1])], &[]).await;
    assert_eq!(declared().await, (vec![Some(true), Some(false)], None));
}

// Property: an event in a month that `by_author` does not have yet is on the page of its author, whichever way the table is
// behind: it waits for its rebuild, or the epoch of the event has written `events` and is not acknowledged. Source of
// truth: the events written here, which `by_author` never gets.
#[tokio::test]
async fn a_month_that_by_author_lacks() {
    let db = database().await;
    event(&db, 1, A, 1, ago(3), TAGS).await;
    let old = ago(200);
    for (n, kind, at) in [(2, 0, old), (3, 5, old - 40 * DAY)] {
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, content, level, ins) VALUES \
             ({kind}, unhex('{}'), {at}, unhex(repeat('{n:02x}', 32)), 'x', 'full', {D})",
            hex::encode(A)
        );
        run(&db, &sql).await;
    }
    close(&db, D).await;
    let q = query(&db).await;
    testkit::is_whole(db.postgres(), Locator::ByAuthor, false).await;
    let waits = author(&q, A).await;
    testkit::is_whole(db.postgres(), Locator::ByAuthor, true).await;

    let epoch = 86_400_000 * (u64::from(D) + 1);
    let landed = format!(
        "INSERT INTO by_arrival SELECT {epoch}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
         FROM events WHERE kind != 1"
    );
    run(&db, &landed).await;
    common::acknowledge(&db, &[epoch - 1]).await;
    let sql = format!("INSERT INTO open_epoch (epoch, writer) VALUES ({epoch}, 'live')");
    db.postgres().batch_execute(&sql).await.unwrap();
    let open = author(&q, A).await;

    for (name, doc) in [("waits", &waits), ("open", &open)] {
        let profile = doc.profile.as_ref();
        let profile = profile.map(|p| (p.created_at, p.versions.get()));
        assert_eq!(profile, Some((old, 1)), "{name}");
        assert_eq!(
            doc.deletions.as_ref().map(|d| d.requests),
            Some(1),
            "{name}"
        );
    }
    assert_eq!(missing(&waits)[0], ("months", MissingWord::NotMeasured));
    let months = open
        .months
        .iter()
        .flatten()
        .map(|m| (m.month.as_str(), m.events));
    assert_eq!(months.collect::<Vec<_>>(), [("2026-12", 1)]);
}

// Property: a key with 100,000 versions of its profile, the newest 5,000 dated ahead, has the name of the newest version
// that counts, and the read of its three current versions stays inside the budget of a reader without a token. Source of
// truth: the versions written here and the rule of docs/spec/data.md#current-state.
#[tokio::test]
async fn a_key_with_many_versions() {
    let db = database().await;
    let key = hex::encode(A);
    let (first, dated) = (ago(30), u64::from(D) * DAY + 90 * DAY);
    let versions = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
         SELECT 0, unhex('{key}'), if(number < 95000, {first} + number, {dated} + number), \
                unhex(leftPad(lower(hex(number)), 64, '0')), unhex(repeat('00', 64)), [], \
                concat('{{\"name\":\"', toString(number), '\"}}'), 16, 'full', {D} FROM numbers(100000)"
    );
    run(&db, &versions).await;
    insert(
        &db,
        0xf1,
        A,
        10_002,
        ago(8),
        "[['r', 'wss://r1.example']]",
        "full",
        D,
    )
    .await;
    rebuild_by_author(&db).await;
    let anonymous = Budget {
        max_time: ANSWER.max_time,
        ..Budget::ANONYMOUS
    };
    let q = query(&db).await;
    let doc = q.author(&PubKey(A), anonymous).await.unwrap();
    let profile = doc.profile.unwrap();
    assert_eq!(profile.content.as_deref(), Some(r#"{"name":"94999"}"#));
    assert_eq!(profile.versions.get(), 100_000);
    assert_eq!(doc.relay_list.unwrap().len(), 1);
}

// Property: an author with an event of nearly every kind has its page, with the level of each kind and the outbox check of
// its newest events. Anybody can sign such events in one month, and the text of a statement ends at 262,144 bytes. Source of
// truth: the events written here.
#[tokio::test]
async fn an_author_of_every_kind() {
    const KINDS: usize = 45_000;
    let db = database().await;
    relays(&db, [1]).await;
    notes(&db, A, (0xe1, 80), 0, 0).await;
    // none of a relay list, and none of a restricted kind
    let events = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content, level, ins) \
         SELECT 2000 + number AS k, unhex('{}'), {} + number, SHA256(toString(number)), 'x', 'full', {D} \
         FROM numbers({KINDS}) WHERE k NOT IN (10002, 30078)",
        hex::encode(A),
        ago(3)
    );
    run(&db, &events).await;
    sessions(&db, vec![walk(1, 1, (0, start(0) + DAY), D)]).await;
    located(&db).await;
    close(&db, D).await;
    let doc = author(&query(&db).await, A).await;
    assert_eq!(outbox(&doc), ["r1 0/1000"]);
    let kinds = doc.kinds.unwrap();
    let of_full = kinds.iter().filter(|k| k.level == Some(Stored::Full));
    assert_eq!((kinds.len(), of_full.count()), (KINDS - 1, KINDS - 1));
}

// Property: a visitor's page of an author says nothing of the hidden events of that person: the document is the same, and
// every statement reads the same rows, with none and with 20,000 of them, of a person with few events and of one with more
// than the outbox check takes. The months count each event once, also where no merge took its copies yet. Source of truth:
// the events written here, by month; `system.query_log`.
#[tokio::test]
async fn hidden_events_cost_a_visitor_nothing() {
    let (few, many) = (A, [0xbb; 32]);
    let db = database().await;
    relays(&db, [1]).await;
    // a merge between two pages takes copies away, and with them rows of the reads
    for table in ["by_author", "events"] {
        run(&db, &format!("SYSTEM STOP MERGES {table}")).await;
    }
    event(&db, 1, few, 0, ago(40), TAGS).await;
    event(&db, 2, few, 1, ago(3), TAGS).await;
    event(&db, 3, few, 1, ago(3), TAGS).await;
    notes(&db, many, (4, 80), 1_100, u64::MAX).await;
    for _ in 0..2 {
        located(&db).await;
    }
    close(&db, D).await;
    let visitor = anonymous(&db).await;
    // the first page of all loads the relay map
    author(&visitor, few).await;
    let mut pages = Vec::new();
    for hidden in [0, 20_000] {
        let mut of_hidden = Vec::new();
        for key in [few, many] {
            let sql = format!(
                "INSERT INTO by_author SELECT unhex('{}'), {} - number, 4, substring(SHA256(toString(number)), 1, 8) \
                 FROM numbers({hidden})",
                hex::encode(&key[..8]),
                ago(3)
            );
            run(&db, &sql).await;
            let reads = Reads::from_now(&db).await;
            let mut doc = author(&visitor, key).await;
            doc.as_of_ms = 0;
            let sent = reads.of_visitor(&db).await.into_iter();
            of_hidden.push((doc, sent.map(|r| r.rows).collect::<Vec<_>>()));
        }
        pages.push(of_hidden);
    }
    let months = pages[0][0].0.months.iter().flatten().map(|m| m.events);
    assert_eq!(months.collect::<Vec<_>>(), [1, 2]);
    assert!(pages[0][1].0.checked_from.is_some());
    assert_eq!(pages[0], pages[1]);
}
