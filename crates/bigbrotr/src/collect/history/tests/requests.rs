//! A session row says what a relay answered: a history session has one only when a request of it went out to the relay
//! (docs/spec/collect.md#sessions; docs/spec/collect.md#limits, "History sockets").

use std::sync::atomic::AtomicBool;

use super::*;

/// The final rows of the history sessions of `relay`, by their start: method, status, window, messages.
async fn rows(db: &TempDb, relay: RelayId) -> Vec<(String, String, u64, u64, u64)> {
    db.clickhouse()
        .query(
            "SELECT toString(method), toString(status), t_from, t_to, messages FROM sessions FINAL \
             WHERE relay = ? AND method IN ('req', 'neg') ORDER BY t_to DESC, id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

// Property: the relay closes the history socket between two sessions; the next session ends `ok`, with one row, on one
// new connection. A paged and a NIP-77 relay, each behind a tap that closes the connection at the first request of the
// second session, which the relay never gets: the actor found that socket open. The first session is that of 2023-12
// and the second that of 2023-10 and 2023-11 (docs/spec/collect.md#ranges). Source of truth: `sessions FINAL`, read with
// SQL of this test; the connections in the log of the taps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_socket_closed_by_relay() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(30, OCT_15)
            .into_iter()
            .chain(synthetic(30))
            .collect(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged, ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let second = format!(r#""until":{}"#, DEC_1 - 1);
    let (mut relays, mut taps) = (Vec::new(), Vec::new());
    for (i, class) in [Class::Paged, Class::Nip77].into_iter().enumerate() {
        let (second, closed) = (second.clone(), AtomicBool::new(false));
        let play = Play {
            up: Box::new(move |text| {
                if text.contains(&second) && !closed.swap(true, Ordering::SeqCst) {
                    return Up::Close;
                }
                Up::Pass(text.to_owned())
            }),
            ..Play::pass()
        };
        let tap = Tap::play(net.addr(i), play).await;
        let url = canonical(&format!("ws://r{i}.replay.test:{}", tap.addr.port())).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        asks::write_class(&db, relay, class).await;
        relays.push((relay, url));
        taps.push(tap);
    }
    let mut role = Role::start(&db, &relays, OCT_1).await;
    role.until("2023-10 and 2023-11 of each relay", || async {
        let written = written(&db).await;
        relays
            .iter()
            .all(|(r, _)| written.get(&r.0).is_some_and(|w| holds(w, OCT_1, DEC_1)))
    })
    .await;
    role.stop().await;
    for ((relay, url), tap) in relays.iter().zip(&taps) {
        let rows = rows(&db, *relay).await;
        let of: Vec<_> = rows.iter().filter(|r| r.3 == DEC_1).collect();
        assert_eq!(of.len(), 1, "{url}: {rows:?}");
        assert_eq!(
            (of[0].1.as_str(), of[0].2),
            ("ok", OCT_1),
            "{url}: {rows:?}"
        );
        assert!(rows.iter().all(|r| r.4 > 0), "{url}: {rows:?}");
        let connections: BTreeSet<usize> = tap.history().iter().map(|f| f.conn).collect();
        assert_eq!(connections.len(), 2, "{url}");
    }
}

// Property: a history session that asked its relay nothing has no row, open or closed, though the runner ended it as any
// other, and its relay waits as after any failure; the sessions of the relay beside it have theirs. The name of D does
// not resolve, so each of its sessions ends at its dial. Source of truth: the ends that the runner gave the stage;
// `sessions`, read with SQL of this test, with the rows that a merge would remove.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_row_without_a_request() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(30),
        relays: 3,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![
            ReplayClass::Paged,
            ReplayClass::Paged,
            ReplayClass::Nip77(Nip77::default()),
        ],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let down = relays[0].0;
    for ((relay, _), class) in relays
        .iter()
        .zip([Class::Paged, Class::Paged, Class::Nip77])
    {
        asks::write_class(&db, *relay, class).await;
    }
    let wiring = Wiring {
        down: BTreeSet::from([relays[0].1.host().to_owned()]),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("two ends of D, and 2023-11 of the others", || async {
        let ends = tapped.lock().unwrap().ended.clone();
        let written = written(&db).await;
        ends.iter().filter(|(r, ..)| *r == down).count() >= 2
            && relays[1..]
                .iter()
                .all(|(r, _)| written.get(&r.0).is_some_and(|w| holds(w, NOV_1, DEC_1)))
    })
    .await;
    role.stop().await;
    let of_down: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sessions WHERE relay = ?")
        .bind(down.0)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(of_down, 0);
    for (relay, url) in &relays[1..] {
        let rows = rows(&db, *relay).await;
        assert!(!rows.is_empty(), "{url}");
        assert!(rows.iter().all(|r| r.4 > 0), "{url}: {rows:?}");
    }
}
