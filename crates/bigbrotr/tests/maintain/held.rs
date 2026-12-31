//! The ticks of maintain beside a ClickHouse that is held, not stopped. A module of
//! `crates/bigbrotr/src/maintain/tick/tests.rs`, in a file of `tests/` because its way to the engine opens sockets, and
//! under `src` only `net::dial` opens one (docs/spec/census.md#dial-guard, `dial::only_dial_opens_sockets`).

use bigbrotr_store::testkit::Running;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::*;

/// A way to the engine at `target`: while `held` it keeps each connection open, takes new ones and passes no byte, as
/// the kernel does for a container that `docker pause` holds; then it closes them.
async fn way(target: String, held: watch::Receiver<bool>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let (target, mut held) = (target.clone(), held.clone());
            tokio::spawn(async move {
                let mut server = TcpStream::connect(target).await.unwrap();
                tokio::select! {
                    biased;
                    _ = held.wait_for(|h| *h) => {}
                    _ = copy_bidirectional(&mut client, &mut server) => return,
                }
                let _ = held.wait_for(|h| !*h).await;
            });
        }
    });
    addr
}

/// A store of `db` behind a `way`, which `hold` holds.
pub(in crate::maintain) async fn behind(db: &TempDb, held: watch::Receiver<bool>) -> Store {
    let engine = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let (login, target) = engine.trim_end_matches('/').rsplit_once('@').unwrap();
    let addr = way(target.to_owned(), held).await;
    let url = format!("{login}@{addr}/{}", db.name());
    Store::connect(&url, &db.postgres_url()).await.unwrap()
}

// maintain::a_held_engine_is_down. Property: beside a ClickHouse that takes connections and never answers, each tick of
// maintain ends and writes its status row, `EngineDown` is posted at the first tick more than 60 s after the first that
// got no answer, and no heartbeat goes from then on; once the engine answers, the alert ends at the tick after the one
// that it answered, and the heartbeat goes. Source of truth: docs/spec/flow.md#alerts (`EngineDown`: 60 s; the heartbeat
// goes while the verdict is not `fail`), the requests that the receivers read, the row by SQL.
#[tokio::test]
async fn a_held_engine_is_down() {
    let db = TempDb::with_views().await;
    let (hold, held) = watch::channel(false);
    let store = behind(&db, held).await;
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    let mut m = maintain(&db, &db.postgres_url(), courier(Some(hook), Some(beats))).await;
    m.store = &store;
    let tick = async |m: &mut Maintain<'_>, now: i64| {
        row::upsert(db.postgres(), &collect(now, now))
            .await
            .unwrap();
        m.tick(at(now)).await;
        let rows = Coordination::connect(&db.postgres_url())
            .await
            .unwrap()
            .role_statuses()
            .await
            .unwrap();
        let own = rows.iter().find(|r| r.role == Role::Maintain).unwrap();
        assert_eq!(own.at, at(now));
        assert_eq!(status::field(own, EVALUATED), Some(now));
        firing(&db).await
    };
    let none: [&str; 0] = [];

    assert_eq!(tick(&mut m, NOW).await, none);
    beat.recv().await.unwrap();
    hold.send(true).unwrap();
    m.answer_wait = Duration::from_millis(100);
    for now in [NOW + 10_000, NOW + 70_000] {
        assert_eq!(tick(&mut m, now).await, none, "at {now}");
    }
    // 5 min after the last heartbeat: the next one is due.
    let down = NOW + 310_000;
    assert_eq!(tick(&mut m, down).await, ["EngineDown"]);
    let d = doc(&got.recv().await.unwrap());
    assert_eq!((d.alert.as_str(), d.kind), ("EngineDown", Kind::Firing));
    assert_eq!(d.value, "clickhouse has not answered for 5 min");
    assert_eq!(
        m.courier.heartbeat_row().unwrap().notified_at,
        Some(at(NOW))
    );

    hold.send(false).unwrap();
    m.answer_wait = Duration::from_secs(86_400);
    assert_eq!(tick(&mut m, down + 10_000).await, ["EngineDown"]);
    assert_eq!(tick(&mut m, down + 20_000).await, none);
    let d = doc(&got.recv().await.unwrap());
    assert_eq!((d.alert.as_str(), d.kind), ("EngineDown", Kind::Resolved));
    beat.recv().await.unwrap();
    unlock(m).await;
}

// maintain::a_busy_engine_is_named. Property: beside a ClickHouse that answers and takes no statement of maintain, each
// tick ends and writes its status row, and no `EngineDown` counts. With a role that has said for over 60 s that it
// waits, `ClickHouseBusy` is posted alone, with the role, the statements that run and whose they are, which ClickHouse
// tells a login that has no place left; no heartbeat goes. It ends with the first tick after the role has said nothing
// for 30 s. Source of truth: docs/spec/flow.md#alerts (`ClickHouseBusy`: 60 s) and #who-watches; ClickHouse takes one
// statement of this user, and the test runs one.
#[tokio::test]
async fn a_busy_engine_is_named() {
    let db = TempDb::with_views().await;
    let user = db.own("maintain");
    let password = db.clickhouse_password();
    for sql in [
        format!(
            "CREATE USER {user} IDENTIFIED BY '{password}' SETTINGS max_concurrent_queries_for_user = 1"
        ),
        format!("GRANT ALL ON {}.* TO {user}", db.name()),
        format!("GRANT SELECT ON system.* TO {user}"),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let store = db.store_as(&user).await;
    let beside = db.store_as(&user).await;
    let (hook, mut got) = receiver(Answering::Status(200)).await;
    let (beats, mut beat) = receiver(Answering::Status(200)).await;
    let mut m = maintain(&db, &db.postgres_url(), courier(Some(hook), Some(beats))).await;
    m.store = &store;
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let tick = async |m: &mut Maintain<'_>, now: i64| {
        row::upsert(db.postgres(), &collect(now, now))
            .await
            .unwrap();
        m.tick(at(now)).await;
        let rows = coordination.role_statuses().await.unwrap();
        let own = rows.iter().find(|r| r.role == Role::Maintain).unwrap();
        assert_eq!(status::field(own, EVALUATED), Some(now));
        firing(&db).await
    };
    let none: [&str; 0] = [];

    assert_eq!(tick(&mut m, NOW).await, none);
    beat.recv().await.unwrap();
    let held = Running::on(&beside).await;
    m.answer_wait = Duration::from_millis(300);
    let since = NOW + 5_000;
    for now in [NOW + 10_000, NOW + 60_000] {
        let told = coordination.waits_for_clickhouse("collect", at(since), at(now));
        told.await.unwrap();
        assert_eq!(tick(&mut m, now).await, none, "at {now}");
    }
    // 5 min after the last heartbeat: the next one is due.
    let busy = NOW + 310_000;
    let told = coordination.waits_for_clickhouse("collect", at(since), at(busy));
    told.await.unwrap();
    assert_eq!(tick(&mut m, busy).await, ["ClickHouseBusy"]);
    let d = doc(&got.recv().await.unwrap());
    assert_eq!((d.alert.as_str(), d.kind), ("ClickHouseBusy", Kind::Firing));
    let (waits, runs) = d.value.split_once(": ").unwrap();
    assert_eq!(waits, "collect waits 5 min");
    assert!(runs.starts_with("clickhouse runs "), "{runs}");
    assert_eq!(
        m.courier.heartbeat_row().unwrap().notified_at,
        Some(at(NOW))
    );

    drop(held);
    m.answer_wait = Duration::from_secs(86_400);
    assert_eq!(tick(&mut m, busy + 10_000).await, ["ClickHouseBusy"]);
    assert_eq!(tick(&mut m, busy + 40_000).await, none);
    let d = doc(&got.recv().await.unwrap());
    assert_eq!(
        (d.alert.as_str(), d.kind),
        ("ClickHouseBusy", Kind::Resolved)
    );
    beat.recv().await.unwrap();
    unlock(m).await;
}
