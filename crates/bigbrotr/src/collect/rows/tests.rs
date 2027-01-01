#![allow(clippy::unwrap_used)]

use bigbrotr_core::asks::Asked;
use bigbrotr_core::refusal::{RateWord, Refusal};
use bigbrotr_core::{EventId, Method};
use bigbrotr_net::addr::TokioClock;
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_store::testkit::TempDb;

use super::*;
use crate::collect::flow::New;

/// The rows of one collect from its start, with the sample of the role and no live socket.
pub(crate) struct Collecting(Rows);

impl Collecting {
    pub(crate) async fn start(db: &TempDb) -> Collecting {
        let rows = Rows::start(
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            (
                Table::new(Arc::new(TokioClock::default()), &NetMetrics::default()),
                Asks::default(),
            ),
            Board::default(),
            Actors::default(),
            Shares::default(),
            Lanes::each(|_| watch::channel(ColdBytes::default()).1),
        )
        .await;
        Collecting(rows)
    }

    /// Live makes `bodies` bodies new at `at`, each first on the first of `relays`, then on the others.
    pub(crate) fn live(&self, relays: &[i32], bodies: u64, at: SystemTime) {
        let created_s = u64::try_from(unix_ms(at) / 1_000).unwrap();
        for n in 0..bodies {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&n.to_le_bytes());
            for (i, relay) in relays.iter().enumerate() {
                let first = New {
                    created_at: created_s,
                    unsure: false,
                };
                let (relay, new) = (id_of(*relay), (i == 0).then_some(first));
                let shares = &self.0.shares;
                shares.copy(relay, &EventId(id), Method::Live, new, unix_ms(at));
            }
        }
    }

    /// The runner stopped the actor of `relay`: it left the registry.
    pub(crate) fn stopped(&self, relay: i32) {
        self.0.board.ended(id_of(relay), backoff());
    }

    /// The rows as the tick at `at` writes them, with a running actor for each of `relays`; what the part of
    /// collect says of the sample then.
    pub(crate) async fn tick(&self, relays: &[i32], at: SystemTime) -> NoOther {
        let running = relays.iter().map(|&r| (id_of(r), backoff())).collect();
        self.0.write(at, running).await;
        self.0.shares.sample(unix_ms(at))
    }
}

fn id_of(relay: i32) -> RelayId {
    RelayId(u32::try_from(relay).unwrap())
}

fn backoff() -> Status {
    snapshot(Socket::Backoff, Outcome::Failed(CheckReason::Timeout))
}

/// A snapshot of an actor whose socket is in `socket` and whose last attempt gave `outcome`.
fn snapshot(socket: Socket, outcome: Outcome) -> Status {
    Status {
        socket,
        outcome: Some(outcome),
        outcome_at_ms: Some(1_700_000_000_000),
        failed_run: 70_000,
        attempts: 0,
        next_attempt_ms: None,
        last_error: None,
        live_rate: 0.0,
        live_event_at_ms: None,
        live_since_ms: None,
        live_filter: None,
        bucket: 0.0,
        history_bytes: 0,
        auth_required: None,
        no_live: None,
        limit_zero_ignored: false,
        day: 0,
        served_today: 0,
        silence_closes: 0,
        read_pause: Duration::ZERO,
        host_wait: false,
    }
}

// Property: the 24 h pause that the census wrote for the 403 rule of a host holds in collect from the next tick, and
// once the census took it out of the rows at an answer that is no 403, the next tick frees the host and leaves the
// rows with no pause; the next refusal of the host pauses it 60 s, not 6 h. When a refusal ended the rule, its
// shorter pause is the one that holds. A pause of 12 h or 24 h that the relay asked for is not of the rule: once it
// is over, a pause of 60 s of the census holds the host, and the run of collect keeps its wait. Source of truth:
// docs/spec/collect.md#backoff, rule 7 ("ends the rule, and with it the run of refusals of the host in both roles,
// with no quiet time (the one exception)") and the refusal wait ("can raise its wait and never lowers it"); the rows
// read with SQL.
#[tokio::test]
async fn end_of_the_403_rule() {
    let db = TempDb::new().await;
    let url = canonical("wss://shut.example.com").unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let host: i32 = db
        .postgres()
        .query_one("SELECT host FROM relay_url", &[])
        .await
        .unwrap()
        .get(0);
    let host = u32::try_from(host).unwrap();
    let census = Coordination::connect(&db.postgres_url()).await.unwrap();
    let lock = db.store().census_lock().await.unwrap();
    let table = Table::new(Arc::new(TokioClock::default()), &NetMetrics::default());
    let board = Board::default();
    board.add(relay, url.clone(), 1);
    let rows = Rows::start(
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        (table.clone(), Asks::default()),
        board,
        Actors::default(),
        Shares::default(),
        Lanes::each(|_| watch::channel(ColdBytes::default()).1),
    )
    .await;
    let shut = snapshot(Socket::Refused, Outcome::Refused(Refusal::Http(403)));
    let tick = async || {
        let now = SystemTime::now();
        rows.write(now, vec![(relay, shut.clone())]).await;
        now
    };
    let stored = async || -> Option<i32> {
        let sql = "SELECT refused_wait FROM relay_status WHERE refused_until IS NOT NULL";
        let row = db.postgres().query_opt(sql, &[]).await.unwrap();
        row.map(|r| r.get(0))
    };
    let wait = || table.paused(&url).map(|p| p.wait_s);
    let day = Duration::from_secs(86_400);

    for shorter in [None, Some(60)] {
        let now = tick().await;
        assert_eq!(wait(), None);
        lock.pause_403(host, now).await.unwrap();
        tick().await;
        tick().await;
        assert_eq!((wait(), stored().await), (Some(86_400), Some(86_400)));
        match shorter {
            None => lock.end_403(host, now).await.map(drop).unwrap(),
            Some(s) => {
                let over = now + day;
                let until = over + Duration::from_secs(60);
                census.pause_host(relay, over, until, s).await.unwrap();
            }
        }
        tick().await;
        assert_eq!(wait(), shorter.map(i32::unsigned_abs));
        assert_eq!(stored().await, shorter);
        if shorter.is_none() {
            let next = table.refused(&url, Refusal::Http(429), None, 0);
            assert_eq!(next.wait_s, 60);
            table.end_refusals(&url);
        }
    }

    for own in [43_200, 86_400] {
        table.end_refusals(&url);
        let clear = "UPDATE relay_status SET refused_until = NULL, refused_wait = NULL";
        db.postgres().batch_execute(clear).await.unwrap();
        let over = SystemTime::now() - Duration::from_secs(1);
        let began = over - Duration::from_secs(own);
        let wait_s = u32::try_from(own).unwrap();
        table.pause(
            &url,
            Pause {
                until_ms: unix_ms(over),
                wait_s,
            },
        );
        let written = i32::try_from(own).unwrap();
        census
            .pause_host(relay, began, over, written)
            .await
            .unwrap();
        let now = tick().await;
        assert_eq!((wait(), stored().await), (None, Some(written)));
        let until = now + Duration::from_secs(60);
        census.pause_host(relay, now, until, 60).await.unwrap();
        tick().await;
        assert_eq!((wait(), stored().await), (Some(wait_s), Some(60)));
    }
}

// Property: the outcome of a snapshot goes into the row as its words: a failure by the name of its check reason, a
// refusal by its answer, as `refusals_day` keys it; the columns of other writers keep the row's values. Source of
// truth: docs/spec/data.md#postgresql (`outcome_reason`: the check reason of census.md#check-result or the
// refused answer; `refusals_day` keys 429, 403, 503, rate-limited, notice_slow) and the reason list of
// docs/spec/census.md#check-result, by hand.
#[test]
fn outcome_words_and_kept_columns() {
    let cases = [
        (Outcome::Answered, "answered", None),
        (Outcome::Failed(CheckReason::Tls), "failed", Some("tls")),
        (
            Outcome::Failed(CheckReason::BlockedAddress),
            "failed",
            Some("blocked-address"),
        ),
        (Outcome::Refused(Refusal::Http(429)), "refused", Some("429")),
        (Outcome::Refused(Refusal::Http(403)), "refused", Some("403")),
        (Outcome::Refused(Refusal::Http(503)), "refused", Some("503")),
        (
            Outcome::Refused(Refusal::ClosedRateLimited),
            "refused",
            Some("rate-limited"),
        ),
        (
            Outcome::Refused(Refusal::Notice(RateWord::Slow)),
            "refused",
            Some("notice_slow"),
        ),
    ];
    let base = Tick::new(7);
    for (outcome, word, reason) in cases {
        let s = snapshot(Socket::Connected, outcome);
        let ours = Ours {
            cold: 5,
            invalid: None,
            revisit: None,
            history: None,
            no_other: None,
        };
        let t = tick(7, Some(&base), &s, ours);
        assert_eq!(t.outcome.map(relay_status::Outcome::as_str), Some(word));
        assert_eq!(t.outcome_reason.as_deref(), reason);
        assert_eq!(t.failed_run, i16::MAX, "a count past the column saturates");
        assert_eq!((t.cold_bytes, t.seen_on_no_other), (Some(5), None));
    }
}

// Property: the counts of the actors are in the row once, whatever the tick does: a tick whose write PostgreSQL
// refuses gives them back, one that cannot read the rows leaves them, and the next one that writes adds them with
// the later ones; the counts of a relay with no snapshot wait for the tick that has one. Source of truth:
// docs/spec/data.md#postgresql (the day counters), and the counts made here, summed by hand. Restricted: a trigger
// that refuses the write; a PostgreSQL that takes no connection.
#[tokio::test]
async fn counts_wait_for_a_tick_that_writes() {
    let db = TempDb::new().await;
    let mut ids = Vec::new();
    for url in ["wss://a.example.net", "wss://b.example.net"] {
        let url = canonical(url).unwrap();
        ids.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    let collect = Collecting::start(&db).await;
    let asked = |requests: u32, refused: u32| Asked {
        day: 20_000,
        requests,
        refusals: BTreeMap::from([("429", refused)]),
    };
    let add = |requests, refused| {
        let counts = ids.iter().map(|id| (*id, asked(requests, refused)));
        collect.0.asks.give_back(counts.collect());
    };
    let rows = async || -> Vec<(i32, i32, Option<serde_json::Value>)> {
        relay_status::list(db.postgres())
            .await
            .unwrap()
            .into_iter()
            .map(|l| (l.row.tick.relay, l.row.requests_day, l.row.refusals_day))
            .collect()
    };
    let s = |n: i64| at(day_ms(20_000, n * 10_000));
    let relay = |i: usize| i32::try_from(ids[i].0).unwrap();

    add(2, 1);
    let refuse = "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
                    $$ BEGIN RAISE EXCEPTION 'refused'; END $$; \
                  CREATE TRIGGER refused BEFORE INSERT ON relay_status EXECUTE FUNCTION refuse()";
    db.postgres().batch_execute(refuse).await.unwrap();
    collect.tick(&[relay(0)], s(0)).await;
    let accept = "DROP TRIGGER refused ON relay_status";
    db.postgres().batch_execute(accept).await.unwrap();
    assert_eq!(rows().await, []);

    add(1, 0);
    db.allow_connections(false).await;
    db.postgres()
        .execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap();
    collect.tick(&[relay(0)], s(1)).await;
    assert_eq!(rows().await, []);

    db.allow_connections(true).await;
    add(2, 1);
    collect.tick(&[relay(0)], s(2)).await;
    let of = |i: usize| (relay(i), 5, Some(serde_json::json!({"429": 2})));
    assert_eq!(rows().await, [of(0)]);
    collect.tick(&[relay(0), relay(1)], s(3)).await;
    assert_eq!(rows().await, [of(0), of(1)]);
}

// Property: only a running actor has a share. The tick after the actor of a relay stopped writes its last snapshot
// with no share. A relay that left while collect was down gives the next collect no snapshot: its first tick takes
// the share of the earlier process away and keeps every other column and the time of the row. The share of 0 of a
// relay that runs stays. Source of truth: docs/spec/flow.md#seen-on-no-other, the rows planted here.
#[tokio::test]
async fn only_a_running_actor_has_a_share() {
    let db = TempDb::new().await;
    let mut ids = Vec::new();
    for url in ["wss://a.example.net", "wss://b.example.net"] {
        let url = canonical(url).unwrap();
        let id = db.store().relay_id(&url, "operator").await.unwrap();
        ids.push(i32::try_from(id.0).unwrap());
    }
    let (left, runs) = (ids[0], ids[1]);
    let rows = async || relay_status::list(db.postgres()).await.unwrap();
    let shares = |rows: &[Listed]| -> Vec<Option<f32>> {
        rows.iter().map(|l| l.row.tick.seen_on_no_other).collect()
    };
    let s = |n: i64| at(day_ms(20_000, n * 10_000));

    let collect = Collecting::start(&db).await;
    collect.live(&[left], 100_000, s(0));
    collect.tick(&[left, runs], s(1)).await;
    let of_before = rows().await;
    assert_eq!(shares(&of_before), [Some(1.0), Some(0.0)]);

    collect.stopped(left);
    collect.tick(&[runs], s(2)).await;
    let ended = rows().await;
    assert_eq!(shares(&ended), [None, Some(0.0)]);
    assert_eq!(ended[0].row.tick.outcome_reason.as_deref(), Some("timeout"));

    // The row as the earlier process left it, with a probe field.
    let mut row = of_before[0].row.tick.clone();
    row.probed_at = Some(s(1));
    relay_status::upsert_changed(db.postgres(), s(3), std::slice::from_ref(&row))
        .await
        .unwrap();
    let next = Collecting::start(&db).await;
    next.tick(&[runs], s(4)).await;
    row.seen_on_no_other = None;
    let taken = rows().await;
    assert_eq!((&taken[0].row.tick, taken[0].row.at), (&row, s(3)));
    assert_eq!(taken[1].row.at, s(4));
}

// Property: the row of a relay says of its history what the last plan said. A collect whose plan has said nothing yet
// keeps the word of the earlier process. A relay whose actor stopped has none once its last snapshot is written, and
// one that left while collect was down has none from the first tick of the next collect. Source of truth:
// docs/spec/data.md#postgresql (`history`: NULL while collect does not read the relay), the words planted here.
#[tokio::test]
async fn only_a_running_actor_has_a_history_that_goes_on() {
    let db = TempDb::new().await;
    let mut ids = Vec::new();
    for url in ["wss://a.example.net", "wss://b.example.net"] {
        let url = canonical(url).unwrap();
        let id = db.store().relay_id(&url, "operator").await.unwrap();
        ids.push(i32::try_from(id.0).unwrap());
    }
    let (left, runs) = (ids[0], ids[1]);
    let said = async || -> Vec<Option<HistoryState>> {
        let rows = relay_status::list(db.postgres()).await.unwrap();
        rows.iter().map(|l| l.row.tick.history).collect()
    };
    let plan = |collect: &Collecting, states: &[(i32, HistoryState)]| {
        let states = states.iter().map(|(relay, state)| (id_of(*relay), *state));
        collect.0.board.history(states.collect());
    };
    let s = |n: i64| at(day_ms(20_000, n * 10_000));
    let (asking, done) = (HistoryState::Asking, HistoryState::Done);

    let collect = Collecting::start(&db).await;
    collect.tick(&[left, runs], s(1)).await;
    assert_eq!(said().await, [None, None]);
    plan(&collect, &[(left, asking), (runs, asking)]);
    collect.tick(&[left, runs], s(2)).await;
    assert_eq!(said().await, [Some(asking), Some(asking)]);
    plan(&collect, &[(left, asking), (runs, done)]);
    collect.tick(&[left, runs], s(3)).await;
    assert_eq!(said().await, [Some(asking), Some(done)]);

    let next = Collecting::start(&db).await;
    next.tick(&[left, runs], s(4)).await;
    assert_eq!(said().await, [Some(asking), Some(done)]);
    next.stopped(left);
    plan(&next, &[(runs, done)]);
    next.tick(&[runs], s(5)).await;
    next.tick(&[runs], s(6)).await;
    assert_eq!(said().await, [None, Some(done)]);

    let last = Collecting::start(&db).await;
    last.tick(&[left], s(7)).await;
    assert_eq!(said().await, [None, None]);
}

// Property: the reject counts of a day do not count in a later one, also when a collect of the later day took the
// share out of the row: the relay had 8 false signatures on day d and left while collect was down; a collect of day
// d + 1 starts without it, and a later one of that day has its actor again. Source of truth:
// docs/spec/data.md#postgresql (`invalid`: counts by reject reason today), the counts planted here.
#[tokio::test]
async fn a_cleared_share_keeps_the_day_of_its_row() {
    let db = TempDb::new().await;
    let url = canonical("wss://a.example.net").unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap();
    let relay = i32::try_from(id.0).unwrap();
    let invalid = async || {
        let rows = relay_status::list(db.postgres()).await.unwrap();
        let t = &rows[0].row.tick;
        (t.invalid.clone(), t.seen_on_no_other)
    };
    let (d, bad) = (20_000, serde_json::json!({"bad_sig": 8}));

    let collect = Collecting::start(&db).await;
    collect.live(&[relay], 100_000, at(day_ms(d, 0)));
    collect
        .0
        .board
        .rejected(id, day_ms(d, 1), &counts(&[("bad_sig", 8)]));
    collect.tick(&[relay], at(day_ms(d, 10_000))).await;
    assert_eq!(invalid().await, (Some(bad.clone()), Some(1.0)));

    let next = Collecting::start(&db).await;
    next.tick(&[], at(day_ms(d + 1, 10_000))).await;
    assert_eq!(invalid().await, (Some(bad), None));
    let last = Collecting::start(&db).await;
    last.tick(&[relay], at(day_ms(d + 1, 20_000))).await;
    assert_eq!(invalid().await, (None, None));
}

/// `n` whole days and `ms` more after 1970-01-01, UTC.
fn day_ms(n: i64, ms: i64) -> i64 {
    n * DAY_MS + ms
}

fn at(ms: i64) -> SystemTime {
    time(ms).unwrap()
}

fn counts(pairs: &[(&str, u32)]) -> BTreeMap<String, u32> {
    pairs.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect()
}

// Property: `invalid` counts the reject reasons of the session ends of one UTC day, by the day of each end:
// `skipped` and `out_of_filter` are not counted, `too_large` keeps its kind as the session rows key it; a later
// day starts again from its own counts and an end of an earlier day that comes late counts nowhere; a relay with
// no reject has no value. Source of truth: docs/spec/data.md#postgresql (`invalid`: counts by reject reason
// today), docs/spec/collect.md#verification (the reject reasons; `skipped` and `out_of_filter` are not errors;
// `too_large:<kind>`), the sums by hand. Race: the late end of the day before, after the first end of a day.
#[test]
fn invalid_counts_reject_reasons_of_the_day() {
    let board = Board::default();
    let (a, b) = (RelayId(1), RelayId(2));
    let d = 20_000;
    board.rejected(
        a,
        day_ms(d, 1_000),
        &counts(&[
            ("bad_sig", 2),
            ("skipped", 5),
            ("out_of_filter", 3),
            ("too_large:30023", 1),
            ("bad_json", 0),
        ]),
    );
    board.rejected(
        a,
        day_ms(d, DAY_MS - 1),
        &counts(&[("bad_sig", 1), ("bad_id", 4)]),
    );
    board.rejected(
        b,
        day_ms(d, 5),
        &counts(&[("skipped", 9), ("out_of_filter", 1)]),
    );
    let want = serde_json::json!({"bad_sig": 3, "bad_id": 4, "too_large:30023": 1});
    let of_day = board.invalid_on(at(day_ms(d, 0)));
    assert_eq!(of_day, HashMap::from([(a, want.clone())]));
    assert_eq!(board.invalid_on(at(day_ms(d, DAY_MS - 1))), of_day);

    // The next day: nothing yet, then its own counts; the late end of the day before counts nowhere.
    assert!(board.invalid_on(at(day_ms(d + 1, 0))).is_empty());
    board.rejected(a, day_ms(d + 1, 10), &counts(&[("missing_field", 1)]));
    board.rejected(a, day_ms(d, 20), &counts(&[("bad_sig", 7)]));
    assert_eq!(
        board.invalid_on(at(day_ms(d + 1, 30))),
        HashMap::from([(a, serde_json::json!({"missing_field": 1}))])
    );
    assert!(board.invalid_on(at(day_ms(d, 30))).is_empty());
}

fn listed(relay: i32, at_ms: i64, invalid: Option<serde_json::Value>) -> Listed {
    let mut tick = Tick::new(relay);
    tick.invalid = invalid;
    Listed {
        host_conns_full: None,
        url: format!("wss://r{relay}.example"),
        row: relay_status::RelayStatus {
            at: at(at_ms),
            tick,
            refused_until: None,
            refused_wait: None,
            refused_daily: false,
            refused_since: None,
            conns_full: None,
            day: None,
            conns_day: 0,
            requests_day: 0,
            refusals_day: None,
        },
    }
}

// Property: the first read of the rows takes the counts of its UTC day that an earlier process wrote, once: a row
// written on an earlier day gives nothing, a count of this process that came before the read is added to the
// row's, and a later read (after a write that failed) adds nothing again. Source of truth:
// docs/spec/data.md#postgresql (`invalid`: counts by reject reason today; `at`: the time of the last tick that
// wrote the row), the sums by hand. Race: a session end before the first read that succeeds. Hostile: a count that
// is no integer is not taken.
#[test]
fn restart_takes_the_counts_of_the_day_once() {
    let board = Board::default();
    let d = 20_000;
    let (a, b, c) = (RelayId(1), RelayId(2), RelayId(3));
    board.rejected(c, day_ms(d, 50), &counts(&[("bad_sig", 1)]));
    let rows = [
        listed(
            1,
            day_ms(d, 10),
            Some(serde_json::json!({"bad_sig": 2, "bad_id": "x"})),
        ),
        listed(
            2,
            day_ms(d - 1, DAY_MS - 1),
            Some(serde_json::json!({"bad_sig": 8})),
        ),
        listed(3, day_ms(d, 20), Some(serde_json::json!({"bad_sig": 4}))),
        listed(4, day_ms(d, 20), None),
    ];
    board.seed(&rows, at(day_ms(d, 100)));
    let want = HashMap::from([
        (a, serde_json::json!({"bad_sig": 2})),
        (c, serde_json::json!({"bad_sig": 5})),
    ]);
    assert_eq!(board.invalid_on(at(day_ms(d, 200))), want);
    assert!(!board.invalid_on(at(day_ms(d, 200))).contains_key(&b));
    board.seed(&rows, at(day_ms(d, 300)));
    assert_eq!(board.invalid_on(at(day_ms(d, 300))), want);
}

// Property: the row of a relay with no live connection by rule says why: with no live place, live budget, address
// cap or traffic limit, as the runner placed it, and in `probe` what its actor says. That of a relay in any other
// socket state says nothing, also when an older placement names it. Source of truth: docs/spec/collect.md#no-live,
// and the column in docs/spec/data.md#postgresql.
#[test]
fn no_live_says_its_reason() {
    let of = |socket, reason: Option<relays::Reason>, refuses: Option<net_status::NoLive>| {
        let ours = Ours {
            cold: 0,
            invalid: None,
            revisit: reason,
            history: None,
            no_other: None,
        };
        let status = Status {
            no_live: refuses,
            ..snapshot(socket, Outcome::Answered)
        };
        tick(7, None, &status, ours).no_live
    };
    let (budget, cap) = (relays::Reason::LiveBudget, relays::Reason::AddressCap);
    let (auth, blocked) = (
        net_status::NoLive::AuthRequired,
        net_status::NoLive::Blocked,
    );
    let words = [
        (
            Socket::Revisit,
            Some(budget),
            None,
            Some(NoLive::LiveBudget),
        ),
        (Socket::Revisit, Some(cap), None, Some(NoLive::AddressCap)),
        (
            Socket::Revisit,
            Some(relays::Reason::TrafficLimit),
            None,
            Some(NoLive::TrafficLimit),
        ),
        (Socket::Revisit, None, None, None),
        (Socket::Connected, Some(cap), None, None),
        (Socket::Probe, None, Some(auth), Some(NoLive::AuthRequired)),
        (Socket::Probe, None, Some(blocked), Some(NoLive::Blocked)),
        (
            Socket::Probe,
            Some(cap),
            Some(blocked),
            Some(NoLive::Blocked),
        ),
        (Socket::Probe, Some(cap), None, None),
        (Socket::Backoff, None, Some(blocked), None),
    ];
    for (socket, reason, refuses, want) in words {
        let found = of(socket, reason, refuses);
        assert_eq!(found, want, "{socket:?} {reason:?} {refuses:?}");
    }
}

// Property: a relay that left the registry, or that a person blocked, is not asked from the next read of the registry on;
// its last connection still finds its host.
#[test]
fn who_left_is_not_asked() {
    let board = Board::default();
    for n in [1, 2] {
        let url = bigbrotr_core::url::canonical(&format!("wss://r{n}.example")).unwrap();
        board.add(RelayId(n), url, n);
    }
    board.asks([RelayId(1), RelayId(2)].into());
    assert_eq!(board.relays(), [RelayId(1), RelayId(2)]);
    board.asks([RelayId(1)].into());
    assert_eq!(board.relays(), [RelayId(1)]);
    assert!(board.place(RelayId(2)).is_some());
}
