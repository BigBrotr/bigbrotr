//! The dedupe map, the known read, the key read and the local sets on the engines of compose.yaml
//! (docs/spec/collect.md#dedupe-map). The checks are SQL written here from the rules of docs/spec/data.md, never read
//! from the map.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, Check, Reject, admit};
use bigbrotr_core::{
    Access, Event, EventId, Kind, KindPolicy, Level, Method, PubKey, Received, RelayId, Window,
    parse,
};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::Store;
use bigbrotr_store::dedupe::fallback::{BATCH, Found, Key, resolve};
use bigbrotr_store::dedupe::known::{known_ids, stored};
use bigbrotr_store::dedupe::{Recent, Seen};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Epoch;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};

/// The receive time of the copies, 2026-12-09 22:26:40 UTC.
const NOW_MS: i64 = 1_796_860_000_000;
/// The seal of every epoch: the last 100 ms of that day, and its W 5 min before.
const SEAL_MS: i64 = 1_796_860_799_900;
const W_MS: i64 = SEAL_MS - 300_000;

fn policy() -> &'static KindPolicy {
    static POLICY: OnceLock<KindPolicy> = OnceLock::new();
    POLICY.get_or_init(|| KindPolicy::all(Level::Full))
}

/// The copy of `e` that `relay` served, through `admit` with the fingerprint of the map as its closure.
fn admit_by(map: &Recent, e: &Event, relay: RelayId, recv_ms: i64) -> Result<Admitted, Reject> {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        method: Method::Req,
        access: Access::Anon,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&r, policy(), 1 << 20, |id| map.fingerprint(id))
}

/// The admission stage of collect for one copy of history, on the store side of docs/spec/collect.md#dedupe-map: a known
/// id enters at once; one that the map lacks goes to the known read, then is known when its body is stored and new when
/// it is not. The copy goes into the epoch with the answer.
async fn stage(map: &mut Recent, store: &Store, a: Admitted, epoch: &mut Epoch) -> Seen {
    let known = match map.lookup(&a.event().id) {
        Seen::Unsure => {
            let keys = [Key::of(a.event())];
            let known = stored(store, Provenance::All, &keys).await.unwrap();
            !known.is_empty()
        }
        Seen::New | Seen::Known { .. } => false,
    };
    let seen = if known {
        map.stored(&a)
    } else {
        map.enter(&a, epoch.number())
    };
    epoch.push(a, seen);
    seen
}

/// `n` relays in the registry of `db`.
async fn relays(db: &TempDb, n: usize) -> Vec<RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("wss://relay{i}.example.com")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

/// 32 bytes from the hex of ClickHouse.
fn event_id(hex: &str) -> EventId {
    EventId(hex::decode(hex).unwrap().try_into().unwrap())
}

async fn ch_count(db: &TempDb, sql: &str, id: &EventId) -> u64 {
    db.clickhouse()
        .query(sql)
        .bind(hex::encode(id.0))
        .fetch_one()
        .await
        .unwrap()
}

/// Every body row of `id`, merged or not: a second row is a second write.
async fn body_rows(db: &TempDb, id: &EventId) -> u64 {
    ch_count(db, "SELECT count() FROM events WHERE id = unhex(?)", id).await
}

/// The relays with a copy of `id`.
async fn copy_relays(db: &TempDb, id: &EventId) -> Vec<u32> {
    db.clickhouse()
        .query("SELECT DISTINCT relay_url_id FROM copy_changes WHERE id = unhex(?) ORDER BY relay_url_id")
        .bind(hex::encode(id.0))
        .fetch_all()
        .await
        .unwrap()
}

/// No merge folds two body rows into one while a test counts them.
async fn stop_merges(db: &TempDb) {
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
}

fn sealed(mut epoch: Epoch) -> Epoch {
    testkit::seal(&mut epoch, SEAL_MS, W_MS);
    epoch
}

/// The key reads that ClickHouse ran in this database, once there are at least `n`, the reads the test knows
/// must have run (`TempDb::query_log`).
async fn key_reads(db: &TempDb, n: usize) -> usize {
    let reads: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query_kind = 'Select' AND startsWith(query, 'SELECT kind, pubkey, created_at, id, min(insert_day)')",
            n,
        )
        .await;
    reads.len()
}

/// The known reads of copies that ClickHouse ran in this database, as `key_reads`.
async fn known_reads(db: &TempDb, n: usize) -> usize {
    let reads: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query_kind = 'Select' AND query LIKE 'SELECT created_at, id, any(kind) AS kind FROM copy_changes%'",
            n,
        )
        .await;
    reads.len()
}

// Property: a first copy with a false signature leaves nothing in the map, so the real event that arrives after it
// is new and its body is written; once the real one is in, a copy with a false signature still fails and a copy with
// the real signature passes by its fingerprint as a copy only. Source of truth: the signature of the signed
// event, and the body rows and copies that ClickHouse holds.
#[tokio::test]
async fn false_first_copy_cannot_hide_the_real_one() {
    let db = TempDb::new().await;
    stop_merges(&db).await;
    let relays = relays(&db, 3).await;
    let e = synthetic(1).remove(0);
    // The id does not cover the signature: the forged copy has the id of the real event.
    let mut forged = e.clone();
    forged.sig[7] ^= 0x40;
    let mut map = Recent::default();
    let mut w = db.writer().await;

    assert_eq!(
        admit_by(&map, &forged, relays[0], NOW_MS).err(),
        Some(Reject::BadSig)
    );
    assert_eq!(map.lookup(&e.id), Seen::Unsure);
    let mut epoch = testkit::epoch(1);
    let real = admit_by(&map, &e, relays[1], NOW_MS + 1).unwrap();
    assert_eq!(
        stage(&mut map, db.store(), real, &mut epoch).await,
        Seen::New
    );
    w.commit(&sealed(epoch)).await.unwrap();

    assert_eq!(
        admit_by(&map, &forged, relays[2], NOW_MS + 2).err(),
        Some(Reject::BadSig)
    );
    let mut epoch = testkit::epoch(2);
    let again = admit_by(&map, &e, relays[2], NOW_MS + 3).unwrap();
    assert_eq!(again.check(), Check::Fingerprint);
    assert!(matches!(
        stage(&mut map, db.store(), again, &mut epoch).await,
        Seen::Known { sig8: Some(_) }
    ));
    w.commit(&sealed(epoch)).await.unwrap();

    assert_eq!(body_rows(&db, &e.id).await, 1);
    let sig: String = db
        .clickhouse()
        .query("SELECT hex(sig) FROM events FINAL WHERE id = unhex(?)")
        .bind(hex::encode(e.id.0))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(sig, hex::encode_upper(e.sig));
    assert_eq!(
        copy_relays(&db, &e.id).await,
        vec![relays[1].0, relays[2].0]
    );
}

#[derive(Clone, Debug)]
enum Pick {
    Stored(usize),
    /// A stored key with one column changed: the id alone does not match.
    OtherKind(usize),
    OtherPubkey(usize),
    OtherCreatedAt(usize),
    OtherId(usize),
    Random([u8; 32]),
}

fn pick() -> impl Strategy<Value = Pick> {
    prop_oneof![
        (0..STORED).prop_map(Pick::Stored),
        (0..STORED).prop_map(Pick::OtherKind),
        (0..STORED).prop_map(Pick::OtherPubkey),
        (0..STORED).prop_map(Pick::OtherCreatedAt),
        (0..STORED).prop_map(Pick::OtherId),
        any::<[u8; 32]>().prop_map(Pick::Random),
    ]
}

const STORED: usize = 1_000;

/// `created_at` of the key `number`: half of the keys after 2^32, the others over the months.
const AT: &str = "multiIf(number % 2 = 0, 18000000000000000000 + number % 50, number % 50 = 1, 1577836799, \
    number % 50 = 3, 1577836800, number % 50 = 5, 2208988799, number % 50 = 7, 2208988800, \
    1483228800 + number % 50 * 15778800)";

fn key_of(stored: &[Key], p: &Pick) -> Key {
    let flip = |mut b: [u8; 32]| {
        b[31] ^= 1;
        b
    };
    match *p {
        Pick::Stored(i) => stored[i],
        Pick::OtherKind(i) => Key {
            kind: Kind(stored[i].kind.0.wrapping_add(1)),
            ..stored[i]
        },
        Pick::OtherPubkey(i) => Key {
            pubkey: PubKey(flip(stored[i].pubkey.0)),
            ..stored[i]
        },
        Pick::OtherCreatedAt(i) => Key {
            created_at: stored[i].created_at + 1,
            ..stored[i]
        },
        Pick::OtherId(i) => Key {
            id: EventId(flip(stored[i].id.0)),
            ..stored[i]
        },
        Pick::Random(b) => Key {
            kind: Kind(1),
            pubkey: PubKey(b),
            created_at: 1_700_000_000,
            id: EventId(b),
        },
    }
}

// Property: over 200 random batches, `resolve` returns exactly the keys of the batch that `events FINAL` holds, each
// once with its first `insert_day`, also for keys with two unmerged rows and of any `created_at`, and a key that shares only
// some columns with a stored one is not found; each batch is one query, a batch over BATCH keys one query per BATCH. Every read runs as
// `collect`, the user of the role, so it passes with the grants of that user and no more. Source of truth:
// `events FINAL` (the version rule keeps the row with the earliest `insert_day` at one level), the query log, and the
// grants of migration 0001.
#[test]
fn key_read_equals_the_record() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let db = rt.block_on(TempDb::new());
    let truth: HashMap<Key, u16> = rt.block_on(async {
        stop_merges(&db).await;
        // 1,000 keys, one part a partition; 100 of them again in a second part, half with a later `insert_day` and half with
        // an earlier one. Each time has an event of every kind: one that stays when its month goes, and four that do not.
        // The kinds pass 255 and half of the `created_at` pass 2^32, so each byte of a key counts. The others are in 2017
        // to 2041, one of 25 at each edge of the months with no name: 2019-12-31 23:59:59 and the second after it,
        // 2039-12-31 23:59:59 and the second after it.
        for sql in [
            "INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) SELECT toUInt16(intDiv(number, 50) % 5 * 7001), \
             SHA256(toString(number % 37)), {AT}, SHA256(toString(number)), 'full', \
             20500 + number % 3 FROM numbers(1000)",
            "INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) SELECT toUInt16(intDiv(number, 50) % 5 * 7001), \
             SHA256(toString(number % 37)), {AT}, SHA256(toString(number)), 'full', \
             if(number < 50, 20510, 20400) FROM numbers(100)",
        ] {
            let sql = sql.replace("{AT}", AT);
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        let rows: Vec<(u16, String, u64, String, u16)> = db
            .clickhouse()
            .query("SELECT kind, hex(pubkey), created_at, hex(id), insert_day FROM events FINAL")
            .fetch_all()
            .await
            .unwrap();
        rows.into_iter()
            .map(|(kind, pubkey, created_at, id, insert_day)| {
                let key = Key {
                    kind: Kind(kind),
                    pubkey: PubKey(event_id(&pubkey).0),
                    created_at,
                    id: event_id(&id),
                };
                (key, insert_day)
            })
            .collect()
    });
    let (months, parts): (u64, u64) = rt.block_on(async {
        db.clickhouse()
            .query(
                "SELECT uniqExact(partition_id), max(n) FROM (SELECT partition_id, count() AS n FROM system.parts \
                 WHERE database = ? AND table = 'events' AND active GROUP BY partition_id)",
            )
            .bind(db.name())
            .fetch_one()
            .await
            .unwrap()
    });
    assert_eq!((truth.len(), parts), (STORED, 2), "two unmerged parts");
    assert!(months > 20, "{months} months");
    assert!(truth.values().any(|&insert_day| insert_day == 20400));
    let mut stored: Vec<Key> = truth.keys().copied().collect();
    stored.sort();
    let collect = rt.block_on(db.store_as("collect"));

    let batches = RefCell::new(0usize);
    let cases = std::env::var_os("PROPTEST_CASES").map_or(200, |_| Config::default().cases);
    let mut runner = TestRunner::new(Config {
        cases,
        ..Config::default()
    });
    runner
        .run(&prop::collection::vec(pick(), 0..300), |picks| {
            let keys: Vec<Key> = picks.iter().map(|p| key_of(&stored, p)).collect();
            let mut got = rt.block_on(resolve(&collect, &keys)).unwrap();
            got.sort_by_key(|f| f.key);
            let mut want: Vec<Found> = keys
                .iter()
                .collect::<HashSet<_>>()
                .into_iter()
                .filter_map(|k| {
                    truth.get(k).map(|&insert_day| Found {
                        key: *k,
                        insert_day,
                    })
                })
                .collect();
            want.sort_by_key(|f| f.key);
            prop_assert_eq!(got, want);
            *batches.borrow_mut() += usize::from(!keys.is_empty());
            Ok(())
        })
        .unwrap();
    let batches = batches.into_inner();
    assert_eq!(rt.block_on(key_reads(&db, batches)), batches);

    // One batch over BATCH: every stored key and random ones after it, in two reads.
    let mut keys = stored.clone();
    keys.extend((0u32..).take(BATCH + 1 - STORED).map(|n| {
        let mut b = [0u8; 32];
        b[..4].copy_from_slice(&n.to_le_bytes());
        key_of(&stored, &Pick::Random(b))
    }));
    let got = rt.block_on(resolve(&collect, &keys)).unwrap();
    assert_eq!(got.len(), STORED);
    assert!(got.iter().all(|f| truth.get(&f.key) == Some(&f.insert_day)));
    assert_eq!(rt.block_on(key_reads(&db, batches + 2)), batches + 2);
}

// Property: one old event among those of now costs the others nothing: the read of both together takes the granules of
// each alone, in one statement, and so does that of an event before 2020 and one from 2040. A thousand keys of as many
// months are one statement too. Source of truth: the granules that ClickHouse says it read for the keys of now alone and
// for the old ones alone, over months of parts with ten granules each.
#[tokio::test]
async fn an_old_event_costs_the_others_nothing() {
    const NOW: u64 = 1_796_083_200; // 2026-12-01
    const OLD: [u64; 3] = [1_561_939_200, 1_727_740_800, 2_208_988_800]; // 2019-07, 2024-10, 2040-01
    let db = TempDb::new().await;
    stop_merges(&db).await;
    for part in 0..3 {
        // `number` counts within a month: the keys of each part cover the whole order of the table.
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) \
             SELECT 1, SHA256(toString(number)), month + number, SHA256(concat(toString(month), toString(number))), \
             'full', 20000 FROM (SELECT number * 3 + {part} AS number FROM numbers(2560)) \
             ARRAY JOIN [{NOW}, {}] AS month",
            OLD.map(|at| at.to_string()).join(", ")
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let keys = async |month: u64, each: u64| -> Vec<Key> {
        let rows: Vec<(String, u64, String)> = db
            .clickhouse()
            .query(
                "SELECT hex(pubkey), created_at, hex(id) FROM events \
                 WHERE created_at >= ? AND created_at < ? + 10000 AND created_at % ? = 0",
            )
            .bind(month)
            .bind(month)
            .bind(each)
            .fetch_all()
            .await
            .unwrap();
        rows.into_iter()
            .map(|(pubkey, created_at, id)| Key {
                kind: Kind(1),
                pubkey: PubKey(event_id(&pubkey).0),
                created_at,
                id: event_id(&id),
            })
            .collect()
    };
    let now = keys(NOW, 50).await;
    let mut old = Vec::new();
    for month in OLD {
        old.extend(keys(month, 7_000).await);
    }
    assert!(
        now.len() > 100 && (3..=6).contains(&old.len()),
        "{}",
        old.len()
    );

    let collect = db.store_as("collect").await;
    let both = [now.clone(), old.clone()].concat();
    let mut later = vec![now[0]];
    later.extend((1..1_000).map(|n| Key {
        created_at: n * 2_629_800,
        ..now[0]
    }));
    for (asked, stored) in [
        (&now, now.len()),
        (&old, old.len()),
        (&both, both.len()),
        (&later, 1),
    ] {
        assert_eq!(resolve(&collect, asked).await.unwrap().len(), stored);
    }
    let marks: Vec<u64> = db
        .query_log(
            "SELECT ProfileEvents['SelectedMarks'] FROM system.query_log WHERE current_database = ? \
             AND type = 'QueryFinish' AND query_kind = 'Select' \
             AND startsWith(query, 'SELECT kind, pubkey, created_at, id, min(insert_day)') \
             ORDER BY event_time_microseconds",
            4,
        )
        .await;
    assert_eq!(marks.len(), 4, "a statement a read");
    assert_eq!(marks[2], marks[0] + marks[1], "{marks:?}");
}

// Property: a key read that the engine refuses is an error of the store with the code and name of the
// ClickHouse exception, never an empty answer, which would make every copy new. Source of truth: the exception
// ClickHouse gives for a table that does not exist (code 60, UNKNOWN_TABLE).
#[tokio::test]
async fn key_read_refused_is_an_error() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query("DROP TABLE events SYNC")
        .execute()
        .await
        .unwrap();
    let e = synthetic(1).remove(0);
    let err = resolve(db.store(), &[Key::of(&e)]).await.unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("Code: 60") && text.contains("UNKNOWN_TABLE"),
        "{text}"
    );
    assert_eq!(err.exit_code(), 1);
}

/// Writes the body of `e` at `level` with `insert_day` and no copy, as collect does with provenance `off`.
async fn store_body_only(db: &TempDb, e: &Event, level: &str, insert_day: u16) {
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT ?, unhex(?), ?, unhex(?), unhex(?), ?, ?, ?, ?, ?",
        )
        .bind(e.kind.0)
        .bind(hex::encode(e.pubkey.0))
        .bind(e.created_at)
        .bind(hex::encode(e.id.0))
        .bind(hex::encode(e.sig))
        .bind(&e.tags)
        .bind(&e.content)
        .bind(u32::try_from(e.content.len()).unwrap())
        .bind(level)
        .bind(insert_day)
        .execute()
        .await
        .unwrap();
}

/// The ways in which a stored body has no copy.
const NO_COPY: [&str; 4] = [
    "provenance off then all",
    "prune --provenance of its month",
    "import cut before its copies",
    "prune --import that kept it",
];

/// Writes what `case` leaves in the record beside a body of `e` with no copy.
async fn leave_no_copy(db: &TempDb, case: &str, e: &Event) {
    let month = "multiIf(c < 1577836800, 0, c >= 2208988800, 1, toYYYYMM(toDateTime(c, 'UTC')))";
    let sql = match case {
        "provenance off then all" => {
            "INSERT INTO config_log (at, config_hash, provenance, levels) \
             VALUES (now64(3) - 60, unhex(repeat('00', 32)), 'off', '{}'), (now64(3), unhex(repeat('01', 32)), 'all', '{}')"
                .to_owned()
        }
        "prune --provenance of its month" => format!(
            "INSERT INTO prune_log SELECT 1, now64(3), 'provenance', toJSONString([{month}]), ['copy_changes'], 'done', 3, \
             1, now64(3) FROM (SELECT toUInt64({}) AS c)",
            e.created_at
        ),
        "prune --import that kept it" => format!(
            "INSERT INTO prune_kept SELECT {month}, 20000, c, unhex('{}') FROM (SELECT toUInt64({}) AS c)",
            hex::encode(e.id.0),
            e.created_at
        ),
        _ => {
            let job = "INSERT INTO job (name, state) VALUES ('import:7', 'running')";
            db.postgres().batch_execute(job).await.unwrap();
            return;
        }
    };
    db.clickhouse().query(&sql).execute().await.unwrap();
}

// dedupe::stored_id_is_never_new. Property: a copy of an event whose body is stored writes no second body, also when the
// record holds no copy of it: after a time with provenance `off`, after `prune --provenance` of its month, with an
// import that was cut before its copies, and after a `prune --import` that kept it. In a record with none of these
// an id with no copy is new with no read of `events`, and an event with a copy is known by it. Source of truth:
// docs/spec/collect.md#dedupe-map ("Loose months"); the body rows with merges stopped, the copies and the query log
// of ClickHouse.
#[tokio::test]
async fn stored_id_is_never_new() {
    let events = synthetic(2);
    let (old, new) = (&events[0], &events[1]);
    for case in NO_COPY {
        let db = TempDb::new().await;
        stop_merges(&db).await;
        let relays = relays(&db, 1).await;
        store_body_only(&db, old, "full", 20_000).await;
        leave_no_copy(&db, case, old).await;
        let collect = db.store_as("collect").await;
        let mut w = db.writer().await;
        let mut map = Recent::default();
        let mut epoch = testkit::epoch(1);
        for (e, known) in [(old, true), (new, false)] {
            let a = admit_by(&map, e, relays[0], NOW_MS).unwrap();
            let seen = stage(&mut map, &collect, a, &mut epoch).await;
            assert_eq!(matches!(seen, Seen::Known { .. }), known, "{case}: {e:?}");
        }
        w.commit(&sealed(epoch)).await.unwrap();
        for e in [old, new] {
            assert_eq!(body_rows(&db, &e.id).await, 1, "{case}: {e:?}");
            assert_eq!(
                copy_relays(&db, &e.id).await,
                [relays[0].0],
                "{case}: {e:?}"
            );
        }
    }

    let db = TempDb::new().await;
    let relays = relays(&db, 1).await;
    let collect = db.store_as("collect").await;
    let mut epoch = testkit::epoch(1);
    let a = admit_by(&Recent::default(), old, relays[0], NOW_MS).unwrap();
    let seen = stage(&mut Recent::default(), &collect, a, &mut epoch).await;
    assert_eq!(seen, Seen::New);
    db.writer().await.commit(&sealed(epoch)).await.unwrap();
    let keys = [Key::of(old), Key::of(new)];
    let known = stored(&collect, Provenance::All, &keys).await.unwrap();
    assert_eq!(known, HashSet::from([old.id]));
    // One read after all these: every earlier one is in the log with it.
    let off = stored(&collect, Provenance::Off, &keys).await;
    assert_eq!(off.unwrap(), HashSet::from([old.id]));
    assert_eq!(key_reads(&db, 1).await, 1);
}

// Property: a live copy, which the chain alone judges, of an event whose body is stored with no copy is no new event:
// it writes no second body, and a richer one keeps the insert day of the stored row. So in each loose month, and in an
// epoch with provenance `off`, which has no copy to ask. Source of truth: docs/spec/collect.md#dedupe-map ("Loose
// months"), and the body rows with merges stopped.
#[tokio::test]
async fn a_live_copy_of_a_body_with_no_copy_is_no_new_event() {
    const OFF: &str = "provenance off";
    let events = synthetic(3);
    let today = u16::try_from(SEAL_MS / 86_400_000).unwrap();
    for case in NO_COPY.into_iter().chain([OFF]) {
        let db = TempDb::new().await;
        stop_merges(&db).await;
        let relay = relays(&db, 1).await[0];
        store_body_only(&db, &events[0], "full", 20_000).await;
        store_body_only(&db, &events[1], "lean", 20_000).await;
        let mut epoch = testkit::epoch(1);
        if case == OFF {
            testkit::provenance_off(&mut epoch);
        } else {
            leave_no_copy(&db, case, &events[0]).await;
        }
        for e in &events {
            let a = admit_by(&Recent::default(), e, relay, NOW_MS).unwrap();
            epoch.push(a, Seen::Unsure);
        }
        let ack = db.writer().await.commit(&sealed(epoch)).await.unwrap();
        let unsure = (ack.unsure.asked, ack.unsure.known, ack.unsure.repeated);
        assert_eq!(unsure, (3, 1, 1), "{case}");
        for (e, rows) in events.iter().zip([
            vec![("full", 20_000)],
            vec![("full", 20_000), ("lean", 20_000)],
            vec![("full", today)],
        ]) {
            let stored: Vec<(String, u16)> = db
                .clickhouse()
                .query(
                    "SELECT toString(level) AS l, insert_day FROM events WHERE id = unhex(?) ORDER BY l",
                )
                .bind(hex::encode(e.id.0))
                .fetch_all()
                .await
                .unwrap();
            let stored: Vec<_> = stored
                .iter()
                .map(|(l, insert_day)| (l.as_str(), *insert_day))
                .collect();
            assert_eq!(stored, rows, "{case}");
        }
    }
}

// Property: the known read names exactly the ids whose copy is at the second of the key, each once, whatever the
// relay, the method and the number of its rows; another id of a second that has some is not known. The read of a need
// list names the ids with a copy, with their second and kind; one with a row in `ids` alone, as after a prune
// of its month, is not known, but with provenance `off`, where that locator says it. Nothing asked reads nothing. Source
// of truth: SQL on `copy_changes` and `ids`.
#[tokio::test]
async fn known_read_equals_the_record() {
    const FROM: u64 = 1_796_688_000;
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    for table in ["copy_changes", "ids"] {
        let stop = format!("SYSTEM STOP MERGES {table}");
        ch.query(&stop).execute().await.unwrap();
    }
    // 400 ids over 100 s; the first 100 in two parts, from another relay by another method.
    for (relay, method, n) in [(1, "req", 400), (2, "live", 100)] {
        ch.query(&format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, with_auth, first, kind) \
             SELECT {FROM} + number % 100, SHA256(toString(number)), {relay}, '{method}', false, (20796, now64(3), ''), \
             number % 7 FROM numbers({n})"
        ))
        .execute()
        .await
        .unwrap();
        ch.query(&format!(
            "INSERT INTO ids SELECT substring(SHA256(toString(number)), 1, 8), {FROM} + number % 100, number % 7, \
             'abcd' FROM numbers({n})"
        ))
        .execute()
        .await
        .unwrap();
    }
    let rows: Vec<(String, u64, u16)> = ch
        .query("SELECT hex(id), any(created_at), any(kind) FROM copy_changes GROUP BY id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rows.len(), 400);
    let collect = db.store_as("collect").await;
    let mut keys = Vec::new();
    let mut want = HashSet::new();
    for (n, (id, at, kind)) in rows.iter().enumerate() {
        let key = Key {
            kind: Kind(*kind),
            pubkey: PubKey([0; 32]),
            created_at: *at,
            id: event_id(id),
        };
        if n % 3 == 0 {
            keys.push(Key {
                id: EventId(key.id.0.map(|b| b ^ 1)),
                ..key
            });
        } else {
            want.insert(key.id);
            keys.push(key);
        }
    }
    keys.push(keys[1]);
    let got = stored(&collect, Provenance::All, &keys).await;
    assert_eq!(got.unwrap(), want);
    let nothing = stored(&collect, Provenance::All, &[]).await;
    assert!(nothing.unwrap().is_empty());

    let mut ids: Vec<EventId> = rows.iter().map(|(id, ..)| event_id(id)).collect();
    ids.push(EventId([9; 32]));
    let pruned = EventId([8; 32]);
    ids.push(pruned);
    let row = format!("INSERT INTO ids VALUES (unhex(repeat('08', 8)), {FROM}, 1, 'abcd')");
    ch.query(&row).execute().await.unwrap();
    for provenance in [Provenance::All, Provenance::Off] {
        let window = Window::EMPTY;
        let got = known_ids(&collect, provenance, window, &ids).await.unwrap();
        let mut got: Vec<(EventId, u64, u16)> = got
            .iter()
            .map(|k| (k.id(), k.created_at(), k.kind().0))
            .collect();
        got.sort_unstable();
        let mut want: Vec<(EventId, u64, u16)> = rows
            .iter()
            .map(|(id, at, kind)| (event_id(id), *at, *kind))
            .collect();
        want.extend((provenance == Provenance::Off).then_some((pruned, FROM, 1)));
        want.sort_unstable();
        assert_eq!(got, want, "{provenance:?}");
        let none = known_ids(&collect, provenance, window, &[]).await;
        assert!(none.unwrap().is_empty());
    }
}

// Property: an event of a crowded second costs the other keys of a read nothing: the read of both together takes the
// granules of each alone. Source of truth: the granules that ClickHouse says it read, over a second with 200,000 copies
// (98 granules) and an hour with one a second.
#[tokio::test]
async fn a_crowded_second_costs_the_others_nothing() {
    const CROWDED: u64 = 1_794_744_000; // 2026-11-15
    const NOW: u64 = 1_796_083_200; // 2026-12-01
    let db = TempDb::new().await;
    for (rows, at) in [(200_000, "0"), (3_600, "number")] {
        let from = if at == "0" { CROWDED } else { NOW };
        let sql = format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, with_auth, first, kind) \
             SELECT {from} + {at}, SHA256(toString({from} + number)), 1, 'live', false, (20796, now64(3), ''), 1 \
             FROM numbers({rows})"
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let keys = async |of: &str| -> Vec<Key> {
        pairs(
            &db,
            &format!("SELECT created_at, hex(id) FROM copy_changes WHERE {of}"),
        )
        .await
        .into_iter()
        .map(|(created_at, id)| Key {
            kind: Kind(1),
            pubkey: PubKey([1; 32]),
            created_at,
            id,
        })
        .collect()
    };
    let now = keys(&format!("created_at >= {NOW} AND created_at % 4 = 0")).await;
    let crowded = keys(&format!(
        "id = SHA256(toString({CROWDED} + 77777)) AND created_at = {CROWDED}"
    ))
    .await;
    assert_eq!((now.len(), crowded.len()), (900, 1));
    let collect = db.store_as("collect").await;
    for asked in [&now, &crowded, &[now.clone(), crowded.clone()].concat()] {
        let known = stored(&collect, Provenance::All, asked).await.unwrap();
        assert_eq!(known.len(), asked.len());
    }
    let marks: Vec<u64> = db
        .query_log(
            "SELECT ProfileEvents['SelectedMarks'] FROM system.query_log WHERE current_database = ? \
             AND type = 'QueryFinish' AND query_kind = 'Select' \
             AND startsWith(query, 'SELECT created_at, id, any(kind) AS kind FROM copy_changes') \
             ORDER BY event_time_microseconds",
            3,
        )
        .await;
    assert_eq!(marks.len(), 3);
    assert_eq!(marks[2], marks[0] + marks[1], "{marks:?}");
}

/// The rows that each read of `copy_changes` for a need list took, in order: whether it was by the seconds of the piece, and
/// how many. `n` reads must have run.
async fn list_reads(db: &TempDb, n: usize) -> Vec<(bool, u64)> {
    db.query_log(
        "SELECT query LIKE '%created_at >= %', read_rows FROM system.query_log WHERE current_database = ? \
         AND type = 'QueryFinish' AND query_kind = 'Select' \
         AND startsWith(query, 'SELECT created_at, id, any(kind) AS kind FROM copy_changes') \
         ORDER BY event_time_microseconds",
        n,
    )
    .await
}

// Property: the read of a need list costs the cheaper of its ids and the stretch of its piece. Eight ids of a piece of an
// hour are read in that hour; of a piece of a month, or of one second with 300,000 rows, by the ids, which read some
// marks and not the stretch. The seven that the record lacks are not known, so they are asked of the relay. Source of truth: the
// rows that ClickHouse says it read, against the rows of the month and of the second.
#[tokio::test]
async fn a_need_list_reads_the_shorter_way() {
    // 2026-11, 1,000,000 ids over the whole month; then 300,000 of the second after it.
    const FROM: u64 = 1_793_491_200;
    const MONTH: u64 = 30 * 86_400;
    let db = TempDb::new().await;
    for (table, row) in [
        (
            "copy_changes (created_at, id, relay_url_id, method, with_auth, first, kind)",
            "at, SHA256(toString(number)), 1, 'live', false, (20796, now64(3), ''), 1",
        ),
        // The last id of the month has no row.
        (
            "ids",
            "substring(SHA256(toString(number)), 1, 8), at, 1, 'abcd'",
        ),
    ] {
        let sql = format!(
            "INSERT INTO {table} SELECT {row} \
             FROM (SELECT number, {FROM} + least(number, 1000000) * {MONTH} DIV 1000000 AS at FROM numbers(1300000)) \
             WHERE number != 999999"
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let ids: Vec<String> = db
        .clickhouse()
        .query("SELECT hex(SHA256(toString(arrayJoin([500000, 999999, 1100000]))))")
        .fetch_all()
        .await
        .unwrap();
    let ids: Vec<EventId> = ids.iter().map(|id| event_id(id)).collect();
    let (middle, crowded) = (ids[0], ids[2]);
    let lacks: Vec<EventId> = (1..=6).map(|n| EventId([n; 32])).chain([ids[1]]).collect();
    let collect = db.store_as("collect").await;
    let half = FROM + MONTH / 2;
    for (from, to, id) in [
        (half - 1_800, half + 1_800, middle),
        (FROM, FROM + MONTH, middle),
        (FROM + MONTH, FROM + MONTH + 1, crowded),
    ] {
        let window = Window {
            t_from: from,
            t_to: to,
        };
        let got = known_ids(
            &collect,
            Provenance::All,
            window,
            &[&[id], &lacks[..]].concat(),
        )
        .await;
        let got: Vec<EventId> = got.unwrap().iter().map(|k| k.id()).collect();
        assert_eq!(got, [id], "{window:?}");
    }
    let reads = list_reads(&db, 3).await;
    assert_eq!(
        reads.iter().map(|(by, _)| *by).collect::<Vec<_>>(),
        [true, false, false]
    );
    assert!(reads.iter().all(|(_, rows)| *rows < 20_000), "{reads:?}");
}

// Property: a need list has one answer whatever its piece, so whichever way it is read: each id with a copy, of any
// relay, also one whose event is of a second outside of the piece, which is then not asked again in each session; none of
// a pruned event, whose row in the locator stays, nor one that shares its first 8 bytes with a stored one. An id in the
// piece that the locator lacks is known too. Random windows over a random record of two months, with a list of more ids
// than one statement. Source of truth: the rows written here.
#[tokio::test]
async fn a_need_list_has_one_answer_for_every_piece() {
    const FROM: u64 = 1_793_491_200;
    const SPAN: u64 = 61 * 86_400;
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    // 100,000 events in 3 parts, each seen on up to three relays; every seventh was pruned, every fifth is of a kind that
    // the locator has in a partition of its own. The lists name the first 3,000.
    let events = format!(
        "SELECT number, SHA256(toString(number)) AS id, {FROM} + cityHash64(number) % {SPAN} AS at, \
         if(number % 5 = 0, 4, 1) AS kind FROM numbers(100000)"
    );
    for part in 0..3 {
        for sql in [
            format!(
                "INSERT INTO ids SELECT substring(id, 1, 8), at, kind, 'abcd' FROM ({events}) WHERE number % 3 = {part}"
            ),
            format!(
                "INSERT INTO copy_changes (created_at, id, relay_url_id, method, with_auth, first, kind) \
                 SELECT at, id, relay_url_id, 'req', false, (20796, now64(3), ''), kind FROM ({events}) \
                 ARRAY JOIN range(1, 2 + number % 3) AS relay_url_id WHERE number % 7 != 0 AND (number + relay_url_id) % 3 = {part}"
            ),
        ] {
            ch.query(&sql).execute().await.unwrap();
        }
    }
    let rows: Vec<(u64, String, u64, u16)> = ch
        .query(&format!(
            "SELECT number, hex(id), at, toUInt16(kind) FROM ({events}) WHERE number < 3000 ORDER BY number"
        ))
        .fetch_all()
        .await
        .unwrap();
    let truth: HashMap<EventId, (u64, u16)> = rows
        .iter()
        .filter(|(n, ..)| n % 7 != 0)
        .map(|(_, id, at, kind)| (event_id(id), (*at, *kind)))
        .collect();
    let collect = db.store_as("collect").await;
    let ask = async |window: Window, ids: &[EventId]| {
        let known = known_ids(&collect, Provenance::All, window, ids).await;
        let mut known: Vec<_> = known
            .unwrap()
            .iter()
            .map(|k| (k.id(), (k.created_at(), k.kind().0)))
            .collect();
        known.sort_unstable();
        known
    };
    let mut seed = 0x3023_u64;
    let mut draw = |n: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % n
    };
    for round in 0..60_u64 {
        let t_from = FROM + draw(SPAN);
        let t_to = match round {
            // An empty period, one second, all, and an end before the start.
            0 => t_from,
            1 => t_from + 1,
            2 => u64::MAX,
            3 => t_from - 1,
            _ => t_from + draw([3_600, 86_400, SPAN][usize::try_from(round % 3).unwrap()]) + 1,
        };
        let window = Window { t_from, t_to };
        let mut ids: Vec<EventId> = (0..[1, 3, 40][usize::try_from(draw(3)).unwrap()])
            .map(|_| event_id(&rows[usize::try_from(draw(3_000)).unwrap()].1))
            .collect();
        ids.extend(
            rows.iter()
                .filter(|(_, _, at, _)| window.contains(*at) && round % 2 == 0)
                .take(50)
                .map(|(_, id, ..)| event_id(id)),
        );
        let mut near = ids[0];
        near.0[31] ^= 1;
        ids.push(near);
        if round == 4 {
            ids.extend((0..u32::try_from(BATCH).unwrap()).map(|n| {
                let mut id = [7; 32];
                id[..4].copy_from_slice(&n.to_le_bytes());
                EventId(id)
            }));
        }
        ids.sort_unstable();
        ids.dedup();
        let want: Vec<_> = ids
            .iter()
            .filter_map(|id| truth.get(id).map(|of| (*id, *of)))
            .collect();
        assert_eq!(ask(window, &ids).await, want, "{window:?}");
    }
    let reads = list_reads(&db, 30).await;
    let by_period = reads.iter().filter(|r| r.0).count();
    assert!(
        by_period >= 10 && reads.len() - by_period >= 10,
        "{by_period} of {} reads by the period",
        reads.len()
    );

    // Two events that the locator lacks, one of them outside of the piece.
    ch.query("TRUNCATE TABLE ids").execute().await.unwrap();
    let (_, id, at, kind) = &rows[1];
    let window = Window {
        t_from: *at,
        t_to: at + 1,
    };
    let ids = [event_id(id), event_id(&rows[2].1)];
    assert_eq!(ask(window, &ids).await, [(ids[0], (*at, *kind))]);
}

// Property: the read of a need list of a piece of many months costs its ids, not the piece, also where every month has a
// part of its own: an id is in one month alone. Source of truth: the rows that ClickHouse says it read, against those of
// the piece.
#[tokio::test]
async fn a_need_list_reads_no_range_of_many_months() {
    // 16 months from 2025-08, 12,500 ids in each.
    const FROM: u64 = 1_754_006_400;
    let db = TempDb::new().await;
    let at =
        "toUInt64(toUnixTimestamp(addMonths(toDateTime(1754006400, 'UTC'), number % 16)) + number)";
    for (table, row) in [
        (
            "copy_changes (created_at, id, relay_url_id, method, with_auth, first, kind)",
            "SHA256(toString(number)), 1, 'req', false, (20796, now64(3), ''), 1",
        ),
        (
            "ids (created_at, id8, kind, pk4)",
            "substring(SHA256(toString(number)), 1, 8), 1, 'abcd'",
        ),
    ] {
        let sql = format!("INSERT INTO {table} SELECT {at}, {row} FROM numbers(200000)");
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let ids: Vec<String> = db
        .clickhouse()
        .query("SELECT hex(SHA256(toString(number))) FROM numbers(8)")
        .fetch_all()
        .await
        .unwrap();
    let mut ids: Vec<EventId> = ids.iter().map(|id| event_id(id)).collect();
    let window = Window {
        t_from: FROM,
        t_to: FROM + 487 * 86_400,
    };
    let collect = db.store_as("collect").await;
    let got = known_ids(&collect, Provenance::All, window, &ids).await;
    let mut got: Vec<EventId> = got.unwrap().iter().map(|k| k.id()).collect();
    got.sort_unstable();
    ids.sort_unstable();
    assert_eq!(got, ids);
    let reads = list_reads(&db, 1).await;
    assert!(
        reads.iter().all(|(by, rows)| !by && *rows < 60_000),
        "{reads:?} rows of 200,000"
    );
}

async fn pairs(db: &TempDb, sql: &str) -> Vec<(u64, EventId)> {
    let rows: Vec<(u64, String)> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    rows.into_iter().map(|(c, id)| (c, event_id(&id))).collect()
}

// Property: a copy of an id in the map writes one copy and no `events` row, with no known read, and
// the map gives the `KnownId` of the stored body. Source of truth: the body rows, the copies and the query log of
// ClickHouse.
#[tokio::test]
async fn known_id_writes_a_copy_only() {
    let db = TempDb::new().await;
    stop_merges(&db).await;
    let relays = relays(&db, 2).await;
    let e = synthetic(1).remove(0);
    let mut map = Recent::default();
    let by = db.store();
    let mut w = db.writer().await;

    let mut epoch = testkit::epoch(1);
    let a = admit_by(&map, &e, relays[0], NOW_MS).unwrap();
    assert_eq!(stage(&mut map, by, a, &mut epoch).await, Seen::New);
    w.commit(&sealed(epoch)).await.unwrap();
    // The id was not in the map: one known read found no copy.
    assert_eq!(known_reads(&db, 1).await, 1);
    let bodies: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();

    let mut epoch = testkit::epoch(2);
    let copy = admit_by(&map, &e, relays[1], NOW_MS + 5).unwrap();
    assert!(matches!(
        stage(&mut map, by, copy, &mut epoch).await,
        Seen::Known { .. }
    ));
    w.commit(&sealed(epoch)).await.unwrap();

    let after: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!((bodies, after), (1, 1));
    assert_eq!(known_reads(&db, 1).await, 1);
    assert_eq!(
        copy_relays(&db, &e.id).await,
        vec![relays[0].0, relays[1].0]
    );
    let known = map.known_id(&e.id).unwrap();
    assert_eq!(
        (known.id(), known.created_at(), known.kind()),
        (e.id, e.created_at, e.kind)
    );
}

/// A copy of `e` that `relay` served while its kind is at `skip`, as collect handles it: `admit` counts it as
/// skipped before any check, and the parsed event goes to `Recent::skip`.
fn skip_copy(map: &mut Recent, e: &Event, relay: RelayId, recv_ms: i64) -> bool {
    static SKIP: OnceLock<KindPolicy> = OnceLock::new();
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        method: Method::Live,
        access: Access::Anon,
        raw: raw.clone().into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    let policy = SKIP.get_or_init(|| KindPolicy::all(Level::Skip));
    assert!(matches!(
        admit(&r, policy, 1 << 20, |_| None),
        Err(Reject::Skipped { .. })
    ));
    map.skip(&parse(&raw).unwrap().event)
}

/// What the NIP-77 need split sees of `id`: (present, so not fetched; citable as announced).
fn need(map: &Recent, id: &EventId) -> (bool, bool) {
    let known = map.known_id(id).is_some();
    (known || map.skipped(id), known)
}

// Property: an id entered as skipped is present for the NIP-77 need split and is no `KnownId`, and its next copy at a
// kept level is new; a known id stays known after a skipped copy. Hostile: a copy whose id is not that of its content
// enters nothing, so no relay hides an event under a skipped kind. Source of truth: docs/spec/collect.md#dedupe-map
// ("Kinds at `skip`"); the events are signed here.
#[test]
fn skipped_id_is_present_and_not_known() {
    let events = synthetic(3);
    let mut map = Recent::default();
    assert!(skip_copy(&mut map, &events[0], RelayId(1), NOW_MS));
    assert!(skip_copy(&mut map, &events[0], RelayId(2), NOW_MS));
    assert_eq!(map.lookup(&events[0].id), Seen::Unsure);
    assert_eq!(need(&map, &events[0].id), (true, false));

    let mut forged = events[1].clone();
    forged.kind = Kind(if forged.kind.0 == 7 { 1 } else { 7 });
    assert_ne!(forged.computed_id(), forged.id);
    assert!(!skip_copy(&mut map, &forged, RelayId(1), NOW_MS));
    assert_eq!(need(&map, &events[1].id), (false, false));

    let kept = admit_by(&map, &events[2], RelayId(1), NOW_MS).unwrap();
    assert_eq!(map.enter(&kept, 1), Seen::New);
    assert!(skip_copy(&mut map, &events[2], RelayId(2), NOW_MS));
    assert_eq!(need(&map, &events[2].id), (true, true));
    // The level of its kind changed: the copy gets the full check.
    let kept = admit_by(&map, &events[0], RelayId(1), NOW_MS).unwrap();
    assert_eq!(kept.check(), Check::Full);
    assert_eq!(map.enter(&kept, 1), Seen::New);
    assert_eq!(need(&map, &events[0].id), (true, true));
}

// dedupe::a_smaller_map_keeps_what_waits. Property: a map that gets smaller loses no id at that moment: its young half is
// full sooner, and the halves leave by the rule of any map, never before the rows of their ids are acknowledged. An empty
// map has its new size at once; one with ids gets a larger half when it turns. Source of truth:
// docs/spec/flow.md#sizes-follow and docs/spec/collect.md#dedupe-map; ten ids a half, then three, by hand.
#[test]
fn a_smaller_map_keeps_what_waits() {
    let events = synthetic(30);
    let mut map = Recent::new(1_000 * 2 * 64);
    map.resize(10 * 2 * 64);
    let enter = |map: &mut Recent, range: std::ops::Range<usize>, tag: u64| {
        for e in &events[range] {
            let a = admit_by(map, e, RelayId(1), NOW_MS).unwrap();
            assert_eq!(map.enter(&a, tag), Seen::New);
        }
    };
    let known = |map: &Recent| -> Vec<usize> {
        let held = |i: &usize| matches!(map.lookup(&events[*i].id), Seen::Known { .. });
        (0..events.len()).filter(held).collect()
    };
    enter(&mut map, 0..10, 1);
    assert!(map.turn(None).is_some(), "the young half has its new size");
    enter(&mut map, 10..15, 2);
    map.resize(3 * 2 * 64);
    assert_eq!(known(&map), (0..15).collect::<Vec<_>>());
    assert!(map.turn(Some(1)).is_none(), "a row of tag 1 waits");
    assert!(map.turn(Some(2)).is_some());
    assert_eq!(known(&map), (10..15).collect::<Vec<_>>());
    enter(&mut map, 15..18, 3);
    assert!(map.turn(Some(2)).is_none(), "a row of tag 2 waits");
    assert!(map.turn(None).is_some());
    assert_eq!(map.len(), 3);
    map.resize(5 * 2 * 64);
    enter(&mut map, 18..21, 4);
    assert!(map.turn(None).is_some(), "a larger half is the next one");
    enter(&mut map, 21..25, 5);
    assert!(map.turn(None).is_none(), "the larger half has room");
    enter(&mut map, 25..26, 5);
    assert!(map.turn(None).is_some());
}

// dedupe::open_epoch_id_stays. Property: a half of the map leaves only when the other one is full, and never before the
// rows of its ids are acknowledged; an id that came again stays, with its fingerprint; what left is unsure, never new.
// Source of truth: docs/spec/collect.md#dedupe-map ("The two halves"); a map of five ids a half.
#[test]
fn open_epoch_id_stays() {
    let events = synthetic(40);
    let mut map = Recent::new(5 * 2 * 64);
    let enter = |map: &mut Recent, range: std::ops::Range<usize>, tag: u64| {
        for e in &events[range] {
            let a = admit_by(map, e, RelayId(1), NOW_MS).unwrap();
            assert_eq!(map.enter(&a, tag), Seen::New);
        }
    };
    let known = |map: &Recent| -> Vec<usize> {
        let held = |i: &usize| matches!(map.lookup(&events[*i].id), Seen::Known { .. });
        (0..events.len()).filter(held).collect()
    };
    enter(&mut map, 0..4, 1);
    assert!(map.turn(None).is_none(), "the young half has room");
    enter(&mut map, 4..5, 1);
    assert!(map.turn(Some(1)).is_some(), "the old half is empty");
    enter(&mut map, 5..12, 2);
    for open in [0, 1] {
        assert!(map.turn(Some(open)).is_none(), "a row of tag 1 waits");
    }
    assert_eq!(known(&map), (0..12).collect::<Vec<_>>());
    // Event 3 comes again, by its fingerprint.
    let again = admit_by(&map, &events[3], RelayId(2), NOW_MS).unwrap();
    assert_eq!(again.check(), Check::Fingerprint);
    assert!(matches!(map.enter(&again, 2), Seen::Known { .. }));
    assert!(map.turn(Some(2)).is_some());
    let left: Vec<usize> = [3].into_iter().chain(5..12).collect();
    assert_eq!(known(&map), left);
    assert_eq!(map.lookup(&events[0].id), Seen::Unsure);
    enter(&mut map, 12..17, 3);
    assert!(map.turn(Some(2)).is_none(), "a row of tag 2 waits");
    assert!(map.turn(None).is_some());
    assert_eq!(known(&map), (12..17).collect::<Vec<_>>());
}
