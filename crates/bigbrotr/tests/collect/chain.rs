//! The inputs of the chain of collect as the role gives them (docs/spec/flow.md#epoch, "Hot and cold months"): the
//! months of the history windows are hot, every other old month waits in a cold buffer with the `pinned` of its relay,
//! and the clean stop writes every cold row.

use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, Class, Event, RelayId, SessionId};
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Config, Rate, Server};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{SessionMethod, SessionRow};

use super::common::role::{Collect, RELAYS_AT, live_open, urls, wait_until};

const DAY_S: u64 = 86_400;
/// `since` of the test, in days: H's history ends there.
const SINCE_DAYS: u64 = 200;
/// Month W, of H's history window, holds the second this many days before now; month T, of L's live events, this one.
const W_DAYS: u64 = 100;
const T_DAYS: u64 = 400;

/// The months W and T for `now`, by ClickHouse: (W's first second, W's end, T's first second, T's end).
async fn months(db: &TempDb, now: u64) -> (u64, u64, u64, u64) {
    let (w_from, w_to) = month(db, now - W_DAYS * DAY_S).await;
    let (t_from, t_to) = month(db, now - T_DAYS * DAY_S).await;
    (w_from, w_to, t_from, t_to)
}

// Property: the months of `window_month_hot_other_months_cold` hold its premises on every day of a year: W is neither
// the current nor the previous month and lies inside `since`, so H's history asks it; T ends before `since`, so no
// history window of H is ever in T, and T stays cold. Source of truth: the months by ClickHouse (`toStartOfMonth`).
#[tokio::test]
async fn window_and_live_months_hold_every_day() {
    let db = TempDb::new().await;
    let first = 1_798_761_600; // 2027-01-01
    for day in 0..366 {
        let now = first + day * DAY_S + 43_200;
        let (w_from, w_to, _, t_to) = months(&db, now).await;
        let (current, _) = month(&db, now).await;
        let (previous, _) = month(&db, current - 1).await;
        let since = now - SINCE_DAYS * DAY_S;
        assert!(
            w_to <= previous && w_from > since && t_to <= since,
            "day {day}"
        );
    }
}

fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The UTC month of `t` as ClickHouse computes it: (its first second, the first second of the next month).
async fn month(db: &TempDb, t: u64) -> (u64, u64) {
    db.clickhouse()
        .query(
            "SELECT toUInt64(toUnixTimestamp(toStartOfMonth(toDateTime(?, 'UTC')))), \
             toUInt64(toUnixTimestamp(addMonths(toStartOfMonth(toDateTime(?, 'UTC')), 1)))",
        )
        .bind(t)
        .bind(t)
        .fetch_one()
        .await
        .unwrap()
}

/// How many of `events` are in `events` of the record.
async fn stored(db: &TempDb, events: &[Event]) -> u64 {
    let ids: Vec<String> = events.iter().map(|e| hex::encode_upper(e.id.0)).collect();
    db.clickhouse()
        .query("SELECT uniqExact(id) FROM events WHERE has(?, hex(id))")
        .bind(ids)
        .fetch_one()
        .await
        .unwrap()
}

/// The `pinned` of the live cursor of `relay`; `None` for no row or NULL.
async fn pinned(db: &TempDb, relay: RelayId) -> Option<i64> {
    db.postgres()
        .query_opt(
            "SELECT pinned FROM cursor WHERE relay = $1 AND stream = 'live'",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .and_then(|r| r.get(0))
}

/// One relay of its own replay server on `RELAYS_AT`, named `<name>0.replay.test`, with `corpus`, its class written as
/// a probe of now: its URL and registry id.
async fn relay(
    db: &TempDb,
    name: &str,
    corpus: Vec<Event>,
    class: Class,
) -> (bigbrotr_replay::Handle, String, RelayId) {
    let net = Server::spawn_on(
        RELAYS_AT,
        Config {
            corpus,
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
    )
    .await
    .unwrap();
    let url = urls(&net)[0].replacen("ws://r", &format!("ws://{name}"), 1);
    let id = db
        .store()
        .relay_id(&canonical(&url).unwrap(), "operator")
        .await
        .unwrap();
    let probe = Probe {
        class: Some(class),
        probed_at: Some(SystemTime::now()),
        page: Some(500),
        auth_required: Some(false),
        broad_filters_refused: None,
    };
    db.store()
        .write_probe(id, SystemTime::now(), &probe)
        .await
        .unwrap();
    (net, url, id)
}

// chain::window_month_hot_other_months_cold (#1570). Property: collect gives its chain the months of its history
// windows as hot and keeps every other old month cold (docs/spec/flow.md#epoch, "Hot and cold months"; #cold-wait):
// the rows of a window's month go out in the next epoch, the rows of another old month that a live relay sends wait in
// a cold buffer while that relay's live cursor holds `pinned`, and the clean stop writes them and clears `pinned`
// (docs/spec/collect.md#start-stop-crash). Relay H (`paged`) holds 5 events of month W, about 100 days ago, inside `since` (200 days); a session
// row of the test covers H from the month after W up to tomorrow, so its first plan step asks W. Relay L (class
// `live`: no history) holds nothing and, once its live session is open, pushes 4 events of month T, about 400 days
// ago, before `since`, so no history window of H is ever in T (`window_and_live_months_hold_every_day`). Race: the window of W opens while L's rows of T come.
// Restricted: a cold row waits up to 300 s, longer than any wait of this test, so the W rows in the record went out
// hot. Oracles: the months by ClickHouse (`toStartOfMonth`), the ids given to the replay relays, `events` and the
// `cursor` row by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn window_month_hot_other_months_cold() {
    let db = TempDb::new().await;
    let now = now_s();
    let (w_from, w_to, t_from, _) = months(&db, now).await;
    let window = synthetic_at(5, w_from + 10 * DAY_S);
    let old = synthetic_at(4, t_from + 10 * DAY_S + 7);
    let (h_net, h_url, h) = relay(&db, "h", window.clone(), Class::Paged).await;
    let (l_net, l_url, l) = relay(&db, "l", Vec::new(), Class::Live).await;
    // H's history above W is covered: a history row starts at its `t_to` or later (`Store::covered`).
    let to = now + DAY_S;
    let to_ms = i64::try_from(to * 1000).unwrap();
    let mut epoch = testkit::epoch(1);
    epoch.push_session(SessionRow {
        id: SessionId(1 << 40),
        relay: h,
        access: Access::Anon,
        method: SessionMethod::Req,
        filter: "{}".into(),
        t_from: w_to,
        t_to: to,
        started_ms: to_ms,
        ended_ms: to_ms + 1_000,
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 0,
        rejected: Vec::new(),
        unserved: Vec::new(),
        tls: false,
        status: Status::Ok,
    });
    let mut writer = db.writer().await;
    testkit::seal(&mut epoch, i64::try_from(now * 1000).unwrap(), 0);
    writer.commit(&epoch).await.unwrap();
    drop(writer);

    let mut env = super::common::role::env(&db, &[h_url, l_url]);
    for (key, value) in &mut env {
        if *key == "BIGBROTR_CONFIG" {
            let file = std::fs::read_to_string(&*value).unwrap();
            let path = value.replace(".toml", "-chain.toml");
            std::fs::write(
                &path,
                file.replacen(
                    "[collect]\n",
                    &format!("[collect]\nsince = \"{SINCE_DAYS} days\"\n"),
                    1,
                ),
            )
            .unwrap();
            *value = path;
        }
    }
    let c = Collect::spawn(&env, &[], Stdio::null());
    live_open(&db, &c, 2).await;
    for e in &old {
        l_net.publish(0, e.clone());
    }
    wait_until(
        "the rows of W in the record, L's live cursor pinned",
        &c,
        || async { stored(&db, &window).await == 5 && pinned(&db, l).await.is_some() },
    )
    .await;
    assert_eq!(stored(&db, &old).await, 0);

    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(stored(&db, &window).await, 5);
    assert_eq!(stored(&db, &old).await, 4);
    assert_eq!(pinned(&db, l).await, None);
    drop((h_net, l_net));
}
