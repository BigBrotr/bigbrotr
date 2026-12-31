//! What the history runner tells the stage summary (docs/spec/flow.md#status): the relays of the history classes, those
//! with no second left to ask, and the hosts whose pause holds one with work left. The record is read with the SQL of
//! this file.

use super::asks::{runner_over, steps_on, write_class};
use super::*;
use bigbrotr_core::clock;

/// The top of the refused windows of each relay that stop its history (`refused_auth` here: no probe follows).
async fn refused_tops(db: &TempDb) -> BTreeMap<u32, u64> {
    db.clickhouse()
        .query(
            "SELECT relay, max(t_to) FROM sessions FINAL WHERE method = 'req' AND status = 'refused_auth' \
             GROUP BY relay",
        )
        .fetch_all::<(u32, u64)>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// The depth limit of each relay in its `relay_status` row.
async fn depth_limits(db: &TempDb) -> BTreeMap<u32, u64> {
    db.postgres()
        .query(
            "SELECT relay, depth_limit FROM relay_status WHERE depth_limit IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let (relay, limit): (i32, i64) = (r.get(0), r.get(1));
            (u32::try_from(relay).unwrap(), u64::try_from(limit).unwrap())
        })
        .collect()
}

/// The relays of `relays` with no second left to ask, by the rule worked by hand from `sessions FINAL` and the depth
/// limits: the written windows of the relay hold every second from the higher of the top of its refused windows and
/// its depth limit, or 0 with neither (`since = "all"`), up to the top of its walk. A relay with no written window is
/// not done.
async fn done_by_sql(db: &TempDb, relays: &[RelayId]) -> BTreeSet<RelayId> {
    let (written, refused, limits) = (
        written(db).await,
        refused_tops(db).await,
        depth_limits(db).await,
    );
    relays
        .iter()
        .copied()
        .filter(|r| {
            written.get(&r.0).is_some_and(|w| {
                let top = w.iter().map(|(_, t)| *t).max().unwrap_or(0);
                let bottom = [&refused, &limits]
                    .iter()
                    .filter_map(|m| m.get(&r.0).copied())
                    .max()
                    .unwrap_or(0);
                holds(w, bottom, top)
            })
        })
        .collect()
}

/// The relay counts and the holding hosts that the runner gave the tally at its last step.
pub(super) fn summary(role: &Role) -> (u32, u32, u32) {
    let c = role
        .tally
        .collect(clock::now_ms(), &crate::collect::stages::Reading::default());
    (
        c.relays.history,
        c.relays.history_done,
        c.stages.hosts.holding,
    )
}

/// The relays of `relays` with a session of history and with something left to ask, by SQL, and those that the runner
/// counts at its last step (`relays.history_begun`).
async fn begun(db: &TempDb, role: &Role, relays: &[RelayId]) -> (BTreeSet<RelayId>, u32) {
    let sql = "SELECT DISTINCT relay FROM sessions FINAL \
               WHERE method IN ('req', 'neg') AND NOT JSONExtractBool(filter, 'revisit')";
    let asked = db.clickhouse().query(sql).fetch_all::<u32>().await.unwrap();
    let done = done_by_sql(db, relays).await;
    let begun = asked.into_iter().map(RelayId).filter(|r| !done.contains(r));
    let reading = crate::collect::stages::Reading::default();
    let c = role.tally.collect(clock::now_ms(), &reading);
    (begun.collect(), c.relays.history_begun)
}

// stages::history_done_by_sql. Property: at each step of the plan the runner counts in `relays.history` the relays of
// the history classes, in `relays.history_done` those with no second left to ask and in `relays.history_begun` the
// others that had a session, and in `stages.hosts.holding` the hosts whose pause holds a relay with work left. A
// (paged, `Hostile::RefuseOld`) is done once the windows above its refused one are covered; B (NIP-77) with 2023-10 and
// 2023-11 `ok` is not done while a month down to its depth limit has no closed session, and is done once every month
// has one; C (paged) answers each upgrade with HTTP 429 and `Retry-After: 600`: its host pause holds its history, which
// has work left. Source of truth: docs/spec/collect.md#history-asks (`history_done`: no window by the plan's function;
// the range goes down to `since`, the depth limit and the refused tops; a relay with no closed history session is not
// done), docs/spec/flow.md#status (`holding`); `sessions FINAL` and the depth limits read by the SQL of this file, with
// the rule worked by hand (`done_by_sql`). The bodies of 2023-10 are stored before the start, so B's month of 2023-10
// asks no body; the tap holds every report of B from its first body of 2023-09 on, so B stays inside that month until
// the test releases it. B's depth limit, 2023-07-01, keeps its walk within the new connections of one relay
// (`CONNECTIONS_PER_RELAY` of the host table, on the wall clock without `plan_net`; down to 0 it would need 50).
// Hostile: A refuses every `REQ` below 2023-11-01, C refuses every connection. Race: the plan steps on while B's
// reports wait in the tap. Restricted: C's host pause, and B's depth limit as the spot checks write it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_done_by_sql() {
    const SEP_15: u64 = OCT_15 - 30 * 86_400;
    const JUL_1: u64 = 1_688_169_600;
    let db = TempDb::new().await;
    let october = synthetic_at(5, OCT_15);
    let september = synthetic_at(5, SEP_15);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: october.iter().chain(&september).cloned().collect(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![
            Hostile::RefuseOld { before: NOV_1 },
            Hostile::Refuse(bigbrotr_replay::Refusal::Upgrade {
                status: 429,
                retry_after_s: Some(600),
                headers: Vec::new(),
            }),
        ],
        classes: vec![
            ReplayClass::Nip77(Nip77::default()),
            ReplayClass::Paged,
            ReplayClass::Paged,
        ],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [b, a, c] = [relays[0].0, relays[1].0, relays[2].0];
    write_class(&db, a, Class::Paged).await;
    write_class(&db, b, Class::Nip77).await;
    write_class(&db, c, Class::Paged).await;
    db.postgres()
        .execute(
            "UPDATE relay_status SET depth_limit = $1 WHERE relay = $2",
            &[&i64::try_from(JUL_1).unwrap(), &i32::try_from(b.0).unwrap()],
        )
        .await
        .unwrap();
    let seed = db
        .store()
        .relay_id(&canonical("wss://seed.example").unwrap(), "operator")
        .await
        .unwrap();
    let stored: Vec<(&Event, RelayId)> = october.iter().map(|e| (e, seed)).collect();
    sightings_by_writer(&db, &stored).await;
    let wiring = Wiring {
        hold_from: vec![(b, Trigger::Copy(september[0].id))],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, 0, wiring).await;
    let paused_at = Arc::clone(&role.paused_at);
    let tapped = Arc::clone(&role.tapped);
    role.until(
        "A refused below 2023-11, B inside 2023-09 with 2023-10 and 2023-11 ok, C paused",
        || async {
            let written = written(&db).await;
            let held = tapped
                .lock()
                .unwrap()
                .held_from
                .iter()
                .any(|(of, _)| *of == b);
            done_by_sql(&db, &[a]).await.contains(&a)
                && written.get(&b.0).is_some_and(|w| holds(w, OCT_1, DEC_1))
                && held
                && paused_at
                    .lock()
                    .unwrap()
                    .last()
                    .is_some_and(|p| p.contains(&c))
        },
    )
    .await;
    // A step that reads this state.
    steps_on(&mut role, 2).await;
    let done = done_by_sql(&db, &[a, b, c]).await;
    assert_eq!(done, BTreeSet::from([a]), "{:?}", written(&db).await);
    assert_eq!(summary(&role), (3, 1, 1));
    let (by_sql, counted) = begun(&db, &role, &[a, b, c]).await;
    assert!(by_sql.contains(&b) && !by_sql.contains(&a), "{by_sql:?}");
    assert_eq!(counted, u32::try_from(by_sql.len()).unwrap());

    role.release(b);
    role.until("every month of B has a closed session", || async {
        done_by_sql(&db, &[b]).await.contains(&b)
    })
    .await;
    steps_on(&mut role, 2).await;
    let done = done_by_sql(&db, &[a, b, c]).await;
    assert_eq!(done, BTreeSet::from([a, b]));
    assert_eq!(
        summary(&role),
        (3, 2, 1),
        "C's pause still holds its history"
    );
    let (by_sql, counted) = begun(&db, &role, &[a, b, c]).await;
    assert!(!by_sql.contains(&b), "{by_sql:?}");
    assert_eq!(counted, u32::try_from(by_sql.len()).unwrap());
    role.stop().await;
}

/// The sums of `found` and `bytes` over the closed sessions of history, by SQL.
async fn received_by_sql(db: &TempDb) -> (u64, u64) {
    db.clickhouse()
        .query(
            "SELECT sum(found), sum(bytes) FROM sessions FINAL \
             WHERE method IN ('req', 'neg') AND status != 'open' AND NOT JSONExtractBool(filter, 'revisit') \
               AND t_to <= toUnixTimestamp(started)",
        )
        .fetch_one()
        .await
        .unwrap()
}

// stages::history_received. Property: the events and the bytes that history received are the sums over its closed
// sessions, also those of before a restart: with the sessions of two relays, then after a stop and a start with those of
// a third one, and each is counted once. Source of truth: the sums of this file over `sessions FINAL`, and the 30 events
// that each relay holds. Race: the start reads `sessions` once, and the sessions of the third relay come by their
// acknowledgement alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_received() {
    let db = TempDb::new().await;
    let notes = (0..30).map(|i| bigbrotr_replay::fixtures::sized_at(400, OCT_15 + i));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: notes.collect(),
        relays: 3,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; 3],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays {
        write_class(&db, *relay, Class::Paged).await;
    }
    for n in [2, 3] {
        let mut role = Role::start(&db, &relays[..n], OCT_1).await;
        let tally = role.tally.clone();
        let part = || tally.collect(clock::now_ms(), &crate::collect::stages::Reading::default());
        role.until(format!("the history of {n} relays is done"), || async {
            usize::try_from(part().relays.history_done).unwrap() == n
        })
        .await;
        steps_on(&mut role, 2).await;
        // The last sessions are done before their epoch is acknowledged.
        role.until(
            format!("what {n} relays gave is what `sessions` has"),
            || async {
                let (found, bytes) = received_by_sql(&db).await;
                let received = part().history.received.map(|r| (r.events, r.bytes));
                found == u64::try_from(30 * n).unwrap() && received == Some((found, bytes))
            },
        )
        .await;
        role.stop().await;
    }
}

// status::history_days_left. Property: `days_left` and `end` of the document are those of the host that takes longest at
// its pace; under a limit that all relays share they are those of all hosts together, with that limit; both are null with
// no pace (the first hour, and a limit of each host when none has one), with no history left and while a disk guard stops
// history, and never one without the other; 0 is less than a day. Source of truth: docs/spec/flow.md#history-days, the
// days worked by hand from the months and the events of each relay here.
#[test]
fn history_days_left() {
    use bigbrotr_core::doc::HistoryLeft;
    use bigbrotr_store::coverage::Pace;
    use bigbrotr_store::pg::rows::governor::{Governor, Guard};

    use crate::collect::scheduler::ends::{Relay, ends};
    use crate::collect::scheduler::plan::Months;
    use crate::status::build;
    use crate::status::tests::{NOW, derived, governor, part, rows};

    let day = Duration::from_secs(86_400);
    let relay = |host: &str, done, all, events, of_day| Relay {
        host: host.to_owned(),
        months: Months { all, done },
        events,
        pace: Pace {
            events: of_day,
            hours: 0x3f,
        },
    };
    let relays = [
        // 10 months left of 100 events each, at 50 a day: 20 days.
        relay("slow.example", 10, 20, 1_000, 50),
        // 40 months of 1,000, at 10,000 a day: 4 days.
        relay("large.example", 20, 60, 20_000, 10_000),
    ];
    let limits = derived().limits();
    let bandwidth = limits.bandwidth.unwrap();
    let left = |change: &dyn Fn(&mut serde_json::Value, &mut Governor)| -> HistoryLeft {
        let (mut p, mut g) = (part(NOW), governor(NOW, None));
        p["history"]["ends"] = serde_json::to_value(ends(&relays, day)).unwrap();
        change(&mut p, &mut g);
        g.stages["collect"] = p;
        let doc = build(&rows(g), &limits, NOW).unwrap().doc;
        doc.roles.collect.unwrap().history
    };
    let said = |h: HistoryLeft| (h.days_left, h.end);
    let of_host = (Some(20), Some("slow.example".to_owned()));
    assert_eq!(said(left(&|_, _| {})), of_host);
    // 41,000 events left at 10,050 a day.
    let rate = |share: u64| bandwidth * share / 100;
    let full = left(&|p, _| p["history"]["bytes_per_s_1h"] = rate(90).into());
    assert_eq!(said(full), (Some(4), Some("bandwidth".to_owned())));
    let below = left(&|p, _| p["history"]["bytes_per_s_1h"] = rate(89).into());
    assert_eq!(said(below), of_host);
    // Each other limit that all relays share: a host that ends gives its part to the others too.
    let of_all = |word: &str| (Some(4), Some(word.to_owned()));
    let waits = |word: &'static str| {
        move |p: &mut serde_json::Value, _: &mut Governor| {
            p["history"]["waits"][word] = 1_700.into()
        }
    };
    assert_eq!(said(left(&waits("sockets"))), of_all("sockets"));
    assert_eq!(said(left(&waits("memory"))), of_all("memory"));
    let engine = left(&|_, g| g.p = Some(301.0));
    assert_eq!(said(engine), of_all("database"));
    let verify = left(&|p, _| p["stages"]["admission"]["verify_busy_share"] = 0.95.into());
    assert_eq!(said(verify), of_all("processor"));
    // 1,799 hosts with 20,000 events left and one with 36 million, which gave as much as each of them: its own pace says
    // 3,600 days, and all that is left, 71,980,000 at 18,000,000 a day, takes 3.999.
    let mut many: Vec<Relay> = (1..1_800)
        .map(|n| relay(&format!("relay{n}.example"), 2, 4, 20_000, 10_000))
        .collect();
    many.push(relay("large.example", 1, 61, 600_000, 10_000));
    let behind = left(&|p, g| {
        p["history"]["ends"] = serde_json::to_value(ends(&many, day)).unwrap();
        waits("sockets")(p, g);
    });
    assert_eq!(said(behind), of_all("sockets"));
    // The limits of each host alone.
    for word in ["asked", "host_pace", "hourly_connections", "relay_wait"] {
        assert_eq!(said(left(&waits(word))), of_host, "{word}");
    }

    let not_known = (None, None);
    let first_hour = left(&|p, _| p["history"]["ends"] = serde_json::Value::Null);
    assert_eq!(said(first_hour), not_known);
    let done = left(&|p, g| {
        p["relays"]["history_done"] = p["relays"]["history"].clone();
        g.wanted = 0;
    });
    assert_eq!(
        (done.held_by.clone(), said(done)),
        (None, not_known.clone())
    );
    let stopped = left(&|_, g| g.guard = Guard::History);
    assert_eq!(stopped.held_by.as_deref(), Some("disk"));
    assert_eq!(said(stopped), not_known);
    // With no pace of a host, the limits of each host alone give no end, and those that all share do.
    let no_pace = |word: &'static str| {
        move |p: &mut serde_json::Value, _: &mut Governor| {
            p["history"]["ends"]["slowest"] = serde_json::Value::Null;
            p["history"]["waits"][word] = 1_700.into();
        }
    };
    assert_eq!(said(left(&no_pace("relay_wait"))), not_known);
    assert_eq!(said(left(&no_pace("sockets"))), of_all("sockets"));
    let soon = left(&|p, _| p["history"]["ends"]["slowest"]["days"] = 0.4.into());
    assert_eq!(soon.days_left, Some(0));
}

// stages::the_last_connection_of_a_host. Property: a host with one new connection left gives it to one of its two relays,
// and the same step counts the other in `hourly_connections`, not in `sockets` with places of the pool free; with two
// left both are asked. Source of truth: docs/spec/flow.md#history-limit; the two relays, by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_last_connection_of_a_host() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(5),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let mut relays = Vec::new();
    for path in ["a", "b"] {
        let port = net.addr(0).port();
        let url = canonical(&format!("ws://r0.replay.test:{port}/{path}")).unwrap();
        let id = db.store().relay_id(&url, "operator").await.unwrap();
        write_class(&db, id, Class::Paged).await;
        relays.push((id, url));
    }
    for (left, want) in [(2, (2, 0, 0)), (1, (1, 1, 0))] {
        let sockets = || net.counters(0).upgrades.len();
        let before = sockets();
        let (mut runner, _reports) =
            runner_over(&db, &relays, Some(OCT_1), Guard::default(), None).await;
        runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
        runner.parts.credit.set(CREDIT);
        // Live takes a connection of the host for each relay first.
        tokio::time::timeout(DEADLINE, async {
            while sockets() < before + relays.len() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("live did not connect");
        let (table, url) = (runner.parts.table.clone(), &relays[0].1);
        // As the step does: history leaves live its part of the connections.
        table.history_pool(SOCKETS.history);
        let taken = (0..60).find(|taken| {
            table.told(url, 0, clock::now_ms() + taken * 60_000 + 30_000);
            table.reach(url) == Reach::Dial(left)
        });
        assert!(taken.is_some(), "no time leaves {left}");
        runner.step().await;
        let reading = crate::collect::stages::Reading::default();
        let w = runner
            .parts
            .tally
            .collect(clock::now_ms(), &reading)
            .history
            .waits;
        assert_eq!((w.asked, w.hourly_connections, w.sockets), want, "{w:?}");
        for a in read_actors(&runner.parts.actors).values() {
            a.stop(Stop::Removed);
        }
    }
}
