//! What the role asks a relay is what its day counters say (docs/spec/collect.md#limits, the refusal measure). The
//! requests are read from the log of each replay relay, the counters with the SQL of this file.

use bigbrotr_store::writer::Lane;

use super::*;

// counts::requests_match_replay. Property: `requests_day` of a relay is the number of requests that the relay got from
// the whole role: the live `REQ`, the four steps of the probe, the pages of the walks and their spot checks on a paged
// relay, the `NEG-OPEN`, the samples and the bodies by ids on a NIP-77 relay. Source of truth: the request log of each
// replay relay. Race: the ticks take the counts while the actors add to them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_match_replay() {
    // The day counters start again at 00:00 UTC: a run that meets it starts again.
    let day = || unix_ms(SystemTime::now()) / 86_400_000;
    loop {
        let started = day();
        let counts = Box::pin(counts()).await;
        if day() == started {
            for (class, asked, counted) in counts {
                assert!(asked > 4, "{class}: {asked} requests");
                assert_eq!(counted, asked, "{class}");
            }
            return;
        }
    }
}

/// For a paged and a NIP-77 relay with the same 60 events, after a role that covered two months of both and stopped:
/// the requests that the relay got, and those of its row.
async fn counts() -> [(&'static str, usize, usize); 2] {
    let db = TempDb::new().await;
    let events: Vec<Event> = synthetic_at(30, OCT_15)
        .into_iter()
        .chain(synthetic(30))
        .collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged, ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    // The plan takes a step only when the test wakes it, so no request is on its way at the stop.
    let wiring = Wiring {
        every: Duration::from_secs(86_400),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, OCT_1, wiring).await;
    let rows = role.rows(&db).await;
    let ids = hex_ids(&events);
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "history did not cover both relays"
        );
        rows.tick(SystemTime::now()).await;
        let covered = written(&db).await;
        let mut done = true;
        for (relay, _) in &relays {
            done &= covered
                .get(&relay.0)
                .is_some_and(|w| holds(w, OCT_1, DEC_1));
            done &= sighted(&db, *relay).await.is_superset(&ids);
        }
        if done {
            break;
        }
        role.step_and_epoch().await;
    }
    role.until("every history session ended", || async {
        let open: u64 = db
            .clickhouse()
            .query("SELECT count() FROM sessions FINAL WHERE status = 'open' AND method != 'live'")
            .fetch_one()
            .await
            .unwrap();
        open == 0
    })
    .await;
    let last = role.stop().await;
    rows.write(SystemTime::now(), last).await;
    let mut out = [("paged", 0, 0), ("nip77", 0, 0)];
    for (i, (relay, _)) in relays.iter().enumerate() {
        out[i].1 = net.counters(i).requests.len();
        let counted = pg_count(
            &db,
            "SELECT requests_day::bigint FROM relay_status WHERE relay = $1",
            *relay,
        );
        out[i].2 = usize::try_from(counted.await).unwrap();
    }
    out
}

// Property: the tick sees the relay whose cold rows of history are at the part of one relay, and no other: not with a
// byte less, not for its cold rows of live, and not once they went out. Source of truth: docs/spec/flow.md#cold-quota;
// `config::COLD_PER_RELAY`, the quota of this role, and the cold bytes written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tick_sees_the_most_cold_rows() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let mut role = Role::start_with(&db, &relays, OCT_1, Wiring::default()).await;
    let actors = Arc::clone(&role.actors);
    role.until("both actors run", || async {
        read_actors(&actors).len() == 2
    })
    .await;
    drop(actors);
    let rows = role.rows(&db).await;
    let relay = relays[0].0;
    let seen = async |lane: Lane, bytes: u64| {
        let cold = ColdBytes {
            relays: HashMap::from([(relay, bytes)]),
            ..ColdBytes::default()
        };
        role.steer.cold(lane, &cold);
        rows.tick(SystemTime::now()).await.cold_full
    };
    let most = config::COLD_PER_RELAY;
    assert_eq!(seen(Lane::Live, most).await, BTreeSet::new());
    assert_eq!(seen(Lane::Bulk, most - 1).await, BTreeSet::new());
    assert_eq!(seen(Lane::Bulk, most).await, BTreeSet::from([relay]));
    assert_eq!(seen(Lane::Bulk, 0).await, BTreeSet::new());
    role.stop().await;
}
