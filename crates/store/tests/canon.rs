//! The relay map on the engines of compose.yaml (docs/spec/data.md#canonical). The expected maps are written here from
//! the rule of that section, never read from `canon`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::pin::pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{Event, KindPolicy, Level, Method, Received, RelayId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::canon::{self, Change, Daily, Decision, Refusal, RegistryRow};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::ops::doctor;
use bigbrotr_store::testkit::{self, Manual, TempDb};

const DAY_MS: i64 = 86_400_000;
/// 2026-12-01 00:00 UTC.
const T0: i64 = 1_796_083_200_000;

fn copy(e: &Event, relay: RelayId) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        method: Method::Req,
        access: bigbrotr_core::Access::Anon,
        raw: raw.into(),
        recv_ms: T0,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&r, &KindPolicy::all(Level::Full), 1 << 20, |_| None).unwrap()
}

/// The user that the dictionary `relay_of_url_now` logs in as (docs/spec/security.md#secrets), made by SQL on the test engine:
/// no password, local only, `SELECT` on the map table of this database only.
async fn canon_loader(db: &TempDb) {
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", db.name()),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

async fn relays(db: &TempDb, n: usize) -> Vec<RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("wss://relay{i}.example.com")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

/// Makes `relay` an alias of `of` in the registry, as an import decision with its change of state at `at_ms`: a
/// decision that no trigger of the daily step but the age of the loaded version reloads.
async fn alias(db: &TempDb, relay: RelayId, of: RelayId, at_ms: i64) {
    db.postgres()
        .execute(
            "UPDATE relay_url SET state = 'alias', alias_of = $2, alias_method = 'import', \
             state_at = timestamptz 'epoch' + $3::bigint * interval '1 millisecond' WHERE id = $1",
            &[
                &i32::try_from(relay.0).unwrap(),
                &i32::try_from(of.0).unwrap(),
                &at_ms,
            ],
        )
        .await
        .unwrap();
}

/// Makes `relay` its own relay again in the registry (the undo of an alias decision), with its change of state at
/// `at_ms`.
async fn unalias(db: &TempDb, relay: RelayId, at_ms: i64) {
    db.postgres()
        .execute(
            "UPDATE relay_url SET state = 'active', alias_of = NULL, alias_method = NULL, \
             state_at = timestamptz 'epoch' + $2::bigint * interval '1 millisecond' WHERE id = $1",
            &[&i32::try_from(relay.0).unwrap(), &at_ms],
        )
        .await
        .unwrap();
}

/// Takes (`REVOKE`) or gives back (`GRANT`) the right of `canon_loader` to read the map table: without it the insert
/// of a version passes and the reload of the dictionary fails.
async fn loader_right(db: &TempDb, verb: &str) {
    let sql = format!(
        "{verb} SELECT ON {}.relay_of_url {} canon_loader",
        db.name(),
        if verb == "GRANT" { "TO" } else { "FROM" }
    );
    db.clickhouse().query_raw(&sql).execute().await.unwrap();
}

fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// A reload that failed, then an undo: version 1 (`r[1]` counts as `r[0]`) is loaded at T0; `r[2]` becomes an alias
/// of `r[0]`, and the reload of day 7 writes version 2 while `canon_loader` is refused, so no read applies it. Then
/// the right comes back and the registry undoes the alias of `r[2]` at day 8: `relay_of_url` keeps a row that neither
/// the registry nor the dictionary has.
async fn row_of_a_failed_reload(db: &TempDb, r: &[RelayId]) {
    let store = db.store();
    alias(db, r[1], r[0], T0 - DAY_MS).await;
    assert!(matches!(
        canon::daily(store, at(T0)).await.unwrap(),
        Daily::Reloaded { version: 1, .. }
    ));
    alias(db, r[2], r[0], T0 + DAY_MS).await;
    loader_right(db, "REVOKE").await;
    assert!(canon::daily(store, at(T0 + 7 * DAY_MS)).await.is_err());
    loader_right(db, "GRANT").await;
    unalias(db, r[2], T0 + 8 * DAY_MS).await;
    // The newest version of the table is 2; the dictionary holds version 1.
    assert_eq!(
        canon::version(store).await.unwrap(),
        (2, Some(T0 + 7 * DAY_MS))
    );
    let ids: Vec<u32> = r.iter().map(|x| x.0).collect();
    let mut loaded: Vec<(u32, u32)> = ids.iter().map(|&x| (x, x)).collect();
    loaded[1].1 = r[0].0;
    assert_eq!(through_dictionary(db, &ids).await, loaded);
}

/// The rows of `version` in `relay_of_url`: address and canonical relay, each row of the table, by address.
async fn rows_of(db: &TempDb, version: u32) -> Vec<(u32, u32)> {
    db.clickhouse()
        .query("SELECT relay_url_id, relay_id FROM relay_of_url WHERE version = ? ORDER BY relay_url_id")
        .bind(version)
        .fetch_all()
        .await
        .unwrap()
}

/// The checkpoint of the job row `canon` as (version, time in ms), read by SQL; `None` without a row. A second row
/// fails the test: the checkpoint is one row, written again.
async fn checkpoint(db: &TempDb) -> Option<(i32, i64)> {
    let rows = db
        .postgres()
        .query(
            "SELECT (checkpoint ->> 'version')::int, (checkpoint ->> 'at_ms')::bigint FROM job WHERE name = 'canon'",
            &[],
        )
        .await
        .unwrap();
    assert!(rows.len() <= 1, "{} job rows canon", rows.len());
    rows.first().map(|r| (r.get(0), r.get(1)))
}

/// The canonical relay of each address through the dictionary, as every read applies it.
async fn through_dictionary(db: &TempDb, relays: &[u32]) -> Vec<(u32, u32)> {
    db.clickhouse()
        .query(&format!(
            "SELECT r, dictGetOrDefault('{}.relay_of_url_now', 'relay_id', toUInt64(r), r) FROM \
             (SELECT arrayJoin(CAST(? AS Array(UInt32))) AS r) ORDER BY r",
            db.name()
        ))
        .bind(relays)
        .fetch_all()
        .await
        .unwrap()
}

// Property: with no alias in the registry and an empty `relay_of_url`, the map is the identity: `dictGetOrDefault`
// gives each of 100 relays itself, `daily` reloads nothing and nothing is pending, and `bb.copy_changes` counts per
// address equal the counts of the table (a test database holds the view as `bb_copy_changes`). Source of truth: the relay ids of the registry and the rows the writer
// wrote, counted by SQL on the table.
#[tokio::test]
async fn identity_until_aliases() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let relays = relays(&db, 100).await;
    let events = synthetic(30);
    let mut epoch = testkit::epoch(1);
    for (k, &r) in relays.iter().enumerate() {
        for e in events.iter().take(1 + k % 30) {
            epoch.push(copy(e, r), Seen::New);
        }
    }
    testkit::seal(&mut epoch, T0, T0 - 1_000);
    db.writer().await.commit(&epoch).await.unwrap();
    let store = db.store();
    assert_eq!(
        canon::daily(
            store,
            UNIX_EPOCH + Duration::from_millis(u64::try_from(T0).unwrap())
        )
        .await
        .unwrap(),
        Daily::Equal
    );
    assert_eq!(canon::pending(store).await.unwrap(), None);
    db.clickhouse()
        .query_raw(&format!(
            "SYSTEM RELOAD DICTIONARY {}.relay_of_url_now",
            db.name()
        ))
        .execute()
        .await
        .unwrap();
    let ids: Vec<u32> = relays.iter().map(|r| r.0).collect();
    let identity: Vec<(u32, u32)> = ids.iter().map(|&r| (r, r)).collect();
    assert_eq!(through_dictionary(&db, &ids).await, identity);
    let view: Vec<(String, u64)> = db
        .clickhouse()
        .query("SELECT relay, count() FROM bb_copy_changes GROUP BY relay ORDER BY relay")
        .fetch_all()
        .await
        .unwrap();
    let raw: Vec<(String, u64)> = db
        .clickhouse()
        .query(
            "SELECT r.url, count() FROM (SELECT DISTINCT id, relay_url_id, change_number, method, with_login, import_id FROM copy_changes) AS s \
             JOIN relay_urls AS r ON r.id = s.relay_url_id GROUP BY r.url ORDER BY r.url",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(raw.len(), 100);
    assert_eq!(view, raw);
}

// Property (case table): an alias chain of 8 steps resolves to its end; a chain of 9 steps and a 2-address cycle map
// the address to itself with the flag set; a self alias is a cycle; a target with no registry row ends the chain.
// Source of truth: the rule of docs/spec/data.md#canonical ("at most 8 steps; a longer chain or a cycle maps the
// address to itself").
#[test]
fn chain_and_cycle() {
    let row = |relay: u32, alias_of: Option<u32>| RegistryRow {
        relay,
        alias_of,
        state_at_ms: i64::from(relay),
    };
    // 1 -> 2 -> ... -> 9 (8 steps, 9 is no alias); 101 -> ... -> 111 (10 steps); 201 <-> 202; 300 -> 300; 400 -> 999.
    let mut rows: Vec<RegistryRow> = (1..9).map(|r| row(r, Some(r + 1))).collect();
    rows.push(row(9, None));
    rows.extend((101..111).map(|r| row(r, Some(r + 1))));
    rows.push(row(111, None));
    rows.extend([
        row(201, Some(202)),
        row(202, Some(201)),
        row(300, Some(300)),
        row(400, Some(999)),
    ]);
    let map = canon::compute(&rows);
    let cases: [(u32, u32, bool); 12] = [
        (1, 9, false), // 8 steps
        (2, 9, false),
        (8, 9, false),
        (9, 9, false),     // no alias
        (101, 101, true),  // 10 steps
        (102, 102, true),  // 9 steps
        (103, 111, false), // 8 steps
        (110, 111, false),
        (201, 201, true), // a cycle
        (202, 202, true),
        (300, 300, true),  // a self alias
        (400, 999, false), // a target with no row
    ];
    for (relay, want, broken) in cases {
        assert_eq!(map.of(relay), want, "{relay}");
        assert_eq!(map.broken.contains(&relay), broken, "{relay}");
    }
    // Each change names the newest change of state on its chain.
    let changes = canon::diff(&BTreeMap::new(), &map);
    assert_eq!(
        changes.iter().find(|c| c.relay == 1),
        Some(&Change {
            relay: 1,
            canonical: 9,
            since_ms: 8
        })
    );
    // A loaded row equal to the computed one is no change; a broken address loaded under another relay goes back.
    let loaded: BTreeMap<u32, u32> = [(1, 9), (201, 202)].into();
    let changes = canon::diff(&loaded, &map);
    assert!(!changes.iter().any(|c| c.relay == 1));
    assert!(changes.contains(&Change {
        relay: 201,
        canonical: 201,
        since_ms: 202
    }));
}

// Property: two reloads write versions 1 and 2; after `OPTIMIZE TABLE relay_of_url FINAL` every row stays, the map at
// version 1 (`argMax(canonical, version)` over `version <= 1`) is the first map, and the dictionary, loaded through
// `canon_loader`, gives the second. Each answered reload writes the checkpoint with its version and time; a reload
// with no change writes nothing. Source of truth: the maps written by the test, the job row read by SQL, and
// docs/spec/data.md#canonical (a plain MergeTree keeps every version; `SYSTEM RELOAD DICTIONARY` answered writes the
// checkpoint).
#[tokio::test]
async fn reload_keeps_versions() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let r = relays(&db, 4).await;
    let first = [
        Change {
            relay: r[1].0,
            canonical: r[0].0,
            since_ms: T0,
        },
        Change {
            relay: r[2].0,
            canonical: r[0].0,
            since_ms: T0,
        },
    ];
    assert_eq!(
        canon::reload(store, &first, "operator", T0).await.unwrap(),
        1
    );
    let second = [Change {
        relay: r[2].0,
        canonical: r[3].0,
        since_ms: T0 + DAY_MS,
    }];
    assert_eq!(
        canon::reload(store, &second, "operator", T0 + DAY_MS)
            .await
            .unwrap(),
        2
    );
    assert_eq!(checkpoint(&db).await, Some((2, T0 + DAY_MS)));
    assert_eq!(
        canon::reload(store, &[], "operator", T0 + 2 * DAY_MS)
            .await
            .unwrap(),
        2
    );
    assert_eq!(canon::version(store).await.unwrap(), (2, Some(T0 + DAY_MS)));
    assert_eq!(checkpoint(&db).await, Some((2, T0 + DAY_MS)));
    let ch = db.clickhouse();
    ch.query("OPTIMIZE TABLE relay_of_url FINAL")
        .execute()
        .await
        .unwrap();
    let rows: Vec<(u32, u32, u32)> = ch
        .query("SELECT relay_url_id, relay_id, version FROM relay_of_url ORDER BY relay_url_id, version")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        rows,
        [
            (r[1].0, r[0].0, 1),
            (r[2].0, r[0].0, 1),
            (r[2].0, r[3].0, 2)
        ]
    );
    let at_one: Vec<(u32, u32)> = ch
        .query("SELECT relay_url_id, argMax(relay_id, version) FROM relay_of_url WHERE version <= 1 GROUP BY relay_url_id ORDER BY relay_url_id")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(at_one, [(r[1].0, r[0].0), (r[2].0, r[0].0)]);
    let ids: Vec<u32> = r.iter().map(|x| x.0).collect();
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [
            (r[0].0, r[0].0),
            (r[1].0, r[0].0),
            (r[2].0, r[3].0),
            (r[3].0, r[3].0)
        ]
    );
}

// Property (fake clock): the first `daily` with an alias in the registry reloads (no reload before); a registry change
// 2 days later leaves the dictionary as it is and `pending` gives 1 change since the time of that change; the steps
// that wait keep the checkpoint of the reload; at day 7 after the reload, `daily` reloads it as version 2. Source of
// truth: the registry rows the test wrote, the job row read by SQL, and the trigger of docs/spec/data.md#canonical
// (the last reload at least 7 days old).
#[tokio::test]
async fn daily_waits_seven_days() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let r = relays(&db, 3).await;
    alias(&db, r[1], r[0], T0 - DAY_MS).await;
    assert_eq!(
        canon::daily(store, at(T0)).await.unwrap(),
        Daily::Reloaded {
            version: 1,
            changes: 1
        }
    );
    assert_eq!(canon::pending(store).await.unwrap(), None);
    assert_eq!(checkpoint(&db).await, Some((1, T0)));
    alias(&db, r[2], r[0], T0 + 2 * DAY_MS).await;
    assert_eq!(
        canon::daily(store, at(T0 + 2 * DAY_MS + 1)).await.unwrap(),
        Daily::Pending {
            changes: 1,
            since_ms: T0 + 2 * DAY_MS
        }
    );
    assert_eq!(
        canon::pending(store).await.unwrap(),
        Some((1, T0 + 2 * DAY_MS))
    );
    let ids: Vec<u32> = r.iter().map(|x| x.0).collect();
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [(r[0].0, r[0].0), (r[1].0, r[0].0), (r[2].0, r[2].0)]
    );
    assert!(matches!(
        canon::daily(store, at(T0 + 7 * DAY_MS - 1)).await.unwrap(),
        Daily::Pending { .. }
    ));
    // The steps that found version 1 loaded kept the time of its reload.
    assert_eq!(checkpoint(&db).await, Some((1, T0)));
    assert_eq!(
        canon::daily(store, at(T0 + 7 * DAY_MS)).await.unwrap(),
        Daily::Reloaded {
            version: 2,
            changes: 1
        }
    );
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [(r[0].0, r[0].0), (r[1].0, r[0].0), (r[2].0, r[0].0)]
    );
}

// Property: a reload whose insert passed and whose dictionary reload failed (`canon_loader` refused) leaves the reads
// on the old map and the checkpoint on the old version, so it ages nothing: the next `daily` tries again at once, not
// 7 days later, and writes another version while the right is still taken; `pending` reports the change as waiting;
// after the grant the next `daily` applies it and writes the checkpoint. Source of truth: the registry rows the test
// wrote, the dictionary read by `dictGetOrDefault`, the job row read by SQL, and docs/spec/data.md#canonical (trigger
// 1: a version whose reload failed is written and not loaded, and the next daily step reloads again).
#[tokio::test]
async fn daily_sees_a_failed_reload() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let r = relays(&db, 3).await;
    let ids: Vec<u32> = r.iter().map(|x| x.0).collect();
    alias(&db, r[1], r[0], T0 - DAY_MS).await;
    assert!(matches!(
        canon::daily(store, at(T0)).await.unwrap(),
        Daily::Reloaded { version: 1, .. }
    ));
    alias(&db, r[2], r[0], T0 + DAY_MS).await;
    loader_right(&db, "REVOKE").await;
    assert!(canon::daily(store, at(T0 + 7 * DAY_MS)).await.is_err());
    // The insert of version 2 passed: only the reload failed.
    assert_eq!(
        canon::version(store).await.unwrap(),
        (2, Some(T0 + 7 * DAY_MS))
    );
    let old = [(r[0].0, r[0].0), (r[1].0, r[0].0), (r[2].0, r[2].0)];
    assert_eq!(through_dictionary(&db, &ids).await, old);
    assert_eq!(checkpoint(&db).await, Some((1, T0)));
    assert!(canon::daily(store, at(T0 + 7 * DAY_MS + 1)).await.is_err());
    assert_eq!(
        canon::version(store).await.unwrap(),
        (3, Some(T0 + 7 * DAY_MS + 1))
    );
    assert_eq!(checkpoint(&db).await, Some((1, T0)));
    assert_eq!(canon::pending(store).await.unwrap(), Some((1, T0 + DAY_MS)));
    loader_right(&db, "GRANT").await;
    assert_eq!(
        canon::daily(store, at(T0 + 7 * DAY_MS + 2)).await.unwrap(),
        Daily::Reloaded {
            version: 4,
            changes: 1
        }
    );
    assert_eq!(rows_of(&db, 4).await, [(r[2].0, r[0].0)]);
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [(r[0].0, r[0].0), (r[1].0, r[0].0), (r[2].0, r[0].0)]
    );
    assert_eq!(checkpoint(&db).await, Some((4, T0 + 7 * DAY_MS + 2)));
    assert_eq!(canon::pending(store).await.unwrap(), None);
}

// Property: after a reload, the dictionary equals the registry at that reload, also when `relay_of_url` holds a row of
// a reload that failed and the registry undid that change since: the next version writes the address back to itself.
// Until then the loaded map equals the registry, so `daily` gives `Equal` and nothing is pending. Source of truth:
// the registry rows the test wrote, the dictionary read by `dictGetOrDefault`, the rows of the version read by SQL,
// and docs/spec/data.md#canonical (the map comes from the registry; the dictionary loads the newest row of each
// address).
#[tokio::test]
async fn reload_undoes_the_row_of_a_failed_reload() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let r = relays(&db, 4).await;
    let ids: Vec<u32> = r.iter().map(|x| x.0).collect();
    row_of_a_failed_reload(&db, &r).await;
    assert_eq!(
        canon::daily(store, at(T0 + 8 * DAY_MS)).await.unwrap(),
        Daily::Equal
    );
    assert_eq!(canon::pending(store).await.unwrap(), None);
    alias(&db, r[3], r[0], T0 + 9 * DAY_MS).await;
    assert_eq!(
        canon::daily(store, at(T0 + 14 * DAY_MS)).await.unwrap(),
        Daily::Reloaded {
            version: 3,
            changes: 1
        }
    );
    assert_eq!(rows_of(&db, 3).await, [(r[2].0, r[2].0), (r[3].0, r[0].0)]);
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [
            (r[0].0, r[0].0),
            (r[1].0, r[0].0),
            (r[2].0, r[2].0),
            (r[3].0, r[0].0)
        ]
    );
    assert_eq!(canon::pending(store).await.unwrap(), None);
}

// Property: an address that the registry changed again after a reload that failed (an alias of another relay, not
// the one of the failed version) differs from the loaded map and from the written one: the next version holds it in
// one row, and the reads apply the registry. Source of truth: as above.
#[tokio::test]
async fn reload_writes_once_an_address_that_differs_from_both_maps() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let r = relays(&db, 4).await;
    let ids: Vec<u32> = r.iter().map(|x| x.0).collect();
    row_of_a_failed_reload(&db, &r).await;
    alias(&db, r[2], r[3], T0 + 9 * DAY_MS).await;
    assert_eq!(
        canon::pending(store).await.unwrap(),
        Some((1, T0 + 9 * DAY_MS))
    );
    assert_eq!(
        canon::daily(store, at(T0 + 14 * DAY_MS)).await.unwrap(),
        Daily::Reloaded {
            version: 3,
            changes: 1
        }
    );
    assert_eq!(rows_of(&db, 3).await, [(r[2].0, r[3].0)]);
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [
            (r[0].0, r[0].0),
            (r[1].0, r[0].0),
            (r[2].0, r[3].0),
            (r[3].0, r[3].0)
        ]
    );
}

// Property: a map that could not load, here because its user may not read the table yet, is failed with the code of the engine;
// `doctor` names it as a problem, and a read of the map is an error, never a number. `load_again` tries it, and loads it once
// the cause is gone; then it changes nothing, and `doctor` has nothing to say. Source of truth: the grant that the test takes
// and gives, the code 497 (ACCESS_DENIED) of ClickHouse, docs/spec/data.md#map-load.
#[tokio::test]
async fn a_map_that_failed_is_loaded_again() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let map = format!("{}.relay_of_url", db.name());
    let run = async |sql: String| db.clickhouse().query_raw(&sql).execute().await.unwrap();
    run(format!(
        "INSERT INTO {map} (relay_url_id, relay_id, version) VALUES (7, 8, 1)"
    ))
    .await;
    run(format!("REVOKE SELECT ON {map} FROM canon_loader")).await;
    let named = async || -> Vec<(String, bool)> {
        // the owner, and the user of the collect service, where a person runs it
        let of = async |store: &bigbrotr_store::Store| -> Vec<(String, bool)> {
            let args = doctor::Args::waiting(Duration::ZERO);
            let doc = doctor::run_with(store, args).await.unwrap();
            let of_map = doc.findings.iter().filter(|f| f.key == "relay_map");
            of_map.map(|f| (f.detail.clone(), doc.ok)).collect()
        };
        let owner = of(store).await;
        assert_eq!(of(&db.store_as("collect").await).await, owner);
        owner
    };

    canon::load_again(store).await.unwrap_err();
    let found = named().await;
    assert!(
        matches!(&found[..], [(detail, false)] if detail.contains("(code 497)")),
        "{found:?}"
    );
    let read = db
        .clickhouse()
        .query("SELECT dictGet(relay_of_url_now, 'relay_id', toUInt64(7))");
    read.fetch_one::<u32>().await.unwrap_err();
    canon::load_again(store).await.unwrap_err();

    canon_loader(&db).await;
    assert!(canon::load_again(store).await.unwrap());
    assert!(!canon::load_again(store).await.unwrap());
    assert_eq!(through_dictionary(&db, &[7]).await, [(7, 8)]);
    assert_eq!(named().await, []);
}

// Property: the same row after the dictionary loaded it (an engine restart loads the newest row of each address, as
// `SYSTEM RELOAD DICTIONARY` does here): the reads apply the map of the reload that failed; the next `daily` finds that
// version loaded and writes it into the checkpoint with its own time, once, so the 7 days count from that step and a
// later `daily` keeps the time; `daily` and `pending` report the undo as waiting, and the reload that is due then
// loads the registry. Source of truth: as above, and trigger 1 of docs/spec/data.md#canonical (a daily step that finds
// the dictionary equal to the newest written version writes it with the time of the step).
#[tokio::test]
async fn reload_after_a_restart_loaded_the_row_of_a_failed_reload() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let r = relays(&db, 3).await;
    let ids: Vec<u32> = r.iter().map(|x| x.0).collect();
    row_of_a_failed_reload(&db, &r).await;
    db.clickhouse()
        .query_raw(&format!(
            "SYSTEM RELOAD DICTIONARY {}.relay_of_url_now",
            db.name()
        ))
        .execute()
        .await
        .unwrap();
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [(r[0].0, r[0].0), (r[1].0, r[0].0), (r[2].0, r[0].0)]
    );
    assert_eq!(checkpoint(&db).await, Some((1, T0)));
    assert_eq!(
        canon::daily(store, at(T0 + 9 * DAY_MS)).await.unwrap(),
        Daily::Pending {
            changes: 1,
            since_ms: T0 + 8 * DAY_MS
        }
    );
    assert_eq!(checkpoint(&db).await, Some((2, T0 + 9 * DAY_MS)));
    assert_eq!(
        canon::pending(store).await.unwrap(),
        Some((1, T0 + 8 * DAY_MS))
    );
    assert!(matches!(
        canon::daily(store, at(T0 + 16 * DAY_MS - 1)).await.unwrap(),
        Daily::Pending { .. }
    ));
    assert_eq!(checkpoint(&db).await, Some((2, T0 + 9 * DAY_MS)));
    assert_eq!(
        canon::daily(store, at(T0 + 16 * DAY_MS)).await.unwrap(),
        Daily::Reloaded {
            version: 3,
            changes: 1
        }
    );
    assert_eq!(rows_of(&db, 3).await, [(r[2].0, r[2].0)]);
    assert_eq!(checkpoint(&db).await, Some((3, T0 + 16 * DAY_MS)));
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [(r[0].0, r[0].0), (r[1].0, r[0].0), (r[2].0, r[2].0)]
    );
    assert_eq!(canon::pending(store).await.unwrap(), None);
}

/// The relays of `urls` in the registry, `active`, in the order of `urls`.
async fn relays_of(db: &TempDb, urls: &[&str]) -> Vec<RelayId> {
    let mut out = Vec::new();
    for u in urls {
        out.push(db.store().relay_id(&url(u), "operator").await.unwrap());
    }
    out
}

fn url(u: &str) -> RelayUrl {
    canonical(u).unwrap()
}

/// The alias columns of the registry row of `relay`: state, health, `alias_of`, `alias_method`, and `alias_at`,
/// `state_at` and `recheck_at` in ms.
type AliasRow = (
    String,
    String,
    Option<i32>,
    Option<String>,
    Option<i64>,
    i64,
    Option<i64>,
);

async fn alias_row(db: &TempDb, relay: RelayId) -> AliasRow {
    let r = db
        .postgres()
        .query_one(
            "SELECT state, health, alias_of, alias_method, floor(extract(epoch FROM alias_at) * 1000)::bigint, \
             floor(extract(epoch FROM state_at) * 1000)::bigint, \
             floor(extract(epoch FROM recheck_at) * 1000)::bigint FROM relay_url WHERE id = $1",
            &[&pg_id(relay)],
        )
        .await
        .unwrap();
    (
        r.get(0),
        r.get(1),
        r.get(2),
        r.get(3),
        r.get(4),
        r.get(5),
        r.get(6),
    )
}

/// The log rows of `relay` as (time in ms, from_state, to_state, health, alias_of, reason), oldest first.
type LogRow = (
    i64,
    Option<String>,
    String,
    Option<String>,
    Option<i32>,
    String,
);

async fn log_rows(db: &TempDb, relay: RelayId) -> Vec<LogRow> {
    db.postgres()
        .query(
            "SELECT floor(extract(epoch FROM at) * 1000)::bigint, from_state, to_state, health, alias_of, reason \
             FROM relay_state_log WHERE relay_url_id = $1 ORDER BY at",
            &[&pg_id(relay)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)))
        .collect()
}

/// The log row of the entry of a listed URL, from the registry row it had before any decision: from no state to
/// `active` with health `unknown`, reason `listed` (docs/spec/data.md#relays, docs/spec/census.md#scope). The store
/// takes its time from the wall clock, so it is later than every time of the clock of a test here.
fn entry(entered: &AliasRow) -> LogRow {
    (
        entered.5,
        None,
        "active".to_owned(),
        Some("unknown".to_owned()),
        None,
        "listed".to_owned(),
    )
}

/// Every row of `relay` and `relay_state_log` as JSON text, in key order: what "changes nothing" compares.
async fn registry_text(db: &TempDb) -> Vec<String> {
    let mut out = Vec::new();
    for sql in [
        "SELECT row_to_json(r)::text FROM relay_url r ORDER BY id",
        "SELECT row_to_json(l)::text FROM relay_state_log l ORDER BY relay_url_id, at",
    ] {
        for r in db.postgres().query(sql, &[]).await.unwrap() {
            out.push(r.get(0));
        }
    }
    out
}

fn pg_id(r: RelayId) -> i32 {
    i32::try_from(r.0).unwrap()
}

// Property: `alias(A, B)` writes the registry alone: A is `alias` of B with `alias_method = operator`, `alias_at` and
// `state_at` at the time of the clock, health `unknown`, and one log row `operator` from `active` beside the row of
// its entry; `relay_of_url` does not change. The next `daily`, one day after the last reload, writes version 2 with A
// -> B in one row (trigger 4), version 1 stays, the dictionary applies it, and the step after it finds the map equal.
// A later import decision within the 7 days waits: only a decision of the user newer than the loaded version reloads
// early. Source of truth: the rows read by SQL and through the dictionary, docs/spec/census.md#life-cycle (the row of
// `relay alias --of`) and docs/spec/data.md#canonical (trigger 4; every version stays).
#[tokio::test]
async fn alias_writes_version() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let r = relays_of(
        &db,
        &[
            "wss://h.example.com",
            "wss://h.example.com/a",
            "wss://h.example.com/x",
            "wss://h.example.com/y",
            "wss://h.example.com/z",
        ],
    )
    .await;
    let (b, a, x, y, z) = (r[0], r[1], r[2], r[3], r[4]);
    alias(&db, x, y, T0 - DAY_MS).await;
    assert!(matches!(
        canon::daily(store, at(T0)).await.unwrap(),
        Daily::Reloaded { version: 1, .. }
    ));
    let entered = entry(&alias_row(&db, a).await);
    let clock = Manual::new(T0 + DAY_MS);
    let decided = canon::alias(
        &co,
        &url("wss://h.example.com/a"),
        &url("wss://h.example.com"),
        &clock,
    )
    .await
    .unwrap();
    assert_eq!(
        decided,
        Decision::Written {
            relay: a,
            was: RelayState::Active
        }
    );
    assert_eq!(decided.exit_code(), 0);
    assert_eq!(
        alias_row(&db, a).await,
        (
            "alias".to_owned(),
            "unknown".to_owned(),
            Some(pg_id(b)),
            Some("operator".to_owned()),
            Some(T0 + DAY_MS),
            T0 + DAY_MS,
            None
        )
    );
    assert_eq!(
        log_rows(&db, a).await,
        [
            (
                T0 + DAY_MS,
                Some("active".to_owned()),
                "alias".to_owned(),
                Some("unknown".to_owned()),
                Some(pg_id(b)),
                "operator".to_owned()
            ),
            entered
        ]
    );
    assert_eq!(canon::version(store).await.unwrap(), (1, Some(T0)));
    assert_eq!(
        canon::daily(store, at(T0 + DAY_MS + 1)).await.unwrap(),
        Daily::Reloaded {
            version: 2,
            changes: 1
        }
    );
    assert_eq!(rows_of(&db, 1).await, [(x.0, y.0)]);
    assert_eq!(rows_of(&db, 2).await, [(a.0, b.0)]);
    let ids: Vec<u32> = r.iter().map(|v| v.0).collect();
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [(b.0, b.0), (a.0, b.0), (x.0, y.0), (y.0, y.0), (z.0, z.0)]
    );
    assert_eq!(
        canon::daily(store, at(T0 + 2 * DAY_MS)).await.unwrap(),
        Daily::Equal
    );
    alias(&db, z, y, T0 + 2 * DAY_MS).await;
    assert_eq!(
        canon::daily(store, at(T0 + 3 * DAY_MS)).await.unwrap(),
        Daily::Pending {
            changes: 1,
            since_ms: T0 + 2 * DAY_MS
        }
    );
}

// Property (case table): a decision outside the rules changes no row of `relay` and `relay_state_log` and gives exit
// 2: another host, another port, the ports of a scheme pair that are not the default ones, a `ws` target for the
// `wss` address of a pair, an alias as target, the address as its own target, an address that is an alias or
// `blocked`, and `unalias` of a relay that is no alias; a URL that the registry does not hold, as address or as
// target, gives exit 4. `ws://h` and `ws://h/x` to `wss://h` pass, and so does a `dormant` address. Source of truth:
// docs/spec/census.md#scheme-pair and the cases of `cycle::operator_alias_pair` (docs/spec/census.md#exit-tests), the
// transition table of docs/spec/census.md#life-cycle, docs/spec/cli.md#relay (exit 2, exit 4).
#[tokio::test]
async fn alias_refusals() {
    let db = TempDb::new().await;
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let urls = [
        "wss://h.example.com",
        "wss://h.example.com/p",
        "wss://g.example.com",
        "wss://h.example.com:444",
        "ws://h.example.com",
        "ws://h.example.com/x",
        "ws://h.example.com:8080",
        "wss://h.example.com:8443",
        "ws://h.example.com:443",
        "wss://h.example.com/al",
        "wss://h.example.com/b",
        "wss://h.example.com/d",
    ];
    let r = relays_of(&db, &urls).await;
    alias(&db, r[9], r[0], T0 - DAY_MS).await;
    for (relay, state) in [(r[10], "excluded"), (r[11], "dormant")] {
        db.postgres()
            .execute(
                "UPDATE relay_url SET state = $2 WHERE id = $1",
                &[&pg_id(relay), &state],
            )
            .await
            .unwrap();
    }
    let clock = Manual::new(T0);
    let unknown = "wss://h.example.com/unknown";
    let refused = Decision::Refused;
    let cases = [
        (
            "wss://h.example.com/p",
            "wss://g.example.com",
            refused(Refusal::Scope),
        ),
        (
            "wss://h.example.com/p",
            "wss://h.example.com:444",
            refused(Refusal::Scope),
        ),
        (
            "ws://h.example.com:8080",
            "wss://h.example.com:8443",
            refused(Refusal::Scope),
        ),
        (
            "ws://h.example.com:443",
            "wss://h.example.com",
            refused(Refusal::Scope),
        ),
        (
            "wss://h.example.com",
            "ws://h.example.com",
            refused(Refusal::Reversed),
        ),
        (
            "wss://h.example.com/p",
            "wss://h.example.com/al",
            refused(Refusal::TargetAlias),
        ),
        (
            "wss://h.example.com/p",
            "wss://h.example.com/p",
            refused(Refusal::Same),
        ),
        (
            "wss://h.example.com/al",
            "wss://h.example.com",
            refused(Refusal::State(RelayState::Alias)),
        ),
        (
            "wss://h.example.com/b",
            "wss://h.example.com",
            refused(Refusal::State(RelayState::Excluded)),
        ),
        (
            unknown,
            "wss://h.example.com",
            Decision::NoRelay(url(unknown)),
        ),
        (
            "wss://h.example.com/p",
            unknown,
            Decision::NoRelay(url(unknown)),
        ),
    ];
    let before = registry_text(&db).await;
    for (address, target, want) in cases {
        let got = canon::alias(&co, &url(address), &url(target), &clock)
            .await
            .unwrap();
        let exit = if matches!(want, Decision::NoRelay(_)) {
            4
        } else {
            2
        };
        assert_eq!(
            (&got, got.exit_code()),
            (&want, exit),
            "{address} --of {target}"
        );
        assert_eq!(registry_text(&db).await, before, "{address} --of {target}");
    }
    for (address, want, exit) in [
        (
            "wss://h.example.com/p",
            refused(Refusal::State(RelayState::Active)),
            2,
        ),
        (unknown, Decision::NoRelay(url(unknown)), 4),
    ] {
        let got = canon::unalias(&co, &url(address), &clock).await.unwrap();
        assert_eq!((&got, got.exit_code()), (&want, exit), "{address} --none");
        assert_eq!(registry_text(&db).await, before, "{address} --none");
    }
    for (i, address, was) in [
        (4, "ws://h.example.com", RelayState::Active),
        (5, "ws://h.example.com/x", RelayState::Active),
        (11, "wss://h.example.com/d", RelayState::Dormant),
    ] {
        clock.set(clock.now() + 1);
        assert_eq!(
            canon::alias(&co, &url(address), &url("wss://h.example.com"), &clock)
                .await
                .unwrap(),
            Decision::Written { relay: r[i], was },
            "{address}"
        );
        assert_eq!(alias_row(&db, r[i]).await.2, Some(pg_id(r[0])), "{address}");
    }
}

/// `alias` and `unalias` of the user on the URLs given, at the time of `clock`, each written.
async fn decide(co: &Coordination, clock: &Manual, steps: &[(&str, Option<&str>)]) {
    for &(address, target) in steps {
        clock.set(clock.now() + 1_000);
        let decided = match target {
            Some(t) => canon::alias(co, &url(address), &url(t), clock).await,
            None => canon::unalias(co, &url(address), clock).await,
        };
        assert!(
            matches!(decided, Ok(Decision::Written { .. })),
            "{address} {target:?}: {decided:?}"
        );
    }
}

/// The rows and the checksums of `copy_changes`: the rows (count and the sum of their hashes) and the checksum of each
/// active part, so a rewrite of a part shows even with the same rows.
async fn copies_sums(db: &TempDb) -> ((u64, u64), Vec<(String, String)>) {
    let ch = db.clickhouse();
    let rows = ch
        .query("SELECT count(), sum(cityHash64(*)) FROM copy_changes")
        .fetch_one()
        .await
        .unwrap();
    let parts = ch
        .query(
            "SELECT name, hash_of_all_files FROM system.parts WHERE database = currentDatabase() \
             AND table = 'copy_changes' AND active ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    (rows, parts)
}

// Property: a decision about the target of an alias moves the alias with it and never rewrites its `alias_of`: with C
// an alias of A, `alias(A, B)` maps C -> B and C keeps `alias_of = A`; `unalias(A)` makes A `active` with health
// `unknown` and `recheck_at` at the time of the decision, and maps C -> A again. Two steps deep: after o -> r, r -> t,
// t -> u, o counts under u; `unalias(r)` makes o count under r. Each map comes from the next `daily` inside the 7 days
// (trigger 4), and `copy_changes` keeps the same rows and the same part checksums through it all. The entry row of each
// relay is later than every decision here (`entry`): the map follows the decisions alone. Source of truth: the
// expected maps written here from the rule of docs/spec/data.md#canonical (follow `alias_of` to the first relay that
// is not an alias), the example of docs/spec/census.md#alias-test, the cases of `cycle::operator_alias_pair`, and the
// rows of `copy_changes` read before and after.
#[tokio::test]
async fn chain_after_decision() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let names = ["a", "b", "c", "o", "r", "t", "u"];
    let urls: Vec<String> = names
        .iter()
        .map(|n| format!("wss://h.example.com/{n}"))
        .collect();
    let refs: Vec<&str> = urls.iter().map(String::as_str).collect();
    let r = relays_of(&db, &refs).await;
    let ids: Vec<u32> = r.iter().map(|v| v.0).collect();
    let u = |n: &str| format!("wss://h.example.com/{n}");
    let id = |n: &str| r[names.iter().position(|x| *x == n).unwrap()].0;
    let mut epoch = testkit::epoch(1);
    for (k, e) in synthetic(20).iter().enumerate() {
        epoch.push(copy(e, r[k % r.len()]), Seen::New);
    }
    testkit::seal(&mut epoch, T0, T0 - 1_000);
    db.writer().await.commit(&epoch).await.unwrap();
    db.clickhouse()
        .query("OPTIMIZE TABLE copy_changes FINAL")
        .execute()
        .await
        .unwrap();
    let sums = copies_sums(&db).await;
    let clock = Manual::new(T0);
    let mut day = T0;
    // The map after the next `daily`: (address, canonical) for each address that is not its own.
    let mut step = async |decisions: &[(&str, Option<&str>)], want: &[(&str, &str)]| {
        let owned: Vec<(String, Option<String>)> =
            decisions.iter().map(|(a, t)| (u(a), t.map(u))).collect();
        let steps: Vec<(&str, Option<&str>)> = owned
            .iter()
            .map(|(a, t)| (a.as_str(), t.as_deref()))
            .collect();
        // The decisions come after the last `daily`, as a user's do.
        clock.set(day);
        decide(&co, &clock, &steps).await;
        day += 1_000_000;
        assert!(
            matches!(
                canon::daily(store, at(day)).await.unwrap(),
                Daily::Reloaded { .. }
            ),
            "{decisions:?}"
        );
        let mut map: Vec<(u32, u32)> = ids.iter().map(|&x| (x, x)).collect();
        for (address, canonical) in want {
            let a = id(address);
            map.iter_mut().find(|(x, _)| *x == a).unwrap().1 = id(canonical);
        }
        assert_eq!(through_dictionary(&db, &ids).await, map, "{decisions:?}");
    };
    step(&[("c", Some("a"))], &[("c", "a")]).await;
    step(&[("a", Some("b"))], &[("c", "b"), ("a", "b")]).await;
    step(&[("a", None)], &[("c", "a")]).await;
    step(
        &[("o", Some("r")), ("r", Some("t")), ("t", Some("u"))],
        &[("c", "a"), ("o", "u"), ("r", "u"), ("t", "u")],
    )
    .await;
    step(&[("r", None)], &[("c", "a"), ("o", "r"), ("t", "u")]).await;
    let a = r[0];
    let undone = alias_row(&db, a).await;
    assert_eq!(
        (undone.0.as_str(), undone.1.as_str(), undone.2),
        ("active", "unknown", None)
    );
    // The undo of A was the third decision, 2,001 s on the clock of the test: the time of `recheck_at`, and of the
    // newest log row of the user's decisions about A (reason `operator`, docs/spec/census.md#life-cycle).
    let log = log_rows(&db, a).await;
    let logged = log.iter().rfind(|l| l.5 == "operator").map(|l| l.0);
    assert_eq!(
        (undone.6, logged),
        (Some(T0 + 2_001_000), Some(T0 + 2_001_000))
    );
    assert_eq!(alias_row(&db, r[2]).await.2, Some(pg_id(a)));
    assert_eq!(alias_row(&db, r[3]).await.2, Some(pg_id(r[4])));
    assert_eq!(copies_sums(&db).await, sums);
}

// Property: a cycle of 2 and a chain of 9 steps, written as import decisions, map each of their broken addresses to
// itself in the dictionary, and `Chains` names exactly those addresses with their URLs; the addresses 8 steps or less from
// the end of the chain resolve. While no alias changes it reads none again: a URL that this test changes under it stays
// as it was read. After the user's `unalias` of one address of the cycle it names only the start of the chain, with the
// URL of now; after another target of one alias, which leaves their number, none. Source of truth: the rule of docs/spec/data.md#canonical ("at most 8 steps; a longer
// chain or a cycle maps the address to itself"), the URLs written here.
#[tokio::test]
async fn cycle_maps_to_self() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let urls: Vec<String> = ["x", "y"]
        .into_iter()
        .map(str::to_owned)
        .chain((0..10).map(|i| format!("c{i}")))
        .map(|n| format!("wss://h.example.com/{n}"))
        .collect();
    let refs: Vec<&str> = urls.iter().map(String::as_str).collect();
    let r = relays_of(&db, &refs).await;
    let (x, y, c) = (r[0], r[1], &r[2..]);
    alias(&db, x, y, T0 - DAY_MS).await;
    alias(&db, y, x, T0 - DAY_MS).await;
    for i in 0..9 {
        alias(&db, c[i], c[i + 1], T0 - DAY_MS).await;
    }
    assert!(matches!(
        canon::daily(store, at(T0)).await.unwrap(),
        Daily::Reloaded { version: 1, .. }
    ));
    let ids: Vec<u32> = r.iter().map(|v| v.0).collect();
    let mut want: Vec<(u32, u32)> = ids.iter().map(|&v| (v, v)).collect();
    for i in 1..9 {
        want[2 + i].1 = c[9].0;
    }
    assert_eq!(through_dictionary(&db, &ids).await, want);
    let mut chains = canon::Chains::default();
    let want = [
        (x.0, refs[0].to_owned()),
        (y.0, refs[1].to_owned()),
        (c[0].0, refs[2].to_owned()),
    ];
    assert_eq!(chains.broken(store).await.unwrap(), want);
    let moved = "wss://h.example.com/moved".to_owned();
    db.postgres()
        .execute(
            "UPDATE relay_url SET url = $1 WHERE id = $2",
            &[&moved, &pg_id(c[0])],
        )
        .await
        .unwrap();
    assert_eq!(chains.broken(store).await.unwrap(), want);
    let clock = Manual::new(T0 + DAY_MS);
    assert!(matches!(
        canon::unalias(&co, &url(refs[0]), &clock).await.unwrap(),
        Decision::Written { .. }
    ));
    assert_eq!(chains.broken(store).await.unwrap(), [(c[0].0, moved)]);
    alias(&db, c[1], c[9], T0 - DAY_MS).await;
    assert_eq!(chains.broken(store).await.unwrap(), []);
}

// Property: a decision of the user that the loaded version does not hold reloads at the next `daily` also when that
// step first finds the version loaded outside `reload` and writes the checkpoint with its own time: the decision is
// newer than the time at which the loaded version was computed. Here a reload refused by `canon_loader` writes version
// 2 for a first decision; a second decision follows; ClickHouse loads version 2 (as at its start); the next `daily`
// writes the checkpoint 2 and reloads the second decision as version 3. Source of truth: the decisions and the
// dictionary read here, trigger 4 of docs/spec/data.md#canonical (an operator decision takes effect at the next day
// pass).
#[tokio::test]
async fn decision_after_the_loaded_version() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let names = [
        "wss://h.example.com",
        "wss://h.example.com/a",
        "wss://h.example.com/c",
        "wss://h.example.com/x",
    ];
    let r = relays_of(&db, &names).await;
    alias(&db, r[3], r[0], T0 - DAY_MS).await;
    assert!(matches!(
        canon::daily(store, at(T0)).await.unwrap(),
        Daily::Reloaded { version: 1, .. }
    ));
    let clock = Manual::new(T0 + DAY_MS);
    decide(&co, &clock, &[(names[1], Some(names[0]))]).await;
    loader_right(&db, "REVOKE").await;
    assert!(canon::daily(store, at(T0 + 2 * DAY_MS)).await.is_err());
    loader_right(&db, "GRANT").await;
    clock.set(T0 + 3 * DAY_MS);
    decide(&co, &clock, &[(names[2], Some(names[0]))]).await;
    db.clickhouse()
        .query_raw(&format!(
            "SYSTEM RELOAD DICTIONARY {}.relay_of_url_now",
            db.name()
        ))
        .execute()
        .await
        .unwrap();
    assert_eq!(
        canon::daily(store, at(T0 + 4 * DAY_MS)).await.unwrap(),
        Daily::Reloaded {
            version: 3,
            changes: 1
        }
    );
    assert_eq!(checkpoint(&db).await, Some((3, T0 + 4 * DAY_MS)));
    let ids: Vec<u32> = r.iter().map(|v| v.0).collect();
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [
            (ids[0], ids[0]),
            (ids[1], ids[0]),
            (ids[2], ids[0]),
            (ids[3], ids[0])
        ]
    );
}

/// The other sessions of the database of `db` that wait on a lock.
async fn waiting(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() \
             AND wait_event_type = 'Lock'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

// Property (race: another decision about the target in flight): `alias` locks the target row and reads it again. A
// session of the test makes the target an alias and holds its row; `alias` waits on that row, and after the commit it
// reads the target as an alias and writes nothing (exit 2). A read of the target before its lock would write an alias
// of an alias. Source of truth: docs/spec/census.md#alias-test ("the change runs in one transaction that locks the
// reference or target row and reads it again"), `pg_stat_activity` (the decision waits on a lock), the rows read by
// SQL.
#[tokio::test]
async fn alias_reads_the_target_again() {
    let db = TempDb::new().await;
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let r = relays_of(
        &db,
        &[
            "wss://h.example.com",
            "wss://h.example.com/a",
            "wss://h.example.com/t",
        ],
    )
    .await;
    let before = alias_row(&db, r[1]).await;
    let (held, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    held.batch_execute(&format!(
        "BEGIN; UPDATE relay_url SET state = 'alias', alias_of = {} WHERE id = {}",
        pg_id(r[0]),
        pg_id(r[2])
    ))
    .await
    .unwrap();
    let clock = Manual::new(T0);
    let (address, target) = (url("wss://h.example.com/a"), url("wss://h.example.com/t"));
    let mut call = pin!(canon::alias(&co, &address, &target, &clock));
    // A bound on the wait, so a decision that never waits fails the test and never hangs it.
    tokio::time::timeout(Duration::from_secs(1_800), async {
        loop {
            tokio::select! {
                got = call.as_mut() => panic!("the decision ended before it waited: {got:?}"),
                n = waiting(&db) => if n > 0 { break },
            }
        }
    })
    .await
    .unwrap();
    held.batch_execute("COMMIT").await.unwrap();
    let got = call.await.unwrap();
    assert_eq!(
        (&got, got.exit_code()),
        (&Decision::Refused(Refusal::TargetAlias), 2)
    );
    assert_eq!(alias_row(&db, r[1]).await, before);
    assert_eq!(log_rows(&db, r[1]).await, [entry(&before)]);
    assert_eq!(alias_row(&db, r[2]).await.2, Some(pg_id(r[0])));
}

// Property (restricted: PostgreSQL refuses the log row): a decision is one transaction: with every insert into
// `relay_state_log` refused, `alias` and `unalias` return the error and leave every row of `relay` and
// `relay_state_log` as it was; once inserts pass again, the same decisions are written. Source of truth: the refusal
// trigger of the test kit, the rows read by SQL, docs/spec/data.md#postgresql ("everything that must change together,
// in one transaction").
#[tokio::test]
async fn refused_log_row_writes_nothing() {
    let db = TempDb::new().await;
    let co = Coordination::connect(&db.postgres_url()).await.unwrap();
    let urls = [
        "wss://h.example.com",
        "wss://h.example.com/a",
        "wss://h.example.com/i",
    ];
    let r = relays_of(&db, &urls).await;
    alias(&db, r[2], r[0], T0 - DAY_MS).await;
    let clock = Manual::new(T0);
    let before = registry_text(&db).await;
    db.refuse_insert_postgres("relay_state_log").await;
    assert!(
        canon::alias(&co, &url(urls[1]), &url(urls[0]), &clock)
            .await
            .is_err()
    );
    assert!(canon::unalias(&co, &url(urls[2]), &clock).await.is_err());
    assert_eq!(registry_text(&db).await, before);
    db.allow_insert_postgres("relay_state_log").await;
    decide(&co, &clock, &[(urls[1], Some(urls[0])), (urls[2], None)]).await;
    assert_eq!(alias_row(&db, r[1]).await.2, Some(pg_id(r[0])));
    assert_eq!(alias_row(&db, r[2]).await.0, "active");
}
