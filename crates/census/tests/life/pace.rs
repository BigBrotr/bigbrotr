//! The pace that the census learns (docs/spec/collect.md#learned-pace), on real rounds and a real canary, with the row of
//! collect as its tick writes it.

use std::time::{Duration, Instant};

use bigbrotr_census::cycle::SLICE_MS;
use bigbrotr_core::path::{Opens, Tried};
use bigbrotr_replay::Server;

use crate::cycle::{replay, rounds, url};
use crate::world::*;

/// Ten seconds of a collect that opens `turns` connections, of which `passed` pass.
fn ten(turns: u64, passed: u64) -> Opens {
    let v4 = Tried {
        asked: turns,
        passed,
    };
    Opens {
        turns,
        v4,
        fresh: v4,
        live: 320,
        ..Opens::default()
    }
}

/// The row: whether the path is broken now, the pace, the pace that broke, the count of connections that the network
/// holds.
type Row = (bool, Option<i32>, Option<i32>, Option<i32>);

async fn row(w: &World) -> Option<Row> {
    let sql = "SELECT broken IS NOT NULL, pace, broke, holds FROM path_pace";
    let row = w.db.postgres().query_opt(sql, &[]).await.unwrap()?;
    Some((row.get(0), row.get(1), row.get(2), row.get(3)))
}

/// Cuts the relays of the canary off, or lets them serve again.
async fn canary(w: &World, serves: bool) {
    for i in 0..w.canaries.urls.len() {
        match serves {
            true => w.canaries.net.restart(i).await.unwrap(),
            false => w.canaries.net.kill(i).await,
        }
    }
}

// Property: when the dials of collect stop passing, a probe inside the round finds the path broken, and the pace of the
// installation is one connection a second at once, for the census too; the round is `unknown`, and the relay whose
// check failed in it keeps its health. A round whose opens went out at that pace doubles it. The next census goes on
// from there, and a census that finds no row starts at the key. Source of truth: the rule of
// docs/spec/collect.md#learned-pace, its gaps for the census worked out by hand (4,000 ms over the pace), and the rows
// read with SQL.
#[tokio::test]
async fn a_path_that_breaks_paces_the_installation() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let relay = w.relay(&url(&net, 0, "r.test"), 1, T0 - MIN).await;
    w.learns = Some(20);
    w.start().await;
    assert_eq!(w.gap(), Duration::from_millis(200));
    w.judge(T0 + SLICE_MS).await;
    assert_eq!(w.health(&relay).await.1, "unknown", "checked in this round");
    w.dialled(2, ten(200, 190)).await;
    assert_eq!(row(&w).await, None);
    canary(&w, false).await;
    w.dialled(1, ten(200, 12)).await;
    let first = Instant::now();
    while row(&w).await.is_none() {
        assert!(first.elapsed() < DEADLINE, "no probe");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(row(&w).await, Some((true, Some(1), Some(20), None)));
    assert_eq!(w.gap(), Duration::from_secs(4));
    canary(&w, true).await;
    w.judge(T0 + 2 * SLICE_MS).await;
    w.dialled(30, ten(10, 9)).await;
    w.judge(T0 + 3 * SLICE_MS).await;
    assert_eq!(row(&w).await, Some((false, Some(2), Some(20), None)));
    w.stop().await;
    let stored: Vec<(String, String)> =
        (rounds(&w).await.into_iter()).map(|r| (r.1, r.2)).collect();
    let of = |canary: &str, status: &str| (canary.to_owned(), status.to_owned());
    assert_eq!(
        stored,
        [of("ok", "ok"), of("fail", "unknown"), of("ok", "ok")]
    );

    w.start().await;
    assert_eq!(w.gap(), Duration::from_secs(2));
    w.stop().await;
    let pg = w.db.postgres();
    pg.execute("DELETE FROM path_pace", &[]).await.unwrap();
    w.start().await;
    assert_eq!(w.gap(), Duration::from_millis(200));
    w.stop().await;
}

// Property: while the network takes no new connection at the lowest pace beside those that are open, the row says so,
// and after the second round in a row how many are open, with the pace of the key as it is; a round that passes takes the row
// away. Source of truth: docs/spec/collect.md#learned-pace, "Too few connections"; the rows read with SQL.
#[tokio::test]
async fn a_full_network_counts_its_connections() {
    let mut w = World::new().await;
    w.learns = Some(1);
    canary(&w, false).await;
    w.start().await;
    for (k, want) in [
        (1, Some((true, None, None, None))),
        (2, Some((true, None, None, Some(320)))),
    ] {
        w.dialled(30, ten(10, 1)).await;
        w.judge(T0 + k * SLICE_MS).await;
        assert_eq!(row(&w).await, want, "round {k}");
    }
    canary(&w, true).await;
    w.judge(T0 + 3 * SLICE_MS).await;
    assert_eq!(row(&w).await, None);
    w.stop().await;
}
