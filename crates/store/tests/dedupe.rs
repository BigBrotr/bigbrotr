//! The dedupe map, its window loads and its fallback read on the engines of compose.yaml
//! (docs/spec/collect.md#dedupe-map). The checks are SQL written here from the rules of docs/spec/data.md, never read
//! from the map.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use bigbrotr_core::url::canonical;

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::verify::{Admitted, Check, Reject, admit};
use bigbrotr_core::{
    Event, EventId, Kind, KindPolicy, Level, Method, PubKey, Received, RelayId, SessionId, parse,
};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::Store;
use bigbrotr_store::dedupe::fallback::{BATCH, Found, Key, resolve};
use bigbrotr_store::dedupe::{Map, RelayIds, Seen, Window, relay_ids};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Epoch;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};

/// The receive time of the copies, 2026-12-09 22:26:40 UTC.
const NOW_MS: i64 = 1_796_860_000_000;
/// The seal of every epoch: the last 100 ms of that day, and its W 5 min before.
const SEAL_MS: i64 = 1_796_860_799_900;
const W_MS: i64 = SEAL_MS - 300_000;
const HOUR_MS: i64 = 3_600_000;

fn policy() -> &'static KindPolicy {
    static POLICY: OnceLock<KindPolicy> = OnceLock::new();
    POLICY.get_or_init(|| KindPolicy::all(Level::Full))
}

/// The copy of `e` that `relay` served, through `admit` with the fingerprint of the map as its closure.
fn admit_by(map: &Map, e: &Event, relay: RelayId, recv_ms: i64) -> Result<Admitted, Reject> {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        raw: raw.into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&r, policy(), 1 << 20, |id| match map.lookup(id) {
        Seen::Known { sig8 } => sig8,
        Seen::New | Seen::Unsure => None,
    })
}

/// The admission stage of collect for one copy, on the store side of docs/spec/collect.md#dedupe-map: a known id
/// enters at once; an unknown one goes to the fallback read, then is a stray when `events` holds its key and new
/// when it does not. The copy goes into the epoch with the answer.
async fn stage(map: &mut Map, store: &Store, a: Admitted, epoch: &mut Epoch) -> Seen {
    let seen = match map.lookup(&a.event().id) {
        Seen::Unsure => {
            let found = resolve(store, &[Key::of(a.event())]).await.unwrap();
            if found.is_empty() {
                map.enter(&a, epoch.number(), bigbrotr_store::dedupe::Hold::Arrival)
            } else {
                map.stray(&a, NOW_MS)
            }
        }
        Seen::New | Seen::Known { .. } => {
            map.enter(&a, epoch.number(), bigbrotr_store::dedupe::Hold::Arrival)
        }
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

/// The relays with a sighting of `id`.
async fn sighting_relays(db: &TempDb, id: &EventId) -> Vec<u32> {
    db.clickhouse()
        .query("SELECT DISTINCT relay FROM sightings WHERE id = unhex(?) ORDER BY relay")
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

/// The fallback reads that ClickHouse ran in this database, once there are at least `n`, the reads the test knows
/// must have run (`TempDb::query_log`).
async fn fallback_reads(db: &TempDb, n: usize) -> usize {
    let reads: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query_kind = 'Select' AND startsWith(query, 'SELECT kind, pubkey, created_at, id, min(ins)')",
            n,
        )
        .await;
    reads.len()
}

// Property: a first copy with a false signature leaves nothing in the map, so the real event that arrives after it
// is new and its body is written; once the real one is in, a copy with a false signature still fails and a copy with
// the real signature passes by its fingerprint as a sighting only. Source of truth: the signature of the signed
// event, and the body rows and sightings that ClickHouse holds.
#[tokio::test]
async fn false_first_copy_cannot_hide_the_real_one() {
    let db = TempDb::new().await;
    stop_merges(&db).await;
    let relays = relays(&db, 3).await;
    let e = synthetic(1).remove(0);
    // The id does not cover the signature: the forged copy has the id of the real event.
    let mut forged = e.clone();
    forged.sig[7] ^= 0x40;
    let mut map = Map::new();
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
    map.confirm(1);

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
        sighting_relays(&db, &e.id).await,
        vec![relays[1].0, relays[2].0]
    );
}

// Property: the ids that entered with an epoch leave the map when that epoch fails, so the next copy of each is new
// and brings the body that the failed epoch did not write; the ids of a confirmed epoch, and an id known before,
// stay. Source of truth: the body rows of ClickHouse after the engine refused the failed epoch.
#[tokio::test]
async fn failed_epoch_removes_its_ids() {
    let db = TempDb::new().await;
    stop_merges(&db).await;
    let relays = relays(&db, 2).await;
    let events = synthetic(20);
    let (first, second) = events.split_at(10);
    let mut map = Map::new();
    let mut w = db.writer().await;

    let mut epoch = testkit::epoch(1);
    for e in first {
        let a = admit_by(&map, e, relays[0], NOW_MS).unwrap();
        assert_eq!(stage(&mut map, db.store(), a, &mut epoch).await, Seen::New);
    }
    w.commit(&sealed(epoch)).await.unwrap();
    map.confirm(1);

    let mut epoch = testkit::epoch(2);
    for e in second {
        let a = admit_by(&map, e, relays[0], NOW_MS).unwrap();
        assert_eq!(stage(&mut map, db.store(), a, &mut epoch).await, Seen::New);
    }
    let known = admit_by(&map, &first[0], relays[1], NOW_MS).unwrap();
    stage(&mut map, db.store(), known, &mut epoch).await;
    db.revoke_insert("events").await;
    assert!(w.commit(&sealed(epoch)).await.is_err());
    map.drop_epoch(2);
    db.grant_insert("events").await;
    // A confirmed epoch has no ids to drop.
    map.drop_epoch(1);

    for e in first {
        assert!(matches!(map.lookup(&e.id), Seen::Known { .. }), "{e:?}");
    }
    let mut epoch = testkit::epoch(3);
    for e in second {
        assert_eq!(map.lookup(&e.id), Seen::Unsure);
        let a = admit_by(&map, e, relays[1], NOW_MS + 1).unwrap();
        assert_eq!(stage(&mut map, db.store(), a, &mut epoch).await, Seen::New);
    }
    w.commit(&sealed(epoch)).await.unwrap();
    for e in &events {
        assert_eq!(body_rows(&db, &e.id).await, 1, "{e:?}");
    }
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
// once with its first `ins`, also for keys with two unmerged rows, and a key that shares only some columns with a
// stored one is not found; each batch is one query, a batch over BATCH keys one query per BATCH. Every read runs as
// `collect`, the user of the role, so it passes with the grants of that user and no more. Source of truth:
// `events FINAL` (the version rule keeps the row with the earliest `ins` at one level), the query log, and the
// grants of migration 0001.
#[test]
fn unsure_falls_back_to_one_batched_read() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let db = rt.block_on(TempDb::new());
    let truth: HashMap<Key, u16> = rt.block_on(async {
        stop_merges(&db).await;
        // 1,000 keys in one part; 100 of them again in a second part, half with a later `ins` and half with an
        // earlier one. The kinds pass 255 and every `created_at` passes 2^32, so each byte of a key counts.
        for sql in [
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) SELECT toUInt16(number % 5 * 7001), \
             SHA256(toString(number % 37)), 18000000000000000000 + number % 50, SHA256(toString(number)), 'full', \
             20500 + number % 3 FROM numbers(1000)",
            "INSERT INTO events (kind, pubkey, created_at, id, level, ins) SELECT toUInt16(number % 5 * 7001), \
             SHA256(toString(number % 37)), 18000000000000000000 + number % 50, SHA256(toString(number)), 'full', \
             if(number < 50, 20510, 20400) FROM numbers(100)",
        ] {
            db.clickhouse().query(sql).execute().await.unwrap();
        }
        let rows: Vec<(u16, String, u64, String, u16)> = db
            .clickhouse()
            .query("SELECT kind, hex(pubkey), created_at, hex(id), ins FROM events FINAL")
            .fetch_all()
            .await
            .unwrap();
        rows.into_iter()
            .map(|(kind, pubkey, created_at, id, ins)| {
                let key = Key {
                    kind: Kind(kind),
                    pubkey: PubKey(event_id(&pubkey).0),
                    created_at,
                    id: event_id(&id),
                };
                (key, ins)
            })
            .collect()
    });
    let parts: u64 = rt.block_on(async {
        db.clickhouse()
            .query("SELECT count() FROM system.parts WHERE database = ? AND table = 'events' AND active")
            .bind(db.name())
            .fetch_one()
            .await
            .unwrap()
    });
    assert_eq!((truth.len(), parts), (STORED, 2), "two unmerged parts");
    assert!(truth.values().any(|&ins| ins == 20400));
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
                .filter_map(|k| truth.get(k).map(|&ins| Found { key: *k, ins }))
                .collect();
            want.sort_by_key(|f| f.key);
            prop_assert_eq!(got, want);
            *batches.borrow_mut() += usize::from(!keys.is_empty());
            Ok(())
        })
        .unwrap();
    let batches = batches.into_inner();
    assert_eq!(rt.block_on(fallback_reads(&db, batches)), batches);

    // One batch over BATCH: every stored key and random ones after it, in two reads.
    let mut keys = stored.clone();
    keys.extend((0u32..).take(BATCH + 1 - STORED).map(|n| {
        let mut b = [0u8; 32];
        b[..4].copy_from_slice(&n.to_le_bytes());
        key_of(&stored, &Pick::Random(b))
    }));
    let got = rt.block_on(resolve(&collect, &keys)).unwrap();
    assert_eq!(got.len(), STORED);
    assert!(got.iter().all(|f| truth.get(&f.key) == Some(&f.ins)));
    assert_eq!(rt.block_on(fallback_reads(&db, batches + 2)), batches + 2);
}

// Property: a fallback read that the engine refuses is an error of the store with the code and name of the
// ClickHouse exception, never an empty answer, which would make every copy new. Source of truth: the exception
// ClickHouse gives for a table that does not exist (code 60, UNKNOWN_TABLE).
#[tokio::test]
async fn fallback_read_refused_is_an_error() {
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

/// Writes the body of `e` with `ins` and no sighting, as collect does with provenance `off`.
async fn store_body_only(db: &TempDb, e: &Event, ins: u16) {
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT ?, unhex(?), ?, unhex(?), unhex(?), ?, ?, ?, 'full', ?",
        )
        .bind(e.kind.0)
        .bind(hex::encode(e.pubkey.0))
        .bind(e.created_at)
        .bind(hex::encode(e.id.0))
        .bind(hex::encode(e.sig))
        .bind(&e.tags)
        .bind(&e.content)
        .bind(u32::try_from(e.content.len()).unwrap())
        .bind(ins)
        .execute()
        .await
        .unwrap();
}

// Property: an event stored with no sighting is known: after provenance `off` then `all`, after the sightings of its
// month are dropped, and after a crash between the `events` and `sightings` steps, a map that loaded the window
// from `sightings` does not know it, the fallback read finds its key with its stored `ins`, and its returning copy
// becomes a sighting with no second body row. Source of truth: the body rows and sightings of ClickHouse.
#[tokio::test]
async fn stored_without_sighting_is_known() {
    let e = synthetic(1).remove(0);
    let window = (e.created_at - 10, e.created_at + 10);
    for case in [
        "provenance off then all",
        "sightings of the month dropped",
        "crash between events and sightings",
    ] {
        let db = TempDb::new().await;
        stop_merges(&db).await;
        let relays = relays(&db, 2).await;
        let mut w = db.writer().await;
        let stored_ins = match case {
            "provenance off then all" => {
                store_body_only(&db, &e, 20_000).await;
                20_000
            }
            "sightings of the month dropped" => {
                let mut map = Map::new();
                let mut epoch = testkit::epoch(1);
                let a = admit_by(&map, &e, relays[0], NOW_MS).unwrap();
                stage(&mut map, db.store(), a, &mut epoch).await;
                w.commit(&sealed(epoch)).await.unwrap();
                // What `prune --provenance` runs on a month (docs/spec/data.md#prune).
                db.clickhouse()
                    .query("ALTER TABLE sightings DROP PARTITION 202311")
                    .execute()
                    .await
                    .unwrap();
                testkit_day(SEAL_MS)
            }
            _ => {
                let mut map = Map::new();
                let mut epoch = testkit::epoch(1);
                let a = admit_by(&map, &e, relays[0], NOW_MS).unwrap();
                stage(&mut map, db.store(), a, &mut epoch).await;
                db.revoke_insert("sightings").await;
                assert!(w.commit(&sealed(epoch)).await.is_err());
                // The crash: the process, its map and its writer are gone.
                db.grant_insert("sightings").await;
                w = db.writer().await;
                testkit_day(SEAL_MS)
            }
        };
        assert_eq!(body_rows(&db, &e.id).await, 1, "{case}");
        assert!(sighting_relays(&db, &e.id).await.is_empty(), "{case}");

        let mut map = Map::new();
        let loaded = Window::read(db.store(), window.0, window.1, &relays, true)
            .await
            .unwrap();
        map.load_window(loaded);
        assert_eq!(map.lookup(&e.id), Seen::Unsure, "{case}");
        assert_eq!(
            resolve(db.store(), &[Key::of(&e)]).await.unwrap(),
            vec![Found {
                key: Key::of(&e),
                ins: stored_ins
            }],
            "{case}"
        );
        let mut epoch = testkit::epoch(w_next(&db).await);
        let a = admit_by(&map, &e, relays[1], NOW_MS + HOUR_MS).unwrap();
        assert!(
            matches!(
                stage(&mut map, db.store(), a, &mut epoch).await,
                Seen::Known { .. }
            ),
            "{case}"
        );
        w.commit(&sealed(epoch)).await.unwrap();
        assert_eq!(body_rows(&db, &e.id).await, 1, "{case}");
        assert_eq!(
            sighting_relays(&db, &e.id).await,
            vec![relays[1].0],
            "{case}"
        );
    }
}

/// `ins` of an epoch sealed at `ms`: the UTC day.
fn testkit_day(ms: i64) -> u16 {
    u16::try_from(ms / 86_400_000).unwrap()
}

/// A number for the next epoch: one above the last `batch` and `epoch_journal` row. The epoch that the crash cut left
/// its journal row, and a writer never commits an epoch of that number.
async fn w_next(db: &TempDb) -> u64 {
    let last: i64 = db
        .postgres()
        .query_one(
            "SELECT greatest((SELECT coalesce(max(epoch), 0) FROM batch), \
             (SELECT coalesce(max(epoch), 0) FROM epoch_journal))",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    u64::try_from(last).unwrap() + 1
}

// Property: the ids of a window leave the map when the window is closed and no other rule holds them; an id of the
// last 48 h of arrival (a new id, or a loaded id that a copy reached) and an id of another open window stay; the
// arrival rule ends after 48 h and a stray after 1 h. Source of truth: the sightings of each window range, read with
// SQL written here.
#[tokio::test]
async fn map_evicts_after_window() {
    let db = TempDb::new().await;
    let relays = relays(&db, 2).await;
    let events = synthetic(40);
    let mid = events.iter().map(|e| e.created_at).min().unwrap() + 20;
    let (low, high) = (
        (mid - 20, mid),
        (mid, events.iter().map(|e| e.created_at).max().unwrap() + 1),
    );
    let mut w = db.writer().await;
    let mut epoch = testkit::epoch(1);
    {
        let mut writer_map = Map::new();
        for (i, e) in events.iter().enumerate() {
            let a = admit_by(&writer_map, e, relays[i % 2], NOW_MS).unwrap();
            stage(&mut writer_map, db.store(), a, &mut epoch).await;
        }
    }
    w.commit(&sealed(epoch)).await.unwrap();

    let ids_in = |(from, to): (u64, u64)| -> Vec<EventId> {
        events
            .iter()
            .filter(|e| from <= e.created_at && e.created_at < to)
            .map(|e| e.id)
            .collect()
    };
    let in_sightings = |(from, to): (u64, u64)| {
        let ch = db.clickhouse().clone();
        async move {
            let ids: Vec<String> = ch
                .query("SELECT DISTINCT hex(id) FROM sightings WHERE created_at >= ? AND created_at < ?")
                .bind(from)
                .bind(to)
                .fetch_all()
                .await
                .unwrap();
            ids.iter().map(|id| event_id(id)).collect::<HashSet<_>>()
        }
    };
    let (low_ids, high_ids) = (ids_in(low), ids_in(high));
    assert!(!low_ids.is_empty() && !high_ids.is_empty());
    assert_eq!(in_sightings(low).await, low_ids.iter().copied().collect());

    let mut map = Map::new();
    let a = map.load_window(
        Window::read(db.store(), low.0, low.1, &relays, true)
            .await
            .unwrap(),
    );
    let b = map.load_window(
        Window::read(db.store(), high.0, high.1, &relays, true)
            .await
            .unwrap(),
    );
    // One more id of the low range arrives now, and one of its loaded ids is a stray found by the fallback read.
    let fresh = synthetic(400)
        .into_iter()
        .find(|e| low.0 <= e.created_at && e.created_at < low.1 && !events.contains(e))
        .unwrap();
    let arrived = admit_by(&map, &fresh, relays[0], NOW_MS).unwrap();
    assert_eq!(
        map.enter(&arrived, 9, bigbrotr_store::dedupe::Hold::Arrival),
        Seen::New
    );
    map.confirm(9);
    let stray_id = low_ids[0];
    let stray_event = events.iter().find(|e| e.id == stray_id).unwrap();
    let stray = admit_by(&Map::new(), stray_event, relays[1], NOW_MS).unwrap();
    map.stray(&stray, NOW_MS);
    // A copy of another loaded id arrives 1 h later: the id is known, and the arrival rule holds it from now on.
    assert!(low_ids.len() >= 3);
    let copied_id = low_ids[1];
    let copied_event = events.iter().find(|e| e.id == copied_id).unwrap();
    let copied = admit_by(&map, copied_event, relays[0], NOW_MS + HOUR_MS).unwrap();
    assert!(matches!(
        map.enter(&copied, 10, bigbrotr_store::dedupe::Hold::Arrival),
        Seen::Known { .. }
    ));
    map.confirm(10);
    for id in low_ids.iter().chain(&high_ids) {
        assert!(matches!(map.lookup(id), Seen::Known { .. }), "{id:?}");
    }

    map.close_window(a);
    map.expire(NOW_MS);
    for id in &low_ids[2..] {
        assert_eq!(map.lookup(id), Seen::Unsure, "{id:?}");
    }
    for id in high_ids.iter().chain([&fresh.id, &stray_id, &copied_id]) {
        assert!(matches!(map.lookup(id), Seen::Known { .. }), "{id:?}");
    }
    map.expire(NOW_MS + HOUR_MS + 1_000);
    assert_eq!(map.lookup(&stray_id), Seen::Unsure);
    assert!(matches!(map.lookup(&fresh.id), Seen::Known { .. }));
    assert!(matches!(map.lookup(&copied_id), Seen::Known { .. }));
    map.expire(NOW_MS + 48 * HOUR_MS + 1_000);
    assert_eq!(map.lookup(&fresh.id), Seen::Unsure);
    assert!(matches!(map.lookup(&copied_id), Seen::Known { .. }));
    map.expire(NOW_MS + 49 * HOUR_MS + 1_000);
    assert_eq!(map.lookup(&copied_id), Seen::Unsure);
    for id in &high_ids {
        assert!(matches!(map.lookup(id), Seen::Known { .. }), "{id:?}");
    }
    map.close_window(b);
    map.expire(NOW_MS + 48 * HOUR_MS + 1_000);
    for id in &high_ids {
        assert_eq!(map.lookup(id), Seen::Unsure, "{id:?}");
    }
    assert_eq!(map.local_set(b, relays[0]), None);
}

/// The (created_at, id) rows of `sql`.
async fn pairs(db: &TempDb, sql: &str) -> Vec<(u64, EventId)> {
    let rows: Vec<(u64, String)> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    rows.into_iter().map(|(c, id)| (c, event_id(&id))).collect()
}

// Property: the local set of a relay is the (created_at, id) of every sighting of this installation (`src = 0`) of
// that relay in the window, sorted, with no imported sighting; the ids of the window include the imported ones; with
// provenance `off` the set is every body of the window. Source of truth: SQL on `sightings` and `events`.
#[tokio::test]
async fn window_sets_equal_the_record() {
    let db = TempDb::new().await;
    let relays = relays(&db, 3).await;
    let events = synthetic(60);
    let mut w = db.writer().await;
    let mut epoch = testkit::epoch(1);
    let mut writer_map = Map::new();
    for (i, e) in events.iter().enumerate().skip(1) {
        // Relay 0 serves every event, relay 1 every second one; relay 2 none.
        for (k, &r) in relays[..2].iter().enumerate() {
            if k == 0 || i % 2 == 0 {
                let a = admit_by(&writer_map, e, r, NOW_MS).unwrap();
                stage(&mut writer_map, db.store(), a, &mut epoch).await;
            }
        }
    }
    w.commit(&sealed(epoch)).await.unwrap();
    // Event 0 only from an import (src 5) by relay 0: its body is stored, it is no answer of relay 0 to us.
    let imported = &events[0];
    store_body_only(&db, imported, 20_000).await;
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             VALUES (?, unhex(?), ?, 'import', 5, 0, 20000, ?)",
        )
        .bind(imported.created_at)
        .bind(hex::encode(imported.id.0))
        .bind(relays[0].0)
        .bind(imported.kind.0)
        .execute()
        .await
        .unwrap();

    let from = events.iter().map(|e| e.created_at).min().unwrap();
    let to = events.iter().map(|e| e.created_at).max().unwrap() + 1;
    let mut map = Map::new();
    let all = map.load_window(
        Window::read(db.store(), from, to, &relays[..2], true)
            .await
            .unwrap(),
    );
    for r in &relays[..2] {
        let want = pairs(
            &db,
            &format!(
                "SELECT DISTINCT created_at, hex(id) FROM sightings WHERE created_at >= {from} AND created_at < {to} \
                 AND relay = {} AND src = 0 ORDER BY created_at, id",
                r.0
            ),
        )
        .await;
        assert!(!want.is_empty());
        assert_eq!(map.local_set(all, *r), Some(want), "{r:?}");
    }
    assert_eq!(map.local_set(all, relays[2]), None);
    assert!(matches!(
        map.lookup(&imported.id),
        Seen::Known { sig8: None }
    ));
    assert!(
        !map.local_set(all, relays[0])
            .unwrap()
            .iter()
            .any(|(_, id)| *id == imported.id)
    );
    let known = map.known_id(&imported.id).unwrap();
    assert_eq!(
        (known.id(), known.created_at(), known.kind()),
        (imported.id, imported.created_at, imported.kind)
    );

    let mut off = Map::new();
    let window = off.load_window(
        Window::read(db.store(), from, to, &[], false)
            .await
            .unwrap(),
    );
    let want = pairs(
        &db,
        &format!(
            "SELECT DISTINCT created_at, hex(id) FROM events WHERE created_at >= {from} AND created_at < {to} \
             ORDER BY created_at, id"
        ),
    )
    .await;
    assert_eq!(want.len(), events.len());
    assert_eq!(off.local_set(window, relays[2]), Some(want));
}

// Property: the read of a window has no `Distinct` step, and still each id counts once: the map holds each id of the
// range once, and the local set of a relay is the ids of its `src = 0` rows, each once, in `created_at` then id order.
// The rows of an id here: two relays, each in two parts not merged, so that a row of the other relay stands between
// two of one relay; two methods of one relay; an import, or an import alone; 5,000 ids share each second. A relay with
// only imports has an empty set, and so has each relay in a range with no row. The reads run as the user `collect`.
// Source of truth: `SELECT DISTINCT` on the same rows, written here, and `EXPLAIN PIPELINE` of the text that
// `system.query_log` has for the read, which shows the step when that text gets a `DISTINCT`.
#[tokio::test]
async fn window_read_takes_each_id_once() {
    const FROM: u64 = 1_796_688_000;
    let db = TempDb::new().await;
    let (from, to) = (FROM + 1, FROM + 5);
    let relays = [RelayId(1), RelayId(2), RelayId(3)];
    db.clickhouse()
        .query("SYSTEM STOP MERGES sightings")
        .execute()
        .await
        .unwrap();
    // Each insert is one part: the method, `src`, the relay of id `number`, and the ids.
    let parts = [
        ("live", 0, "arrayJoin([1, 2])", "numbers(30000)"),
        ("live", 0, "arrayJoin([1, 2])", "numbers(30000)"),
        ("neg", 0, "1 + number % 2", "numbers(30000)"),
        ("req", 0, "2 - number % 2", "numbers(10000)"),
        ("import", 5, "1 + number % 2", "numbers(29500, 1000)"),
        ("import", 5, "3", "numbers(1000)"),
    ];
    for (method, src, relay, ids) in parts {
        db.clickhouse()
            .query(&format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT {FROM} + number % 6, SHA256(toString(number)), {relay}, '{method}', {src}, now64(3), 20796, 1 \
                 FROM {ids}"
            ))
            .execute()
            .await
            .unwrap();
    }
    let stored: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM system.parts \
             WHERE database = currentDatabase() AND table = 'sightings' AND active",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(stored, 6, "no part is merged");

    let collect = db.store_as("collect").await;
    let mut map = Map::new();
    let w = map.load_window(
        Window::read(&collect, from, to, &relays, true)
            .await
            .unwrap(),
    );
    let range = format!("created_at >= {from} AND created_at < {to}");
    let ids = pairs(
        &db,
        &format!("SELECT DISTINCT created_at, hex(id) FROM sightings WHERE {range}"),
    )
    .await;
    assert_eq!(map.len(), ids.len());
    for (created_at, id) in &ids {
        assert_eq!(map.known_id(id).unwrap().created_at(), *created_at);
    }
    for (r, empty) in relays.into_iter().zip([false, false, true]) {
        let want = pairs(
            &db,
            &format!(
                "SELECT DISTINCT created_at, hex(id) FROM sightings WHERE {range} AND relay = {} AND src = 0 \
                 ORDER BY created_at, id",
                r.0
            ),
        )
        .await;
        assert_eq!(want.is_empty(), empty, "{r:?}");
        assert_eq!(map.local_set(w, r), Some(want), "{r:?}");
    }

    let reads: Vec<String> = db
        .query_log(
            &format!(
                "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                 AND query_kind = 'Select' AND endsWith(user, '_collect') AND has(tables, '{}.sightings')",
                db.name()
            ),
            1,
        )
        .await;
    assert_eq!(reads.len(), 1, "one read for the window");
    for (text, distinct) in [
        (reads[0].clone(), false),
        (reads[0].replacen("SELECT", "SELECT DISTINCT", 1), true),
    ] {
        let steps: Vec<String> = db
            .clickhouse()
            .query(&format!("EXPLAIN PIPELINE {text}"))
            .fetch_all()
            .await
            .unwrap();
        assert!(steps.iter().any(|s| s.contains("MergeTree")), "{steps:?}");
        assert_eq!(
            steps.iter().any(|s| s.contains("Distinct")),
            distinct,
            "{text}: {steps:?}"
        );
    }

    let mut none = Map::new();
    let w = none.load_window(
        Window::read(&collect, FROM + 6, FROM + 60, &relays, true)
            .await
            .unwrap(),
    );
    assert_eq!(none.len(), 0);
    assert_eq!(none.local_set(w, relays[0]), Some(Vec::new()));
}

// Property: a load after a restart leaves out of the local set of a relay the ids that the relay lost and has not given
// again, and names exactly those as removed. Lost: a `gone` row with no later `back`, or a `created_at` in the range
// `[t_from, t_min)` of a horizon. Not lost: an id below the start of the audited window, one at `t_min`, one that came
// back, one that the relay gave after the removal or in the same millisecond, by a method that had not given it before,
// a kind of the restricted set below a horizon, and an id that another relay lost. A `back` in the millisecond of a
// removal is not after it. An id that only an import gave is in no list. The read of one relay gives the same lists,
// also for a part of the window. Source of truth: the lists below, made by hand from docs/spec/data.md#presence.
#[tokio::test]
async fn local_set_excludes_removed() {
    const FROM: u64 = 1_796_688_000;
    // The first sightings, an audit, a second one, a third one.
    const T: [i64; 4] = [
        1_796_700_000_000,
        1_796_701_000_000,
        1_796_702_000_000,
        1_796_703_000_000,
    ];
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    ch.query("SYSTEM STOP MERGES sightings")
        .execute()
        .await
        .unwrap();
    // The event `n`: `created_at` is `FROM + n`, each byte of its id is `n`.
    let key = |n: u8| (FROM + u64::from(n), EventId([n; 32]));
    let sighting = async |n: u8, relay: u32, method: &str, src: u16, seen: i64| {
        let kind = if n == 3 { 1059 } else { 1 };
        ch.query(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {FROM} + {n}, unhex(repeat('{n:02x}', 32)), {relay}, '{method}', {src}, \
             fromUnixTimestamp64Milli({seen}), 20796, {kind}"
        ))
        .execute()
        .await
        .unwrap();
    };
    let transition = async |n: u8, relay: u32, at: i64, state: &str| {
        ch.query(&format!(
            "INSERT INTO transitions (created_at, id, relay, at, state, session) \
             SELECT {FROM} + {n}, unhex(repeat('{n:02x}', 32)), {relay}, fromUnixTimestamp64Milli({at}), '{state}', 1"
        ))
        .execute()
        .await
        .unwrap();
    };
    // Below `t_from` 0 and 1; in the range 2 to 9; from `t_min` on 10 to 15. Relay 1 gives 4 only after the audit.
    for n in 0..16 {
        let first = if n == 4 { T[1] + 1 } else { T[0] };
        sighting(n, 1, "req", 0, first).await;
        sighting(n, 2, "req", 0, T[0]).await;
    }
    sighting(16, 1, "import", 5, T[0]).await;
    // Two audits found the same horizon.
    for at in [T[0] + 1, T[1]] {
        ch.query(&format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) \
             SELECT 1, fromUnixTimestamp64Milli({at}), 1, 'anon', {FROM} + 2, {FROM} + 10, 8"
        ))
        .execute()
        .await
        .unwrap();
    }
    transition(5, 1, T[2], "back").await;
    // Announced for the first time after the audit; and the same method again, in a part that is not merged.
    sighting(6, 1, "neg", 0, T[1] + 1).await;
    sighting(7, 1, "req", 0, T[1] + 1).await;
    // In the millisecond of a removal: a `back`, a first sighting below the horizon, one of an id with a `gone` row.
    transition(8, 1, T[1], "back").await;
    sighting(9, 1, "live", 0, T[1]).await;
    sighting(17, 1, "req", 0, T[0]).await;
    transition(17, 1, T[1], "gone").await;
    sighting(17, 1, "live", 0, T[1]).await;
    transition(12, 1, T[1], "gone").await;
    transition(13, 1, T[1], "gone").await;
    transition(13, 1, T[2], "back").await;
    transition(14, 1, T[1], "gone").await;
    transition(14, 1, T[2], "back").await;
    transition(14, 1, T[3], "gone").await;
    transition(15, 2, T[1], "gone").await;

    let keys = |ns: &[u8]| ns.iter().map(|&n| key(n)).collect::<Vec<_>>();
    let lists = [
        (
            RelayId(1),
            keys(&[0, 1, 3, 4, 5, 6, 9, 10, 11, 13, 15, 17]),
            keys(&[2, 7, 8, 12, 14]),
        ),
        (RelayId(2), keys(&(0..15).collect::<Vec<u8>>()), keys(&[15])),
    ];
    let relays = [RelayId(1), RelayId(2)];
    let collect = db.store_as("collect").await;
    for (from, to) in [(FROM, FROM + 100), (FROM + 3, FROM + 9)] {
        let mut map = Map::new();
        let w = map.load_window(
            Window::read(&collect, from, to, &relays, true)
                .await
                .unwrap(),
        );
        for (r, held, removed) in &lists {
            let part = |keys: &[(u64, EventId)]| -> Vec<(u64, EventId)> {
                let inside = |k: &&(u64, EventId)| (from..to).contains(&k.0);
                keys.iter().filter(inside).copied().collect()
            };
            let want = RelayIds {
                held: part(held),
                removed: part(removed),
            };
            assert_eq!(map.local_set(w, *r), Some(want.held.clone()), "{r:?}");
            assert_eq!(map.removed(w, *r), Some(want.removed.clone()), "{r:?}");
            assert_eq!(relay_ids(&collect, from, to, *r).await.unwrap(), want);
        }
        // A removed id stays known: the installation has its body.
        assert!(from > FROM || matches!(map.lookup(&key(2).1), Seen::Known { .. }));
        assert_eq!(map.removed(w, RelayId(3)), None);
    }
}

// Property (#2513): the read of the ids of one relay gets from ClickHouse the rows of that relay with `src = 0` and no
// other, and gives the set that the load of the window gives the relay: each id once, in `created_at` then id order,
// also an id with rows of more than one method and one in two parts not merged. A relay with imports alone, and a range
// with no row, give an empty set. The reads run as the user `collect`. Source of truth: `result_rows` of each read in
// `system.query_log` against the rows counted by SQL; `Window::read` and `Map::local_set` on the same range.
#[tokio::test]
async fn relay_ids_reads_the_rows_of_one_relay() {
    const FROM: u64 = 1_796_688_000;
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    ch.query("SYSTEM STOP MERGES sightings")
        .execute()
        .await
        .unwrap();
    // Each insert is one part: the method, `src`, the relay, and the ids. Relay 2 has most rows of the window.
    let parts = [
        ("live", 0, 1, "numbers(300)"),
        ("live", 0, 1, "numbers(100)"),
        ("req", 0, 1, "numbers(200, 200)"),
        ("neg", 0, 1, "numbers(250, 100)"),
        ("live", 0, 2, "numbers(20000)"),
        ("import", 5, 1, "numbers(390, 100)"),
        ("import", 5, 3, "numbers(100)"),
    ];
    for (method, src, relay, ids) in parts {
        ch.query(&format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT {FROM} + number % 6, SHA256(toString(number)), {relay}, '{method}', {src}, now64(3), 20796, 1 \
             FROM {ids}"
        ))
        .execute()
        .await
        .unwrap();
    }
    let relays = [RelayId(1), RelayId(2), RelayId(3)];
    let (from, to) = (FROM + 1, FROM + 5);
    let collect = db.store_as("collect").await;
    let mut map = Map::new();
    let w = map.load_window(
        Window::read(&collect, from, to, &relays, true)
            .await
            .unwrap(),
    );
    let mut want_rows = Vec::new();
    for (r, some) in relays.into_iter().zip([true, true, false]) {
        let set = relay_ids(&collect, from, to, r).await.unwrap();
        assert_eq!(!set.held.is_empty(), some, "{r:?}");
        assert_eq!(map.removed(w, r), Some(set.removed), "{r:?}");
        assert_eq!(map.local_set(w, r), Some(set.held), "{r:?}");
        let rows: u64 = ch
            .query(&format!(
                "SELECT count() FROM (SELECT 1 FROM sightings WHERE created_at >= {from} AND created_at < {to} \
                 AND relay = {} AND src = 0)",
                r.0
            ))
            .fetch_one()
            .await
            .unwrap();
        want_rows.push(rows);
    }
    // 700 rows of relay 1 with `src` 0, 4 of each 6 in the range: more than its 400 ids there.
    assert!(want_rows[0] > 400 && want_rows[1] > 10 * want_rows[0] && want_rows[2] == 0);
    let empty = relay_ids(&collect, FROM + 6, FROM + 60, relays[0]).await;
    assert_eq!(empty.unwrap(), RelayIds::default());
    want_rows.push(0);

    let read: Vec<u64> = db
        .query_log(
            &format!(
                "SELECT result_rows FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                 AND query_kind = 'Select' AND endsWith(user, '_collect') AND has(tables, '{}.sightings') \
                 AND startsWith(query, 'SELECT created_at, id FROM') ORDER BY event_time_microseconds",
                db.name()
            ),
            4,
        )
        .await;
    assert_eq!(read, want_rows);
}

// Property: a copy of an id in the map writes one `sightings` row and no `events` row, with no fallback read, and
// the map gives the `KnownId` of the stored body. Source of truth: the body rows, the sightings and the query log of
// ClickHouse.
#[tokio::test]
async fn known_id_writes_sighting_only() {
    let db = TempDb::new().await;
    stop_merges(&db).await;
    let relays = relays(&db, 2).await;
    let e = synthetic(1).remove(0);
    let mut map = Map::new();
    let mut w = db.writer().await;

    let mut epoch = testkit::epoch(1);
    let a = admit_by(&map, &e, relays[0], NOW_MS).unwrap();
    assert_eq!(stage(&mut map, db.store(), a, &mut epoch).await, Seen::New);
    w.commit(&sealed(epoch)).await.unwrap();
    map.confirm(1);
    // The id was not in the map: one fallback read found no body.
    assert_eq!(fallback_reads(&db, 1).await, 1);
    let bodies: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();

    let mut epoch = testkit::epoch(2);
    let copy = admit_by(&map, &e, relays[1], NOW_MS + 5).unwrap();
    assert!(matches!(
        stage(&mut map, db.store(), copy, &mut epoch).await,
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
    assert_eq!(fallback_reads(&db, 1).await, 1);
    assert_eq!(
        sighting_relays(&db, &e.id).await,
        vec![relays[0].0, relays[1].0]
    );
    let known = map.known_id(&e.id).unwrap();
    assert_eq!(
        (known.id(), known.created_at(), known.kind()),
        (e.id, e.created_at, e.kind)
    );
}

/// A copy of `e` that `relay` served while its kind is at `skip`, as collect handles it: `admit` counts it as
/// skipped before any check, and the parsed event goes to `Map::skip`.
fn skip_copy(map: &mut Map, e: &Event, relay: RelayId, recv_ms: i64) -> bool {
    static SKIP: OnceLock<KindPolicy> = OnceLock::new();
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_001),
        method: Method::Live,
        raw: raw.clone().into(),
        recv_ms,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    let policy = SKIP.get_or_init(|| KindPolicy::all(Level::Skip));
    assert!(matches!(
        admit(&r, policy, 1 << 20, |_| None),
        Err(Reject::Skipped { .. })
    ));
    map.skip(&parse(&raw).unwrap().event, recv_ms)
}

/// What the NIP-77 need split sees of `id`: (present, so not fetched; citable by a `neg` sighting).
fn need(map: &Map, id: &EventId) -> (bool, bool) {
    let known = map.known_id(id).is_some();
    (known || map.skipped(id), known)
}

// Property: an id entered as skipped is no `KnownId` and not `Known` to `lookup`, the NIP-77 need split sees it as
// present for 48 h from its last skipped copy, and `expire` removes it after 48 h, also inside an open window. A
// repeated copy, the same copy from two relays in one instant, and a copy at the instant the hold ends keep one hold;
// a copy whose id is not the hash of its content enters nothing; an id at a kept level (the level changed) is new
// and its body is written once; a failed epoch takes it out; a known id stays known after a skipped copy; a window
// that loads a stored id ends its skipped flag; a map loaded again from its windows after a restart holds no skipped
// id. The engine reads run as the user `collect`. Source of truth: the levels and receive times of the copies sent
// here, the SHA-256 of the forged content, and the body rows and sightings of ClickHouse.
#[tokio::test]
async fn skipped_ids_hold_48h() {
    let db = TempDb::new().await;
    let collect = db.store_as("collect").await;
    let relays = relays(&db, 2).await;
    let events = synthetic(7);
    let id = |i: usize| events[i].id;
    let hold = 48 * HOUR_MS;
    let mut w = db.writer().await;
    let mut map = Map::new();

    // Event 6 was stored before its kind went to `skip`.
    let mut epoch = testkit::epoch(1);
    let a = admit_by(&Map::new(), &events[6], relays[0], NOW_MS - HOUR_MS).unwrap();
    assert_eq!(
        stage(&mut Map::new(), &collect, a, &mut epoch).await,
        Seen::New
    );
    w.commit(&sealed(epoch)).await.unwrap();

    // Hostile: event 0 sent 100 times by two relays, two copies in each instant.
    for i in 0..100 {
        assert!(skip_copy(
            &mut map,
            &events[0],
            relays[i % 2],
            NOW_MS + i64::try_from(i / 2).unwrap()
        ));
    }
    assert_eq!(map.lookup(&id(0)), Seen::Unsure);
    assert_eq!(need(&map, &id(0)), (true, false));
    for i in [1, 3, 5, 6] {
        assert!(skip_copy(&mut map, &events[i], relays[0], NOW_MS));
    }
    // The id of event 2 under another kind: not the hash of that content, so it cannot hide event 2.
    let mut forged = events[2].clone();
    forged.kind = Kind(if forged.kind.0 == 7 { 1 } else { 7 });
    assert_ne!(forged.computed_id(), forged.id);
    assert!(!skip_copy(&mut map, &forged, relays[1], NOW_MS));
    assert_eq!(need(&map, &id(2)), (false, false));

    // A kept copy of event 4, then a skipped one: it stays known.
    let mut epoch = testkit::epoch(2);
    let a = admit_by(&map, &events[4], relays[0], NOW_MS).unwrap();
    assert_eq!(stage(&mut map, &collect, a, &mut epoch).await, Seen::New);
    assert!(skip_copy(&mut map, &events[4], relays[1], NOW_MS));
    assert!(matches!(map.lookup(&id(4)), Seen::Known { sig8: Some(_) }));
    assert_eq!(need(&map, &id(4)), (true, true));
    // The level of the kind of event 3 changes to kept: its next copy gets the full check, the fallback read finds
    // no body, and it is new.
    let a = admit_by(&map, &events[3], relays[1], NOW_MS + 1_000).unwrap();
    assert_eq!(a.check(), Check::Full);
    assert_eq!(stage(&mut map, &collect, a, &mut epoch).await, Seen::New);
    w.commit(&sealed(epoch)).await.unwrap();
    map.confirm(2);
    assert_eq!(need(&map, &id(3)), (true, true));
    assert_eq!(
        (body_rows(&db, &id(3)).await, body_rows(&db, &id(4)).await),
        (1, 1)
    );
    assert_eq!(sighting_relays(&db, &id(3)).await, vec![relays[1].0]);
    // The same for event 5, but its epoch fails: the id leaves, and its next copy is fetched again.
    let a = admit_by(&map, &events[5], relays[0], NOW_MS + 1_000).unwrap();
    assert_eq!(
        map.enter(&a, 3, bigbrotr_store::dedupe::Hold::Arrival),
        Seen::New
    );
    map.drop_epoch(3);
    assert_eq!(map.lookup(&id(5)), Seen::Unsure);
    assert_eq!(need(&map, &id(5)), (false, false));

    // A window over every event: it holds the record, so event 6 is known from now on, and event 0 is still skipped.
    let from = events.iter().map(|e| e.created_at).min().unwrap();
    let to = events.iter().map(|e| e.created_at).max().unwrap() + 1;
    let window = Window::read(&collect, from, to, &relays, true)
        .await
        .unwrap();
    map.load_window(window);
    assert_eq!(map.lookup(&id(6)), Seen::Known { sig8: None });
    assert_eq!(need(&map, &id(6)), (true, true));
    assert_eq!(need(&map, &id(0)), (true, false));

    // Event 1 gets a copy at the instant its hold ends, before the expiry pass.
    assert!(skip_copy(&mut map, &events[1], relays[1], NOW_MS + hold));
    let last_0 = NOW_MS + 49;
    map.expire(last_0 + hold - 1_000);
    assert_eq!(need(&map, &id(0)), (true, false));
    map.expire(last_0 + hold);
    assert_eq!(need(&map, &id(0)), (false, false));
    assert_eq!(map.lookup(&id(0)), Seen::Unsure);
    assert_eq!(need(&map, &id(1)), (true, false));
    for i in [3, 4, 6] {
        assert_eq!(need(&map, &id(i)), (true, true), "{i}");
    }
    map.expire(NOW_MS + 2 * hold);
    assert_eq!(need(&map, &id(1)), (false, false));

    // A restart: the map loaded from its windows knows the stored ids and no skipped one.
    let mut restarted = Map::new();
    restarted.load_window(
        Window::read(&collect, from, to, &relays, true)
            .await
            .unwrap(),
    );
    for i in [3, 4, 6] {
        assert_eq!(need(&restarted, &id(i)), (true, true), "{i}");
    }
    for i in [0, 1, 2, 5] {
        assert_eq!(need(&restarted, &id(i)), (false, false), "{i}");
        assert_eq!(body_rows(&db, &id(i)).await, 0, "{i}");
    }
}

// Property: the start load holds each id of the record with a `created_at` from `from` on, read from `sightings`
// (provenance `all`) or `events` (`off`), as an id of the arrival rule held to the second of `until`: known with no
// fingerprint and citable until that second, gone at the first `expire` from it on. An id below `from` is not
// loaded; an id of a restricted kind (1059) is held like any other, so its copy stays a sighting; a skipped id that
// the record holds is known; a copy that arrives after the load holds its id 48 h from its arrival; an `until` past
// 2106 holds to the last second of the map; a `from` after every `created_at` loads nothing. The reads run as the
// user `collect`. Source of truth: the ids of each table, read with SQL written here.
#[tokio::test]
async fn start_load_holds_ids_to_a_second() {
    const UNTIL_MS: i64 = NOW_MS + 48 * HOUR_MS;
    let db = TempDb::new().await;
    let relays = relays(&db, 2).await;
    let collect = db.store_as("collect").await;
    let events = synthetic(40);
    let mut w = db.writer().await;
    let mut epoch = testkit::epoch(1);
    {
        let mut writer_map = Map::new();
        for (i, e) in events.iter().enumerate() {
            for &relay in &relays[..1 + i % 2] {
                let a = admit_by(&writer_map, e, relay, NOW_MS).unwrap();
                stage(&mut writer_map, db.store(), a, &mut epoch).await;
            }
        }
    }
    w.commit(&sealed(epoch)).await.unwrap();
    let mut sorted: Vec<u64> = events.iter().map(|e| e.created_at).collect();
    sorted.sort_unstable();
    let from = sorted[sorted.len() / 2];
    // A gift wrap, stored as body and sighting by SQL: its id is not the hash of this content, which no load checks.
    let mut wrap = events[0].clone();
    (wrap.kind, wrap.created_at, wrap.id.0[0]) = (Kind(1059), from + 5, !wrap.id.0[0]);
    store_body_only(&db, &wrap, testkit_day(SEAL_MS)).await;
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT ?, unhex(?), ?, 'live', 0, now64(3), ?, 1059",
        )
        .bind(wrap.created_at)
        .bind(hex::encode(wrap.id.0))
        .bind(relays[0].0)
        .bind(testkit_day(SEAL_MS))
        .execute()
        .await
        .unwrap();

    for (provenance, table) in [(true, "sightings"), (false, "events")] {
        let rows: Vec<(String, u64, u16)> = db
            .clickhouse()
            .query(&format!(
                "SELECT DISTINCT hex(id), created_at, kind FROM {table} WHERE created_at >= ?"
            ))
            .bind(from)
            .fetch_all()
            .await
            .unwrap();
        let held: Vec<(EventId, u64, Kind)> = rows
            .iter()
            .map(|(id, c, k)| (event_id(id), *c, Kind(*k)))
            .collect();
        assert!(held.iter().any(|h| h.0 == wrap.id && h.2 == Kind(1059)));
        let below: Vec<EventId> = events
            .iter()
            .filter(|e| e.created_at < from)
            .map(|e| e.id)
            .collect();
        assert!(held.len() >= 3 && !below.is_empty(), "{table}");

        // Two ids of the record that a copy can bring: one skipped before the load, one that arrives after it.
        let own: Vec<&Event> = held
            .iter()
            .filter_map(|h| events.iter().find(|e| e.id == h.0))
            .collect();
        let (skipped, arrived) = (own[1], own[0]);
        let arrived_id = arrived.id;
        let mut map = Map::new();
        assert!(skip_copy(&mut map, skipped, relays[1], NOW_MS));
        let read = map
            .load_held(&collect, from, UNTIL_MS, provenance)
            .await
            .unwrap();
        assert_eq!(read, u64::try_from(held.len()).unwrap(), "{table}");
        for &(id, created_at, kind) in &held {
            assert_eq!(map.lookup(&id), Seen::Known { sig8: None }, "{table}");
            let k = map.known_id(&id).unwrap();
            assert_eq!((k.id(), k.created_at(), k.kind()), (id, created_at, kind));
        }
        for id in &below {
            assert_eq!(map.lookup(id), Seen::Unsure, "{table}");
        }
        // A copy of a held id after the load: known by its id, then held 48 h from its arrival.
        let a = admit_by(&map, arrived, relays[0], NOW_MS + HOUR_MS).unwrap();
        assert_eq!(a.check(), Check::Full);
        assert!(matches!(
            map.enter(&a, 7, bigbrotr_store::dedupe::Hold::Arrival),
            Seen::Known { sig8: Some(_) }
        ));
        map.confirm(7);

        map.expire(UNTIL_MS - 1);
        for &(id, ..) in &held {
            assert!(map.known_id(&id).is_some(), "{table}");
        }
        map.expire(UNTIL_MS);
        for &(id, ..) in held.iter().filter(|h| h.0 != arrived_id) {
            assert_eq!(map.lookup(&id), Seen::Unsure, "{table}");
            assert!(!map.skipped(&id), "{table}");
        }
        assert!(map.known_id(&arrived_id).is_some(), "{table}");
        map.expire(NOW_MS + 49 * HOUR_MS);
        assert_eq!(map.lookup(&arrived_id), Seen::Unsure, "{table}");

        // A clock in the future: `until` past the `u32` seconds of the map holds to its last second, and a `from`
        // after every `created_at` loads nothing.
        let mut far = Map::new();
        far.load_held(&collect, from, i64::MAX, provenance)
            .await
            .unwrap();
        far.expire(i64::from(u32::MAX - 1) * 1_000);
        assert!(far.known_id(&held[0].0).is_some(), "{table}");
        let mut none = Map::new();
        assert_eq!(
            none.load_held(&collect, u64::MAX, UNTIL_MS, provenance)
                .await
                .unwrap(),
            0
        );
        assert_eq!(none.lookup(&held[0].0), Seen::Unsure);
    }
}

// Property: a window load that grows the map through many sizes of its index, after copies entered with an epoch
// still open, keeps every entry with its own values: the copies stay known with the fingerprint of their first
// check, and the failed epoch then takes out only its own ids; the window ids, read as the user `collect`, are known
// with no fingerprint until the window closes, and then all leave. Source of truth: the ids of `sightings`, read
// with SQL written here, and the fingerprints `enter` gave.
#[tokio::test]
async fn window_load_grows_the_map_beside_an_open_epoch() {
    const FROM: u64 = 1_796_688_000;
    const IDS: u64 = 100_003;
    let db = TempDb::new().await;
    let relays = relays(&db, 1).await;
    let mut map = Map::new();
    let events = synthetic(10);
    let mut first = Vec::new();
    for e in &events {
        let a = admit_by(&map, e, relays[0], NOW_MS).unwrap();
        assert_eq!(
            map.enter(&a, 1, bigbrotr_store::dedupe::Hold::Arrival),
            Seen::New
        );
        first.push(map.lookup(&e.id));
    }
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT ? + number % 86400, SHA256(toString(number)), 1, 'live', 0, now64(3), 20796, 1 \
             FROM numbers(?)",
        )
        .bind(FROM)
        .bind(IDS)
        .execute()
        .await
        .unwrap();
    let ids: Vec<String> = db
        .clickhouse()
        .query("SELECT hex(id) FROM sightings WHERE created_at >= ? AND created_at < ?")
        .bind(FROM)
        .bind(FROM + 86_400)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(u64::try_from(ids.len()).unwrap(), IDS);
    let collect = db.store_as("collect").await;
    let window = Window::read(&collect, FROM, FROM + 86_400, &[], true)
        .await
        .unwrap();
    let w = map.load_window(window);

    for (e, seen) in events.iter().zip(&first) {
        assert!(matches!(seen, Seen::Known { sig8: Some(_) }));
        assert_eq!(map.lookup(&e.id), *seen);
    }
    for id in &ids {
        assert_eq!(map.lookup(&event_id(id)), Seen::Known { sig8: None });
    }
    map.drop_epoch(1);
    for e in &events {
        assert_eq!(map.lookup(&e.id), Seen::Unsure);
    }
    for id in &ids {
        assert_eq!(map.lookup(&event_id(id)), Seen::Known { sig8: None });
    }
    map.close_window(w);
    map.expire(NOW_MS);
    for id in &ids {
        assert_eq!(map.lookup(&event_id(id)), Seen::Unsure);
    }
}

// Property: with provenance `off` a window loads from `events`: 10,000 events stored with no sighting all load, a
// stored id is `Known` (no fingerprint yet: its first copy gets the full check), an id not stored is `Unsure` to the
// map and `New` once it enters, and ClickHouse ran no read of `sightings` in this database. The same window with
// provenance `all` knows none of them, so the load cannot have come from `sightings`. Source of truth:
// docs/spec/collect.md#dedupe-map ("With `provenance = "off"` ... window loads read `events` by `created_at`
// range"), the ids the test stored, and `system.query_log`.
#[tokio::test]
async fn window_from_events_when_off() {
    let db = TempDb::new().await;
    let relays = relays(&db, 1).await;
    let events = synthetic(10_001);
    let (stored, new) = events.split_at(10_000);
    let mut epoch = testkit::epoch(1);
    testkit::provenance_off(&mut epoch);
    let mut writer_map = Map::new();
    for e in stored {
        let a = admit_by(&writer_map, e, relays[0], NOW_MS).unwrap();
        let seen = writer_map.enter(&a, 1, bigbrotr_store::dedupe::Hold::Arrival);
        epoch.push(a, seen);
    }
    db.writer().await.commit(&sealed(epoch)).await.unwrap();
    for (table, rows) in [("events", 10_000), ("sightings", 0)] {
        let n: u64 = db
            .clickhouse()
            .query(&format!("SELECT count() FROM {table}"))
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(n, rows, "{table}");
    }

    let from = events.iter().map(|e| e.created_at).min().unwrap();
    let to = events.iter().map(|e| e.created_at).max().unwrap() + 1;
    let mut map = Map::new();
    let w = map.load_window(
        Window::read(db.store(), from, to, &relays, false)
            .await
            .unwrap(),
    );
    for e in stored {
        assert!(
            matches!(map.lookup(&e.id), Seen::Known { sig8: None }),
            "{:?}",
            e.id
        );
    }
    assert_eq!(map.local_set(w, relays[0]).unwrap().len(), 10_000);
    assert_eq!(map.removed(w, relays[0]), Some(Vec::new()));
    let fresh = admit_by(&map, &new[0], relays[0], NOW_MS).unwrap();
    assert!(matches!(map.lookup(&new[0].id), Seen::Unsure));
    assert_eq!(
        map.enter(&fresh, 2, bigbrotr_store::dedupe::Hold::Arrival),
        Seen::New
    );
    let again = admit_by(&map, &stored[7], relays[0], NOW_MS).unwrap();
    assert!(matches!(
        map.enter(&again, 2, bigbrotr_store::dedupe::Hold::Arrival),
        Seen::Known { sig8: Some(_) }
    ));

    // Every read of `table` in this database but the row counts of this test.
    let reads = |table: &str| {
        format!(
            "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query_kind = 'Select' AND has(tables, '{}.{table}') \
             AND NOT startsWith(query, 'SELECT count() FROM {table}')",
            db.name()
        )
    };
    // The load read `events`; once its row is in the log, a read of `sightings` before it would be there too.
    let events_reads: Vec<String> = db.query_log(&reads("events"), 1).await;
    assert!(!events_reads.is_empty());
    let sightings_reads: Vec<String> = db.query_log(&reads("sightings"), 0).await;
    assert_eq!(sightings_reads, Vec::<String>::new());

    // The control: the same window with provenance `all` reads `sightings`, which holds none of the ids.
    let mut all = Map::new();
    all.load_window(
        Window::read(db.store(), from, to, &relays, true)
            .await
            .unwrap(),
    );
    assert!(matches!(all.lookup(&stored[0].id), Seen::Unsure));
    let sightings_reads: Vec<String> = db.query_log(&reads("sightings"), 1).await;
    assert_eq!(sightings_reads.len(), 1, "the log sees a read of sightings");
}
