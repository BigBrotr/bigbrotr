//! The proof of the dedupe map beside an import (docs/spec/collect.md#proven-ranges): the tick of the flow, the import
//! writer and the admission stage on the engines of compose.yaml.

use std::num::NonZeroU16;

use bigbrotr_core::permit::{Pool as Permits, PoolKind};
use bigbrotr_core::{Event, EventId, KindPolicy, Level, Method, Received, SessionId, verify};
use bigbrotr_store::dedupe::{Seen, load_live, open_window, settle_window};
use bigbrotr_store::writer::{Block, Checkpoint};

use super::*;

/// The body of `e`, as an import reads it.
fn block(e: &Event) -> Block {
    let raw = e.to_json();
    let len = u64::try_from(raw.len()).unwrap();
    let copy = Received {
        relay: RelayId(1),
        session: SessionId(1),
        method: Method::Import,
        raw: raw.into(),
        recv_ms: 0,
        permit: Permits::new(len, 0, 0)
            .try_take(PoolKind::Live, len)
            .unwrap(),
    };
    let policy = KindPolicy::all(Level::Full);
    let mut block = Block::default();
    block.push_body(&verify::admit(&copy, &policy, 512 << 10, |_| None).unwrap());
    block
}

// Property: an import beside collect never makes collect write a body twice. The import stores a body in the live range
// and one in an open window, both proven before it, and waits for two ticks first; the copies of both from a relay then
// find no proof, the fallback read finds the bodies, and `events` has one row of each. The proof is gone from the first
// tick on, before the `governor` row of that tick; after the import a tick and the loads prove both ranges again. Source of
// truth: docs/spec/collect.md#proven-ranges ("An import beside collect"); `events` by SQL with its merges stopped, so a
// second body would be a second row. Race: the copies come while the import still runs. Restricted: the stage and the
// loads run as the SQL user `collect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_ends_the_proof() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query("SYSTEM STOP MERGES events")
        .execute()
        .await
        .unwrap();
    let (mut role, net) = super::dedupe::live_role(&db, Arc::new(store_chain::Wall)).await;
    let _lock = db.store().collect_lock().await.unwrap();
    let store = db.store_as("collect").await;
    let old_s = wall_s() - 40 * 86_400;
    let range = (old_s, old_s + 60);
    let imported = [
        synthetic_at(1, wall_s()).remove(0),
        synthetic_at(1, old_s).remove(0),
    ];
    let lacks = |map: &admit::SharedMap| {
        let map = admit::read_map(map);
        [wall_s(), old_s].map(|at| map.lookup(&EventId([7; 32]), at))
    };
    let map = Arc::clone(&role.map);
    load_live(&store, &map, now_ms()).await.unwrap();
    let opened = open_window(&store, &map, range, &[], true, 8).await;
    let window = opened.unwrap().window;
    let mut at = SystemTime::now();
    role.tick(at).await;
    assert_eq!(lacks(&map), [Seen::New; 2]);

    let first = Checkpoint::new();
    let run = db.store().import(NonZeroU16::MIN, &first).await.unwrap();
    let run = Arc::new(run);
    let blocks = {
        let (run, blocks) = (Arc::clone(&run), imported.each_ref().map(block));
        tokio::spawn(async move {
            for block in blocks {
                run.block(block, |_| Checkpoint::new()).await.unwrap();
            }
        })
    };
    let bodies = async || -> u64 {
        let sql = "SELECT count() FROM events";
        db.clickhouse().query(sql).fetch_one().await.unwrap()
    };
    let first_wait = tokio::time::Instant::now();
    while !blocks.is_finished() {
        assert!(first_wait.elapsed() < DEADLINE, "the import still waits");
        if bodies().await > 0 {
            assert_eq!(lacks(&map), [Seen::Unsure; 2]);
        }
        at += Duration::from_secs(10);
        role.tick(at).await;
        assert_eq!(lacks(&map), [Seen::Unsure; 2]);
    }
    blocks.await.unwrap();
    assert_eq!(bodies().await, 2);
    for (n, e) in imported.iter().enumerate() {
        net.publish(0, e.clone());
        let tally = role.tally.clone();
        reached("the copy reaches the chain", || async {
            tally.copies() == u64::try_from(n + 1).unwrap()
        })
        .await;
    }

    Arc::into_inner(run).unwrap().finish().await.unwrap();
    role.tick(at + Duration::from_secs(10)).await;
    assert_eq!(lacks(&map), [Seen::Unsure; 2]);
    assert!(
        !admit::read_map(&map).unsettled(window),
        "the live range first"
    );
    load_live(&store, &map, now_ms()).await.unwrap();
    assert!(admit::read_map(&map).unsettled(window));
    settle_window(&store, &map, window, 8).await.unwrap();
    assert_eq!(lacks(&map), [Seen::New; 2]);
    role.stop().await;
    assert_eq!(bodies().await, 2, "a body written again");
    let sighted: u64 = db
        .clickhouse()
        .query("SELECT uniqExact(id) FROM sightings")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(sighted, 2);
}
