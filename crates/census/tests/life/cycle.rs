use bigbrotr_census::cycle::SLICE_MS;
use bigbrotr_replay::{At, Config, Hostile, Over, Rate, Server};

use crate::world::*;

/// `relays` normal replay relays, then one for each mode of `hostile`, with no stored event.
fn replay(relays: usize, hostile: Vec<Hostile>) -> Config {
    Config {
        corpus: Vec::new(),
        relays,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }
}

#[tokio::test]
async fn cost() {
    let t0 = std::time::Instant::now();
    let mut w = World::new().await;
    eprintln!("world {:?}", t0.elapsed());
    let paths = vec![
        (At::Exact("/a".into()), 1),
        (At::Exact("/s".into()), 0),
    ];
    let net = Server::spawn_with_paths(
        replay(1, vec![Hostile::LimitConn { per_address: 1, over: Over::Http503 }]),
        vec![paths],
    )
    .await
    .unwrap();
    let port = net.addr(0).port();
    let a = w.relay(&format!("ws://h.test:{port}/a"), 0, T0).await;
    let rows = w.collect.connect(&a, T0 + 1).await;
    w.collect.write(rows, T0 + 5_000).await;
    w.socket(&a, "connected").await;
    w.start().await;
    let mut from = T0;
    let t = std::time::Instant::now();
    for k in 1..=100 {
        if k % 10 == 0 { eprintln!("{k} {:?}", t.elapsed()); }
        let row = w.collect.live(&a, from).await.unwrap();
        w.collect.write(vec![row], from + SLICE_MS + 5_000).await;
        let next = T0 + k * 3 * HOUR;
        w.judge(next).await;
        from = next;
    }
    eprintln!("100 rounds: {:?}", t.elapsed());
    w.stop().await;
    eprintln!("{:?} {:?}", w.health(&a).await, w.log(&a).await);
}
