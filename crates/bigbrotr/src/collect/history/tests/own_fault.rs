//! A fault of this installation between it and a relay (docs/spec/collect.md#own-fault): it moves no wait of the relay,
//! which is asked again once the fault is over. The waits are read from the runner itself.

use bigbrotr_core::path::Path;
use bigbrotr_net::actor::OwnFault;
use bigbrotr_net::socks::Proxy;

use super::asks::{NOWHERE, next_report, runner_over, write_class};
use super::*;
use crate::collect::stages::Wait;

const NOVEMBER: Window = Window {
    t_from: NOV_1,
    t_to: DEC_1,
};

/// Runs a session of `relay` over `NOVEMBER` that gets nothing, an `audit` by NIP-77 or a walk of history, to its end.
async fn ends(
    runner: &mut Runner,
    reports: &mut mpsc::Receiver<Report>,
    relay: RelayId,
    audit: bool,
) -> Status {
    runner.now = UNIX_EPOCH + Duration::from_secs(START_S);
    runner.parts.credit.set(64 << 20);
    let (class, method) = if audit {
        (Class::Nip77, Method::Neg)
    } else {
        (Class::Paged, Method::Req)
    };
    let asks = read_actors(&runner.parts.actors)[&relay].asks();
    let local = audit.then(|| (Vec::new(), asks));
    let revisit = audit.then_some(Revisit {
        what: Again::Audit,
        window: NOVEMBER,
        at: START_S,
        walks: None,
        pages: 0,
    });
    let (range, class) = ((NOVEMBER, NOVEMBER), (class, class, Part::Every));
    let charge = Charge::default();
    assert!(
        runner
            .launch(relay, range, class, local, charge, revisit)
            .await
    );
    let end = loop {
        if let Report::SessionEnd(e) = next_report(reports).await
            && (e.relay, e.method) == (relay, method)
        {
            break e;
        }
    };
    assert!(end.window.is_empty(), "{end:?}");
    let status = end.status;
    runner.ended(end, false).await;
    status
}

/// How a session of history ends that gets nothing of `relay`, and whether the relay waits after it and after a probe
/// with no result; when it does not, it waits for `fault`.
async fn fails(
    runner: &mut Runner,
    reports: &mut mpsc::Receiver<Report>,
    relay: RelayId,
    fault: OwnFault,
) -> (Status, bool) {
    let status = ends(runner, reports, relay, false).await;
    runner.probed(relay, None).await;
    let soon = START_S * 1_000 + 1;
    let [sessions, probes] = [&runner.ladder, &runner.unreached].map(|l| l.waits(relay, soon));
    assert_eq!(sessions, probes, "{relay:?}");
    // `status` says it so too (docs/spec/flow.md#history-progress), but of a relay behind a broken path that has a socket.
    let said = if sessions {
        Wait::Relay
    } else {
        Wait::Fault(fault)
    };
    let now_ms = i64::try_from(soon).unwrap();
    assert_eq!(runner.wait_of(relay, false, None, now_ms), Some(said));
    let goes_on = runner.fault(relay) == Some(OwnFault::Path);
    let with_socket = (!goes_on).then_some(said);
    assert_eq!(runner.wait_of(relay, true, None, now_ms), with_socket);
    (status, sessions)
}

// Property: a relay behind a proxy that is down waits for nothing of its own, while one that refuses the connection
// itself waits after a session and after a probe. The audit of a month that the proxy cut says nothing of the month,
// which is due as before it, while the one that the relay cut is asked again in an hour; neither proves anything.
// Source of truth: the port that nothing listens on, for both; docs/spec/collect.md#own-fault, #audit-schedule.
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
    for (relay, waits) in [(relays[0].0, false), (relays[1].0, true)] {
        let got = fails(&mut runner, &mut reports, relay, OwnFault::Proxy).await;
        assert_eq!(got, (Status::Interrupted, waits), "{relay:?}");
        runner.audits = Some(AuditPlan {
            of_relay: HashMap::new(),
            pruned: HashSet::new(),
            read: START_S,
        });
        let got = ends(&mut runner, &mut reports, relay, true).await;
        assert_eq!(got, Status::Interrupted, "{relay:?}");
        let plan = runner.audits.take().unwrap();
        assert_eq!(plan.of_relay.contains_key(&relay), waits, "{relay:?}");
        assert!(runner.closing.is_empty());
    }
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// Property: while the network of the host takes no new connection, a relay that no dial reaches waits for nothing of its
// own, after a session and after a probe; once a probe of the census passes, the same failure is its own. The 2 h of a
// break after it are no time of its run: the next failure waits seconds, not an hour. Source of truth: a name that has no
// address, for both; docs/spec/collect.md#broken-path and #backoff.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_broken_path_moves_no_ladder() {
    let db = TempDb::new().await;
    let url = canonical(&format!("wss://{NOWHERE}")).unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap();
    let relays = [(id, url)];
    let (mut runner, mut reports) = runner_over(&db, &relays, None, Guard::default(), None).await;
    for (path, waits) in [(Some((1, Path::Broken)), false), (None, true)] {
        runner.parts.table.path(path);
        let got = fails(&mut runner, &mut reports, id, OwnFault::Path).await;
        assert_eq!(got, (Status::Interrupted, waits), "{path:?}");
    }
    let later = START_S + 7_200;
    runner.parts.table.path(Some((2, Path::Broken)));
    runner.setup.clock = Arc::new(move || UNIX_EPOCH + Duration::from_secs(later));
    runner.time_goes_on();
    runner.parts.table.path(None);
    runner.probed(id, None).await;
    assert_eq!(runner.unreached.failures(id), 2);
    assert!(!runner.unreached.waits(id, (later + 5) * 1_000));
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// Property: while the clock of the host is wrong, a relay that asks for a login gets nothing more of history and no
// wait of its own; once the clock is right it can be asked at once. Source of truth: `AuthRead` of the replay relay,
// which serves no request before an `AUTH`; the offset that this test sets.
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
    let reach = |runner: &Runner| runner.reach(r).unwrap().0;
    let got = fails(&mut runner, &mut reports, r, OwnFault::Clock).await;
    assert_eq!(got, (Status::RefusedAuth, false));
    assert_eq!(reach(&runner), Reach::Wait);
    clock.send_replace(Some(60));
    assert_ne!(reach(&runner), Reach::Wait);
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}
