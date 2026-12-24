//! The ticks of maintain beside a ClickHouse that is held, not stopped. A module of
//! `crates/bigbrotr/src/maintain/tick/tests.rs`, in a file of `tests/` because its way to the engine opens sockets, and
//! under `src` only `net::dial` opens one (docs/spec/census.md#dial-guard, `dial::only_dial_opens_sockets`).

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

// maintain::a_held_engine_is_down. Property: beside a ClickHouse that takes connections and never answers, each tick of
// maintain ends and writes its status row, `EngineDown` is posted at the first tick more than 60 s after the first that
// got no answer, and no heartbeat goes from then on; once the engine answers, the alert ends at the tick after the one
// that it answered, and the heartbeat goes. Source of truth: docs/spec/flow.md#alerts (`EngineDown`: 60 s; the heartbeat
// goes while the verdict is not `fail`), the requests that the receivers read, the row by SQL.
#[tokio::test]
async fn a_held_engine_is_down() {
    let db = TempDb::new().await;
    let engine = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let (login, target) = engine.trim_end_matches('/').rsplit_once('@').unwrap();
    let (hold, held) = watch::channel(false);
    let addr = way(target.to_owned(), held).await;
    let store = Store::connect(&format!("{login}@{addr}/{}", db.name()), &db.postgres_url())
        .await
        .unwrap();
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
