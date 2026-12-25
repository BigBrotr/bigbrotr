//! What the history runner tells the stage summary (docs/spec/flow.md#status): the relays of the history classes, those
//! with no second left to ask, and the hosts whose pause holds one with work left. The record is read with the SQL of
//! this file.

use super::asks::{steps_on, write_class};
use super::*;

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
        .collect(now_ms(), &crate::collect::stages::Reading::default());
    (
        c.relays.history,
        c.relays.history_done,
        c.stages.hosts.holding,
    )
}

// stages::history_done_by_sql. Property: at each step of the plan the runner counts in `relays.history` the relays of
// the history classes and in `relays.history_done` those with no second left to ask, and in `stages.hosts.holding` the
// hosts whose pause holds a relay with work left. A (paged, `Hostile::RefuseOld`) is done once the windows above its
// refused one are covered; B (NIP-77) with 2023-10 and 2023-11 `ok` is not done while a month down to its depth limit
// has no closed session, and is done once every month has one; C (paged) answers each upgrade with HTTP 429 and
// `Retry-After: 600`: its host pause holds its history, which has work left. Source of truth:
// docs/spec/collect.md#history-asks (`history_done`: no window by the plan's function; the range goes down to `since`,
// the depth limit and the refused tops; a relay with no closed history session is not done), docs/spec/flow.md#status
// (`holding`); `sessions FINAL` and the depth limits read by the SQL of this file, with the rule worked by hand
// (`done_by_sql`). The bodies of 2023-10 are stored before the start, so B's month of 2023-10 asks no body; the tap holds
// every report of B from its first body of 2023-09 on, so B stays inside that month until the test releases it. B's
// depth limit, 2023-07-01, keeps its walk within the new connections of one relay in an hour (`CONNECTIONS_PER_RELAY`
// of the host table, on the wall clock without `plan_net`; down to 0 it would need 50). Hostile: A refuses every `REQ`
// below 2023-11-01, C refuses every connection. Race: the plan steps on while B's reports wait in the tap. Restricted:
// C's host pause, and B's depth limit as the spot checks write it.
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
    role.stop().await;
}
