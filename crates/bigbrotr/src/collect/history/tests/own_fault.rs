//! A fault of this installation between it and a relay (docs/spec/collect.md#own-fault): it moves no wait of the relay,
//! which is asked again once the fault is over. The waits are read from the runner itself.

use bigbrotr_net::socks::Proxy;

use super::asks::{next_report, runner_over, write_class};
use super::*;

const NOVEMBER: Window = Window {
    t_from: NOV_1,
    t_to: DEC_1,
};

/// Whether `relay` waits after a session of history and a probe of it that got nothing.
async fn waits(runner: &mut Runner, reports: &mut mpsc::Receiver<Report>, relay: RelayId) -> bool {
    let (range, class) = ((NOVEMBER, NOVEMBER), (Class::Paged, Class::Paged));
    let charge = Charge::default();
    assert!(runner.launch(relay, range, class, None, charge, None).await);
    let end = loop {
        if let Report::SessionEnd(e) = next_report(reports).await
            && (e.relay, e.method) == (relay, Method::Req)
        {
            break e;
        }
    };
    assert!(end.window.is_empty(), "{end:?}");
    runner.ended(end).await;
    runner.probed(relay, None).await;
    let soon = START_S * 1_000 + 1;
    let [sessions, probes] = [&runner.ladder, &runner.unreached].map(|l| l.waits(relay, soon));
    assert_eq!(sessions, probes, "{relay:?}");
    sessions
}

// Property: a relay behind a proxy that is down waits for nothing of its own, while one that refuses the connection itself
// waits after a session and after a probe. Source of truth: the port that nothing listens on, for both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proxy_that_is_down_moves_no_ladder() {
    let db = TempDb::new().await;
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut relays = Vec::new();
    for host in [
        format!("{}d.onion", "c".repeat(55)),
        "r0.replay.test".into(),
    ] {
        let url = canonical(&format!("ws://{host}:{port}")).unwrap();
        relays.push((db.store().relay_id(&url, "operator").await.unwrap(), url));
    }
    let proxy = Proxy::parse(&format!("socks5h://127.0.0.1:{port}")).unwrap();
    let guard = Guard::default().with_tor(proxy);
    let (mut runner, mut reports) = runner_over(&db, &relays, None, guard, None).await;
    runner.now = UNIX_EPOCH + Duration::from_secs(START_S);
    let [tor, clearnet] = [relays[0].0, relays[1].0];
    assert!(!waits(&mut runner, &mut reports, tor).await);
    assert!(waits(&mut runner, &mut reports, clearnet).await);
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// Property: while the clock of the host is wrong, a relay that asks for a login gets nothing more of history and no wait of
// its own; once the clock is right it can be asked at once. Source of truth: `AuthRead` of the replay relay, which serves
// no request before an `AUTH`; the offset that this test sets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_clock_moves_no_ladder() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(3),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::AuthRead],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let r = relays[0].0;
    write_class(&db, r, Class::Paged).await;
    let signer = bigbrotr_core::sign::Signer::from_secret([200; 32]).unwrap();
    let (clock, offset_s) = watch::channel(Some(61));
    let auth = Some(Identity::new(Arc::new(signer), offset_s));
    let (mut runner, mut reports) = runner_over(&db, &relays, None, Guard::default(), auth).await;
    runner.now = UNIX_EPOCH + Duration::from_secs(START_S);
    let reach = |runner: &Runner| runner.reach(r).unwrap().0;
    assert_ne!(reach(&runner), Reach::Wait);
    assert!(!waits(&mut runner, &mut reports, r).await);
    assert_eq!(reach(&runner), Reach::Wait);
    clock.send_replace(Some(60));
    assert_ne!(reach(&runner), Reach::Wait);
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}
