//! The relay map on the engines of compose.yaml (docs/spec/data.md#canonical). The expected maps are written here from
//! the rule of that section, never read from `canon`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Admitted, admit};
use bigbrotr_core::{Event, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::canon::{self, Change, Daily, RegistryRow};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};

const DAY_MS: i64 = 86_400_000;
/// 2026-12-01 00:00 UTC.
const T0: i64 = 1_796_083_200_000;

fn copy(e: &Event, relay: RelayId) -> Admitted {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let r = Received {
        relay,
        session: SessionId(1_000),
        method: Method::Req,
        raw: raw.into(),
        recv_ms: T0,
        permit: Pool::new(len, 0, 0).try_take(PoolKind::Live, len).unwrap(),
    };
    admit(&r, &KindPolicy::all(Level::Full), 1 << 20, |_| None).unwrap()
}

/// The user that the dictionary `canon` logs in as (docs/spec/security.md#secrets), made by SQL on the test engine:
/// no password, local only, `SELECT` on the map table of this database only.
async fn canon_loader(db: &TempDb) {
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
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

/// Makes `relay` an alias of `of` in the registry, with its change of state at `at_ms`.
async fn alias(db: &TempDb, relay: RelayId, of: RelayId, at_ms: i64) {
    db.postgres()
        .execute(
            "UPDATE relay SET state = 'alias', alias_of = $2, alias_method = 'operator', \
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
            "UPDATE relay SET state = 'active', alias_of = NULL, alias_method = NULL, \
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
        "{verb} SELECT ON {}.relay_canon {} canon_loader",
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
/// the right comes back and the registry undoes the alias of `r[2]` at day 8: `relay_canon` keeps a row that neither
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

/// The rows of `version` in `relay_canon`: address and canonical relay, each row of the table, by address.
async fn rows_of(db: &TempDb, version: u32) -> Vec<(u32, u32)> {
    db.clickhouse()
        .query("SELECT relay, canonical FROM relay_canon WHERE version = ? ORDER BY relay")
        .bind(version)
        .fetch_all()
        .await
        .unwrap()
}

/// The canonical relay of each address through the dictionary, as every read applies it.
async fn through_dictionary(db: &TempDb, relays: &[u32]) -> Vec<(u32, u32)> {
    db.clickhouse()
        .query(&format!(
            "SELECT r, dictGetOrDefault('{}.canon', 'canonical', toUInt64(r), r) FROM \
             (SELECT arrayJoin(CAST(? AS Array(UInt32))) AS r) ORDER BY r",
            db.name()
        ))
        .bind(relays)
        .fetch_all()
        .await
        .unwrap()
}

// Property: with no alias in the registry and an empty `relay_canon`, the map is the identity: `dictGetOrDefault`
// gives each of 100 relays itself, `daily` reloads nothing and nothing is pending, and `bb.sighting` counts per
// address equal the raw `sightings` counts (a test database holds the view as `bb_sighting`). Source of truth: the relay ids of the registry and the rows the writer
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
        .query_raw(&format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()))
        .execute()
        .await
        .unwrap();
    let ids: Vec<u32> = relays.iter().map(|r| r.0).collect();
    let identity: Vec<(u32, u32)> = ids.iter().map(|&r| (r, r)).collect();
    assert_eq!(through_dictionary(&db, &ids).await, identity);
    let view: Vec<(String, u64)> = db
        .clickhouse()
        .query("SELECT relay_url, count() FROM bb_sighting GROUP BY relay_url ORDER BY relay_url")
        .fetch_all()
        .await
        .unwrap();
    let raw: Vec<(String, u64)> = db
        .clickhouse()
        .query(
            "SELECT r.url, count() FROM (SELECT DISTINCT id, relay, method, src FROM sightings) AS s \
             JOIN relays AS r ON r.id = s.relay GROUP BY r.url ORDER BY r.url",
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

// Property: two reloads write versions 1 and 2; after `OPTIMIZE TABLE relay_canon FINAL` every row stays, the map at
// version 1 (`argMax(canonical, version)` over `version <= 1`) is the first map, and the dictionary, loaded through
// `canon_loader`, gives the second. Source of truth: the maps written by the test, and docs/spec/data.md#canonical
// (a plain MergeTree keeps every version).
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
    assert_eq!(
        canon::reload(store, &[], "operator", T0 + 2 * DAY_MS)
            .await
            .unwrap(),
        2
    );
    assert_eq!(canon::version(store).await.unwrap(), (2, Some(T0 + DAY_MS)));
    let ch = db.clickhouse();
    ch.query("OPTIMIZE TABLE relay_canon FINAL")
        .execute()
        .await
        .unwrap();
    let rows: Vec<(u32, u32, u32)> = ch
        .query("SELECT relay, canonical, version FROM relay_canon ORDER BY relay, version")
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
        .query("SELECT relay, argMax(canonical, version) FROM relay_canon WHERE version <= 1 GROUP BY relay ORDER BY relay")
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
// 2 days later leaves the dictionary as it is and `pending` gives 1 change since the time of that change; at day 7
// after the reload, `daily` reloads it as version 2. Source of truth: the registry rows the test wrote and the
// trigger of docs/spec/data.md#canonical (the last reload at least 7 days old).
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
// on the old map, and the next `daily` and `pending` report its changes as waiting; after the grant the next due reload
// applies them. Source of truth: the registry rows the test wrote, the dictionary read by `dictGetOrDefault`, and
// docs/spec/data.md#canonical (a change waits until a reload loads it).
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
    assert_eq!(
        canon::daily(store, at(T0 + 7 * DAY_MS + 1)).await.unwrap(),
        Daily::Pending {
            changes: 1,
            since_ms: T0 + DAY_MS
        }
    );
    assert_eq!(canon::pending(store).await.unwrap(), Some((1, T0 + DAY_MS)));
    loader_right(&db, "GRANT").await;
    assert_eq!(
        canon::daily(store, at(T0 + 14 * DAY_MS)).await.unwrap(),
        Daily::Reloaded {
            version: 3,
            changes: 1
        }
    );
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [(r[0].0, r[0].0), (r[1].0, r[0].0), (r[2].0, r[0].0)]
    );
    assert_eq!(canon::pending(store).await.unwrap(), None);
}

// Property: after a reload, the dictionary equals the registry at that reload, also when `relay_canon` holds a row of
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

// Property: the same row after the dictionary loaded it (an engine restart loads the newest row of each address, as
// `SYSTEM RELOAD DICTIONARY` does here): the reads apply the map of the reload that failed, `daily` and `pending`
// report the undo as waiting, and the reload that is due loads the registry. Source of truth: as above.
#[tokio::test]
async fn reload_after_a_restart_loaded_the_row_of_a_failed_reload() {
    let db = TempDb::new().await;
    canon_loader(&db).await;
    let store = db.store();
    let r = relays(&db, 3).await;
    let ids: Vec<u32> = r.iter().map(|x| x.0).collect();
    row_of_a_failed_reload(&db, &r).await;
    db.clickhouse()
        .query_raw(&format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()))
        .execute()
        .await
        .unwrap();
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [(r[0].0, r[0].0), (r[1].0, r[0].0), (r[2].0, r[0].0)]
    );
    assert_eq!(
        canon::daily(store, at(T0 + 9 * DAY_MS)).await.unwrap(),
        Daily::Pending {
            changes: 1,
            since_ms: T0 + 8 * DAY_MS
        }
    );
    assert_eq!(
        canon::pending(store).await.unwrap(),
        Some((1, T0 + 8 * DAY_MS))
    );
    assert_eq!(
        canon::daily(store, at(T0 + 14 * DAY_MS)).await.unwrap(),
        Daily::Reloaded {
            version: 3,
            changes: 1
        }
    );
    assert_eq!(rows_of(&db, 3).await, [(r[2].0, r[2].0)]);
    assert_eq!(
        through_dictionary(&db, &ids).await,
        [(r[0].0, r[0].0), (r[1].0, r[0].0), (r[2].0, r[2].0)]
    );
    assert_eq!(canon::pending(store).await.unwrap(), None);
}
