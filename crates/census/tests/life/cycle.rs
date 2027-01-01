use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_census::canary::Canary;
use bigbrotr_census::checks::Checks;
use bigbrotr_census::cycle::{self, SLICE_MS};
use bigbrotr_census::epochs::Epochs;
use bigbrotr_census::nip66::Publish;
use bigbrotr_core::Kind;
use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::relay_state::{self, Attempt, CheckReason, Open, Read, Slice, Writer};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_replay::{
    At, Config, Handle, Header, Hostile, Over, RATE_NOTICE, Rate, Refusal, Server, fixtures,
};
use bigbrotr_store::canon::{self, Daily};
use bigbrotr_store::chain;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::writer::RoundRow;
use tokio::sync::{mpsc, watch};

use crate::clock::STILL;
use crate::log::Text;
use crate::world::*;

/// `relays` normal replay relays, then one for each mode of `hostile`, with no stored event.
pub(crate) fn replay(relays: usize, hostile: Vec<Hostile>) -> Config {
    Config {
        corpus: Vec::new(),
        relays,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }
}

/// An upgrade answered with HTTP `status` and no header.
pub(crate) fn http(status: u16) -> Hostile {
    http_after(status, None)
}

/// As `http`, with `Retry-After: <retry_after_s>`.
pub(crate) fn http_after(status: u16, retry_after_s: Option<u32>) -> Hostile {
    Hostile::Refuse(Refusal::Upgrade {
        status,
        retry_after_s,
        headers: Vec::new(),
    })
}

/// The URL of relay `i` of `net` under the host name `host`.
pub(crate) fn url(net: &Handle, i: usize, host: &str) -> String {
    format!("ws://{host}:{}", net.addr(i).port())
}

/// (at, health, outcome, reason) of a log row, as the tests write it.
fn row(at: i64, health: &str, outcome: &str, reason: &str) -> (i64, String, String, String) {
    (at, health.into(), outcome.into(), reason.into())
}

/// The log rows of the rounds of `r`, with the `state` that each reason gives checked: `dormant` for `down-7d`, else
/// `active`.
async fn log(w: &World, r: &Relay) -> Vec<(i64, String, String, String)> {
    w.log(r)
        .await
        .into_iter()
        .map(|(at, state, health, outcome, reason)| {
            assert_eq!(state == "dormant", reason == "down-7d", "{at} {state}");
            (at, health, outcome, reason)
        })
        .collect()
}

fn words(state: &str, health: &str) -> (String, String) {
    (state.into(), health.into())
}

/// The time of each census `open` row of `r`, with its status and HTTP status, in order.
async fn opens(w: &World, r: &Relay) -> Vec<(i64, String, u16)> {
    w.db.clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(at), toString(status), ifNull(http_status, 0) FROM checks \
             WHERE type = 'open' AND written_by < 128 AND relay_url_id = ? ORDER BY at",
        )
        .bind(r.id.0)
        .fetch_all()
        .await
        .unwrap()
}

/// `(round, canary, status)` of each stored round.
pub(crate) async fn rounds(w: &World) -> Vec<(u32, String, String)> {
    w.db.clickhouse()
        .query("SELECT round, toString(canary), toString(status) FROM rounds ORDER BY round")
        .fetch_all()
        .await
        .unwrap()
}

// Property: collect alone moves no relay: after 7 days of failed connections to a relay that died and of deliveries
// from one that lives, both have the state and the health of their validation, and no log row. Then the census runs,
// and it alone moves them: the relay that answers its check is `up`, the dead one `unknown`, then `dormant` at its
// third failed round, 7 days after its validation; the rows of collect from before the census are in no round and count for
// nothing. Source of truth: docs/spec/census.md#exit-tests (`cycle::one_executor`) and #canary ("Gaps").
#[tokio::test]
async fn one_executor() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(2, Vec::new())).await.unwrap();
    let dies = w.relay(&url(&net, 0, "dies.test"), 0, T0 - MIN).await;
    let lives = w.relay(&url(&net, 1, "lives.test"), 0, T0 - MIN).await;
    for r in [&dies, &lives] {
        let rows = w.collect.connect(r, T0 - MIN).await;
        w.collect.write(rows, T0).await;
        w.socket(r, "connected").await;
    }
    net.kill(0).await;
    for day in 0..7 {
        let at = T0 + day * DAY;
        let mut rows: Vec<_> = w.collect.live(&lives, at).await.into_iter().collect();
        assert!(w.collect.live(&dies, at).await.is_none());
        for k in 0..9 {
            rows.extend(w.collect.connect(&dies, at + k * 20_000).await);
        }
        w.collect.write(rows, at + SLICE_MS).await;
    }
    for r in [&dies, &lives] {
        assert_eq!(w.health(r).await, words("active", "unknown"));
        assert_eq!(w.log(r).await, []);
    }

    let start = T0 + 7 * DAY;
    w.clock.set(start);
    w.start().await;
    for k in 1..=3 {
        w.judge(start + k * 30 * MIN).await;
    }
    w.stop().await;
    assert_eq!(w.health(&lives).await, words("active", "up"));
    assert_eq!(
        log(&w, &lives).await,
        [row(start, "up", "answered", "round")]
    );
    assert_eq!(w.health(&dies).await, words("dormant", "unknown"));
    let at = opens(&w, &dies).await;
    assert_eq!(at.len(), 3, "{at:?}");
    assert_eq!(
        log(&w, &dies).await,
        [
            row(at[0].0, "unknown", "failed", "round"),
            row(at[2].0, "unknown", "failed", "down-7d"),
        ]
    );
}

// Property: `up` needs an answer of NIP-01: a relay that upgrades and never answers a `REQ` stays `unknown`, then
// becomes `down`, and is never `up`; one that answers `CLOSED auth-required:` is `up` and stays so; and a connection of
// collect that opened with no `read` row is no round. Source of truth: docs/spec/census.md#exit-tests
// (`cycle::health_needs_answer`), #health-evidence (the table of the outcomes; an `open` with no `read` is no round).
#[tokio::test]
async fn health_needs_answer() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(1, vec![Hostile::NoEose, Hostile::AuthRead]))
        .await
        .unwrap();
    let half = w.relay(&url(&net, 0, "half.test"), 3, T0 - MIN).await;
    let auth = w.relay(&url(&net, 2, "auth.test"), 3, T0 - MIN).await;
    w.start().await;
    // It enters the registry now, so the rounds that wait for its timeout check it alone.
    let silent = w.relay(&url(&net, 1, "silent.test"), 0, T0 + MIN).await;
    w.judge_silent(T0 + 30 * MIN, &silent).await;
    // In a slice with no check of it, collect opened a connection to `half` that read nothing.
    w.judge(T0 + 35 * MIN).await;
    let mut open = w.collect.connect(&half, T0 + 36 * MIN).await;
    open.truncate(1);
    w.collect.write(open, T0 + 36 * MIN).await;
    w.judge(T0 + 45 * MIN).await;
    for k in 2..=3 {
        w.judge_silent(T0 + k * 30 * MIN, &silent).await;
    }
    w.judge(T0 + 100 * MIN).await;
    w.stop().await;

    let at = opens(&w, &silent).await;
    assert!(at.iter().all(|o| o.1 == "ok"), "{at:?}");
    assert_eq!(
        log(&w, &silent).await,
        [
            row(at[0].0, "unknown", "failed", "round"),
            row(at[2].0, "down", "failed", "round"),
        ]
    );
    for r in [&half, &auth] {
        assert_eq!(opens(&w, r).await.len(), 2);
        assert_eq!(log(&w, r).await, [row(T0, "up", "answered", "round")]);
        assert_eq!(w.health(r).await, words("active", "up"));
    }
}

// Property: a relay that the user blocks during a round stays `blocked`: the failures of the round change nothing of
// it, whether the block comes before the census reads the registry or while it writes its judgement (the block holds
// the row, the census waits for it and finds the row changed), and the census checks the relay never again, also at
// its later check points. Source of truth: docs/spec/census.md#registry-writes ("no judgement writes over a `relay
// block`"), #life-cycle ("only the user blocks"); the rows read with SQL and the connections that the relays counted.
#[tokio::test]
async fn block_wins() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(2, Vec::new())).await.unwrap();
    let before = w.relay(&url(&net, 0, "before.test"), 5, T0 - MIN).await;
    let during = w.relay(&url(&net, 1, "during.test"), 5, T0 - MIN).await;
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    for i in 0..2 {
        net.kill(i).await;
    }
    let mut rows = Vec::new();
    for r in [&before, &during] {
        for k in 0..3 {
            let at = T0 + SLICE_MS + 10_000 + k * 1_000;
            rows.extend(w.collect.connect(r, at).await);
        }
    }
    w.collect.write(rows, T0 + SLICE_MS + 20_000).await;
    for i in 0..2 {
        net.restart(i).await.unwrap();
    }

    let user = Coordination::connect(&w.db.postgres_url()).await.unwrap();
    user.relay_block(&canonical(&before.url).unwrap(), &w.clock)
        .await
        .unwrap();
    let pg = w.db.postgres();
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "UPDATE relay_url SET state = 'excluded', health = 'unknown', state_at = $2 WHERE id = $1",
        &[&during.id.0.cast_signed(), &at(w.clock.now())],
    )
    .await
    .unwrap();
    w.close(T0 + 2 * SLICE_MS);
    let waits = "SELECT count(*) FROM pg_locks WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid))";
    let first = std::time::Instant::now();
    while pg.query_one(waits, &[]).await.unwrap().get::<_, i64>(0) == 0 {
        assert!(first.elapsed() < DEADLINE, "no judgement waits for the row");
    }
    pg.batch_execute("COMMIT").await.unwrap();
    w.opened(T0 + 3 * SLICE_MS).await;
    // Their check points: 25 and 55 min.
    w.judge(T0 + 5 * SLICE_MS).await;
    w.judge(T0 + 11 * SLICE_MS).await;
    w.judge(T0 + 12 * SLICE_MS).await;
    w.stop().await;

    for (i, r) in [&before, &during].into_iter().enumerate() {
        assert_eq!(w.health(r).await, words("excluded", "unknown"));
        assert_eq!(log(&w, r).await, [row(T0, "up", "answered", "round")]);
        assert_eq!(opens(&w, r).await.len(), 1);
        assert_eq!(net.counters(i).upgrades.len(), 1);
    }
    assert!(rounds(&w).await.iter().all(|r| r.2 == "ok"));
}

// Property: rounds sent through `Epochs` have one number each, in the order of their sending, also after a round that
// was opened, took checks and was dropped: its checks are not stored, and its number goes to the next round. Each
// `relay_latest` row names a stored check of its round. Two rounds open at once, and the checks of a dropped round used
// again, do not compile (the examples of `epochs`). Source of truth: docs/spec/census.md#storage (checks before the
// `relay_latest` and `rounds` rows that cite them), docs/spec/data.md#census-ids; the rows read with SQL.
#[tokio::test]
async fn epoch_tokens() {
    let w = World::new().await;
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let r = w.relay(&url(&net, 0, "r.test"), 0, T0 - MIN).await;
    let store = w.db.store_as("census").await;
    let held = cycle::start(&store, &w.clock, STILL).await.unwrap();
    let dialer = w.dialer().await;
    let mut checks = Checks::new(&dialer, STILL, None);
    let (rows, taken) = mpsc::channel(1);
    let (acks, acked) = watch::channel(None);
    let chain = tokio::spawn(chain::census::run(taken, w.writer().await, acks));
    let mut epochs = Epochs::new(rows, acked, held.first());
    let row = |k: i64| RoundRow {
        started_ms: T0 + k * SLICE_MS,
        finished_ms: T0 + (k + 1) * SLICE_MS,
        canary_ok: true,
        unknown: false,
        subjects: 1,
        families: None,
        vantage: String::new(),
        vantage_asn: None,
        clock_offset_s: None,
    };
    for k in 0..3 {
        w.clock.set(T0 + k * SLICE_MS);
        let found = checks
            .round(&store, &w.clock, T0 + k * SLICE_MS, T0 + (k + 1) * SLICE_MS)
            .await
            .unwrap();
        assert_eq!(found.rows.len(), 6);
        let mut round = epochs.open().await.unwrap();
        round.checks(held.lock(), found.rows).await.unwrap();
        // The second one is dropped.
        if k != 1 {
            round.send(row(k), |_| Health::Up).await.unwrap();
        }
    }
    assert_eq!(epochs.next(), 3);
    drop(epochs);
    chain.await.unwrap();

    let ch = w.db.clickhouse();
    let rounds: Vec<(u32, i64)> = ch
        .query("SELECT round, toUnixTimestamp64Milli(started) FROM rounds ORDER BY round")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(rounds, [(1, T0), (2, T0 + 2 * SLICE_MS)]);
    let stored: Vec<(String, u32, i64, u32)> = ch
        .query("SELECT toString(type), relay_url_id, toUnixTimestamp64Milli(at), round FROM checks ORDER BY at, type")
        .fetch_all()
        .await
        .unwrap();
    // The checks of the host name no relay.
    let check = |kind: &str, at, round| {
        let relay = if matches!(kind, "dns" | "ssl") {
            0
        } else {
            r.id.0
        };
        (kind.to_owned(), relay, at, round)
    };
    assert_eq!(
        stored,
        [
            check("open", T0, 1),
            check("read", T0, 1),
            check("nip11", T0, 1),
            check("http", T0, 1),
            check("dns", T0, 1),
            check("ssl", T0, 1),
            check("open", T0 + 2 * SLICE_MS, 2),
            check("read", T0 + 2 * SLICE_MS, 2),
            check("nip11", T0 + 2 * SLICE_MS, 2),
            check("http", T0 + 2 * SLICE_MS, 2),
            check("dns", T0 + 2 * SLICE_MS, 2),
            check("ssl", T0 + 2 * SLICE_MS, 2),
        ]
    );
    let latest: Vec<(String, u32, i64)> = ch
        .query("SELECT toString(type), relay_url_id, toUnixTimestamp64Milli(at) FROM relay_latest")
        .fetch_all()
        .await
        .unwrap();
    assert!(!latest.is_empty());
    for l in &latest {
        assert!(
            stored.iter().any(|s| (&s.0, s.1, s.2) == (&l.0, l.1, l.2)),
            "{latest:?}"
        );
    }
}

/// The outcome in force at `at` by the log rows `log`: that of the last one at or before it.
fn in_force(log: &[(i64, String, String, String)], at: i64) -> &str {
    log.iter()
        .rev()
        .find(|l| l.0 <= at)
        .map_or("", |l| l.2.as_str())
}

// Property: a relay that limits the connections of one address and answers on the sockets that collect holds is never
// judged by its limit: over 30 simulated days each census check of a relay that answers the third connection with 503,
// and of one that lets it time out, is a `limited` round, health stays `up`, collect keeps both sockets of each, and
// the log holds the outcome. Then the process of the first one stops behind its proxy, which goes on with 503 while
// collect holds a socket to another relay of the host: its rounds are `limited` up to 7 days after its last answered
// round and failed after it, and the third failed one makes it `dormant`. Source of truth: docs/spec/census.md
// #exit-tests (`cycle::live_socket_limits`), #health-evidence (`limited`, the 7-day bound), #life-cycle (`down-7d`:
// down with the last answer 7 days old, so the round that makes it `down` makes it `dormant`).
#[tokio::test]
async fn live_socket_limits() {
    let mut w = World::new().await;
    let limit = |over| Hostile::LimitConn {
        per_address: 2,
        over,
    };
    let paths = vec![
        (At::Exact("/a".into()), 1),
        (At::Exact("/sibling".into()), 0),
    ];
    let net = Server::spawn_with_paths(
        replay(1, vec![limit(Over::Http503), limit(Over::Drop)]),
        vec![paths],
    )
    .await
    .unwrap();
    let port = net.addr(0).port();
    let a = w
        .relay(&format!("ws://proxy.test:{port}/a"), 0, T0 - MIN)
        .await;
    let sibling = w
        .relay(&format!("ws://proxy.test:{port}/sibling"), 3, T0 - MIN)
        .await;
    for (r, at) in [(&a, T0 + 1_000), (&a, T0 + 2_000), (&sibling, T0 + 3_000)] {
        let rows = w.collect.connect(r, at).await;
        w.collect.write(rows, at).await;
        w.socket(r, "connected").await;
    }
    w.start().await;
    // It enters the registry now, so the rounds that wait for its timeout check it alone.
    let drops = w.relay(&url(&net, 2, "drops.test"), 1, T0 + MIN).await;
    for at in [T0 + 90_000, T0 + 91_000] {
        let rows = w.collect.connect(&drops, at).await;
        w.collect.write(rows, at).await;
    }
    w.socket(&drops, "connected").await;

    // Every 12 hours, the slice with the check of `a`, then the one with the check of `drops`.
    let mut from = T0;
    for k in 0..=60 {
        let slice = T0 + k * 12 * HOUR;
        if k > 0 {
            w.deliveries(&[&a, &drops, &sibling], from).await;
            w.judge(slice).await;
            from = slice;
        }
        w.deliveries(&[&a, &drops, &sibling], from).await;
        w.judge_silent(slice + SLICE_MS, &drops).await;
        from = slice + SLICE_MS;
    }
    assert_eq!((w.collect.holds(&a), w.collect.holds(&drops)), (2, 2));
    w.deliveries(&[&a, &drops, &sibling], from).await;
    // The last slice in which `a` answered.
    let answered = from;
    net.stop_backend(1);
    w.socket(&a, "backoff").await;
    let mut slice = T0 + 30 * DAY;
    for _ in 1..=17 {
        slice += 12 * HOUR;
        w.judge(slice).await;
        w.deliveries(&[&a, &drops, &sibling], slice).await;
    }
    assert_eq!(w.collect.holds(&a), 0);
    w.judge(slice + SLICE_MS).await;
    w.stop().await;

    for (r, http) in [(&a, 503), (&drops, 0)] {
        let log = log(&w, r).await;
        let checks: Vec<_> = opens(&w, r)
            .await
            .into_iter()
            .filter(|o| o.0 < answered + SLICE_MS)
            .collect();
        assert_eq!(checks.len(), 61, "{}", r.url);
        for (at, status, code) in &checks {
            assert_eq!((status.as_str(), *code), ("fail", http), "{at}");
            assert_eq!(in_force(&log, *at), "limited", "{at}");
        }
        let until = log.iter().filter(|l| l.0 <= answered);
        // `unknown` until the first answer of the relay.
        let healths: Vec<&str> = until.map(|l| l.1.as_str()).collect();
        assert_eq!(healths.iter().find(|h| **h != "unknown"), Some(&"up"));
        assert!(
            healths
                .iter()
                .skip_while(|h| **h == "unknown")
                .all(|h| *h == "up"),
            "{healths:?}"
        );
    }
    assert_eq!(w.health(&drops).await, words("active", "up"));

    let after: Vec<_> = log(&w, &a)
        .await
        .into_iter()
        .filter(|l| l.0 > answered)
        .collect();
    let at: Vec<i64> = opens(&w, &a)
        .await
        .into_iter()
        .map(|o| o.0)
        .filter(|at| *at > answered)
        .collect();
    let failed: Vec<i64> = at
        .iter()
        .copied()
        .filter(|at| at - answered > 7 * DAY)
        .collect();
    assert_eq!(failed.len(), 3);
    assert_eq!(
        after,
        [
            row(at[0], "up", "limited", "round"),
            row(failed[0], "up", "failed", "round"),
            row(failed[2], "unknown", "failed", "down-7d"),
        ]
    );
    assert_eq!(w.health(&a).await, words("dormant", "unknown"));
}

// Property: a relay that refuses each new connection with 429 while it answers on the live socket of collect is never
// judged by the refusals: over 30 simulated days every round with a census check is `limited`, the relay stays `active`
// and `up`, and at the end collect reads a new event on the socket that it opened on the first day. Source of truth:
// docs/spec/census.md#exit-tests (`cycle::refusing_live_answers`), #health-evidence (`limited` and a `live` row).
#[tokio::test]
async fn refusing_live_answers() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let r = w.relay(&url(&net, 0, "refuses.test"), 0, T0 - MIN).await;
    let rows = w.collect.connect(&r, T0 + 1_000).await;
    w.collect.write(rows, T0 + 1_000).await;
    w.socket(&r, "connected").await;
    net.set_hostile(0, Some(http(429))).unwrap();
    w.start().await;
    for k in 0..60 {
        w.deliveries(&[&r], T0 + k * 12 * HOUR).await;
        w.judge(T0 + (k + 1) * 12 * HOUR).await;
    }
    let last = T0 + 30 * DAY;
    w.deliveries(&[&r], last).await;
    w.judge(last + SLICE_MS).await;
    w.stop().await;

    let at = opens(&w, &r).await;
    assert_eq!(at.len(), 61);
    assert!(
        at.iter().all(|o| (o.1.as_str(), o.2) == ("fail", 429)),
        "{at:?}"
    );
    assert_eq!(
        log(&w, &r).await,
        [
            row(at[0].0, "unknown", "limited", "round"),
            row(T0 + 1_000, "up", "answered", "round"),
            row(at[1].0, "up", "limited", "round"),
        ]
    );
    assert_eq!(w.health(&r).await, words("active", "up"));
    // Of the kind that the live `REQ` of `Collect::connect` asks.
    let mut events = fixtures::synthetic(20).into_iter();
    let event = events.find(|e| e.kind == Kind(1)).unwrap();
    let id: String = event.id.0.iter().map(|b| format!("{b:02x}")).collect();
    net.publish(0, event);
    assert_eq!(w.collect.event(&r).await, id);
}

// Property: a relay that refuses this installation is never judged by it: HTTP 429, 401, 402, 403, 451 and 503 with
// `Retry-After` on the upgrade, `CLOSED rate-limited:` and a `NOTICE` about the rate leave the health `up` after 100 rounds, and no
// connection of the census comes in the pause of the host, which is in the rows that collect reads. The run reads
// "waiting (rate limit)" before 7 days and "refuses this installation" after them; after 30 days the relay is `dormant`
// with the reason `refused-30d`, with one connection a day, and its first answered round makes it `active`. An HTTP 503
// without `Retry-After`, with no socket to its host, is a failure: `down`, then `dormant` with `down-7d`. Source of
// truth: docs/spec/census.md#exit-tests (`cycle::refused_never_judges`), #refusals (the table), #life-cycle; the rows
// read with SQL and the connections that the replay relays counted. The fourth element of a `CLOSED`, a wait in ms:
// the tests of `net::msg`.
#[tokio::test]
async fn refused_never_judges() {
    const HALF_DAY: i64 = 12 * HOUR;
    let mut w = World::new().await;
    w.load_map().await;
    let net = Server::spawn(replay(9, Vec::new())).await.unwrap();
    let mut relays = Vec::new();
    for i in 0..9 {
        let url = url(&net, i, &format!("refuses{i}.test"));
        relays.push(w.relay(&url, 0, T0 - MIN).await);
    }
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    let modes = [
        http(429),
        http(401),
        http(402),
        http(403),
        http(451),
        Hostile::Refuse(Refusal::Upgrade {
            status: 503,
            retry_after_s: Some(7_200),
            headers: Vec::new(),
        }),
        Hostile::Refuse(Refusal::RateLimited { per_minute: 0 }),
        Hostile::Refuse(Refusal::Notice(RATE_NOTICE)),
        http(503),
    ];
    for (i, mode) in modes.into_iter().enumerate() {
        net.set_hostile(i, Some(mode)).unwrap();
    }
    let (refusing, failing) = (&relays[..8], &relays[8]);
    // Each pause of a host as a role reads it, with the time of the read.
    let mut pauses = Vec::new();
    for k in 2..=101 {
        w.judge(T0 + k * SLICE_MS).await;
        for r in refusing {
            if let Some(until) = w.host(r).await.refused_until {
                pauses.push((r.id.0, w.clock.now(), until));
            }
        }
    }
    let first = "SELECT toUnixTimestamp64Milli(min(at)) FROM checks WHERE relay_url_id = ? AND status = 'fail' AND type != 'nip11'";
    let mut since = Vec::new();
    for r in refusing {
        assert_eq!(w.health(r).await, words("active", "up"), "{}", r.url);
        let at: i64 =
            w.db.clickhouse()
                .query(first)
                .bind(r.id.0)
                .fetch_one()
                .await
                .unwrap();
        assert_eq!(w.refused_since(r).await, Some(at), "{}", r.url);
        since.push(at);
    }
    assert_eq!(w.health(failing).await, words("active", "down"));
    assert_eq!(w.refused_since(failing).await, None);

    let step = async |w: &mut World, days: std::ops::RangeInclusive<i64>| {
        for k in days.start() * 2..=days.end() * 2 {
            w.judge(T0 + k * HALF_DAY).await;
        }
    };
    let say = async |w: &World, text: &str| {
        for (r, since) in refusing.iter().zip(&since) {
            let line = w.refusal_line(r).await.unwrap();
            let text = text.replace("{since}", &since.to_string());
            assert!(line.starts_with(&text), "{}: {line}", r.url);
        }
    };
    step(&mut w, 1..=6).await;
    say(&w, "waiting (rate limit)").await;
    step(&mut w, 7..=8).await;
    say(&w, "refuses this installation since {since} (").await;
    // The reconnects of collect are rounds of the relay that is down: the third failed one in a row.
    let mut rows = Vec::new();
    for k in 0..3 {
        rows.extend(w.collect.connect(failing, T0 + 8 * DAY + k * 20_000).await);
    }
    w.collect.write(rows, T0 + 8 * DAY + 2 * MIN).await;
    step(&mut w, 9..=29).await;
    say(&w, "refuses this installation since {since} (").await;
    for r in refusing {
        assert_eq!(w.health(r).await, words("active", "up"), "{}", r.url);
    }
    // The run of a relay with one connection a day is 30 days old at its check of day 31.
    step(&mut w, 30..=32).await;
    let reason = async |w: &World, r: &Relay| w.log(r).await.pop().unwrap().4;
    for r in refusing {
        assert_eq!(w.health(r).await, words("dormant", "unknown"), "{}", r.url);
        assert_eq!(reason(&w, r).await, "refused-30d");
    }
    assert_eq!(w.health(failing).await, words("dormant", "unknown"));
    assert_eq!(reason(&w, failing).await, "down-7d");

    let upgrades = || -> Vec<usize> { (0..8).map(|i| net.counters(i).upgrades.len()).collect() };
    let before = upgrades();
    step(&mut w, 33..=36).await;
    let daily: Vec<usize> = upgrades().iter().zip(&before).map(|(n, b)| n - b).collect();
    assert_eq!(daily, [4; 8]);
    for i in 0..8 {
        net.set_hostile(i, None).unwrap();
    }
    step(&mut w, 37..=38).await;
    w.stop().await;
    for r in refusing {
        assert_eq!(w.health(r).await, words("active", "up"), "{}", r.url);
        assert_eq!(w.refused_since(r).await, None);
        for (at, status, _) in opens(&w, r).await {
            let paused = pauses.iter().any(|(id, read, until)| {
                *id == r.id.0 && *read < at && *until > crate::world::at(at)
            });
            assert!(
                !paused || status == "skip",
                "{}: a connection at {at} in a pause",
                r.url
            );
        }
    }
    assert!(pauses.len() > 100, "{}", pauses.len());
}

// Property: after 7 days of HTTP 403 alone the pause of the host is 24 h, written into the rows of all its relays, so a
// relay gets one connection a day from the census. The stand-in for collect dials only when the test says so: that
// collect drops the actors of the host is a property of collect (docs/spec/collect.md#backoff, rule 7). The line reads
// "(HTTP 403; one connection a day)", and with `cf-mitigated` "blocked by the CDN's bot protection". A relay of the
// same host keeps the live socket of collect, which delivers, stays `up` and has no such line. The first 101 ends the
// pause and the run of refusals of the host: the next refusal pauses the host for 60 s, not for the wait that the run
// had reached. A first answer of 429 that asks for 24 h ends the rule too, and its pause is the relay's own: the
// judgement of that round does not take it away, and the next refusal doubles its wait, up to 6 h.
// Source of truth: docs/spec/census.md#exit-tests (`cycle::blocked_403_daily`), #refusals, docs/spec/collect.md#backoff
// (rule 7, "no quiet time"); the pause read with SQL and the connections that the replay relays counted.
#[tokio::test]
async fn blocked_403_daily() {
    let mut w = World::new().await;
    w.load_map().await;
    let paths = vec![
        (At::Exact("/shut".into()), 0),
        (At::Exact("/live".into()), 1),
    ];
    let net = Server::spawn_with_paths(replay(3, Vec::new()), vec![paths])
        .await
        .unwrap();
    let door = |path: &str| format!("ws://door.test:{}/{path}", net.addr(0).port());
    let shut = w.relay(&door("shut"), 0, T0 - MIN).await;
    let live = w.relay(&door("live"), 3, T0 - MIN).await;
    let cdn = w.relay(&url(&net, 2, "cdn.test"), 0, T0 - MIN).await;
    let rows = w.collect.connect(&live, T0 + 1_000).await;
    w.collect.write(rows, T0 + 1_000).await;
    w.socket(&live, "connected").await;
    net.set_hostile(0, Some(http(403))).unwrap();
    let challenge = Refusal::Upgrade {
        status: 403,
        retry_after_s: None,
        headers: vec![(Header::CfMitigated, "challenge".to_owned())],
    };
    net.set_hostile(2, Some(Hostile::Refuse(challenge)))
        .unwrap();

    w.start().await;
    let mut from = T0;
    let mut go = async |w: &mut World, to: i64| {
        w.deliveries(&[&live], from).await;
        w.judge(to).await;
        from = to;
    };
    for k in 1..=14 {
        go(&mut w, T0 + k * 12 * HOUR).await;
    }
    let week = T0 + 7 * DAY;
    let upgrades = || [0, 1, 2].map(|i| net.counters(i).upgrades.len());
    let before = upgrades();
    // Every 2 hours for 4 days, each time with a check point of `shut` and `cdn`.
    for k in 1..=48 {
        go(&mut w, week + k * 2 * HOUR).await;
        let host = w.host(&live).await;
        let last = week + (k * 2 * HOUR).div_euclid(DAY) * DAY;
        // The 403 of the open round gets its pause at its judgement.
        if (k * 2 * HOUR) % DAY != 0 {
            assert_eq!(
                (host.refused_until, host.refused_wait),
                (Some(at(last + DAY)), Some(86_400)),
                "{k}"
            );
        }
    }
    let after = upgrades();
    assert_eq!([0, 1, 2].map(|i| after[i] - before[i]), [4, 0, 4]);
    assert_eq!(
        w.refusal_line(&shut).await.unwrap(),
        format!("refuses this installation since {T0} (HTTP 403; one connection a day)")
    );
    assert_eq!(
        w.refusal_line(&cdn).await.unwrap(),
        format!(
            "blocked by the CDN's bot protection since {T0} (HTTP 403, cf-mitigated challenge; one connection a day)"
        )
    );
    assert_eq!(w.refusal_line(&live).await, None);
    assert_eq!(w.health(&live).await, words("active", "up"));
    assert_eq!(w.collect.holds(&live), 1);

    net.set_hostile(0, None).unwrap();
    go(&mut w, week + 5 * DAY).await;
    go(&mut w, week + 5 * DAY + SLICE_MS).await;
    let host = w.host(&live).await;
    assert_eq!((host.refused_until, host.refused_wait), (None, None));
    assert_eq!(w.refusal_line(&shut).await, None);
    assert_eq!(w.health(&shut).await, words("active", "up"));
    assert_eq!(w.host(&cdn).await.refused_wait, Some(86_400));

    net.set_hostile(0, Some(http(429))).unwrap();
    go(&mut w, week + 5 * DAY + 30 * MIN).await;
    assert_eq!(w.host(&shut).await.refused_wait, Some(60));

    net.set_hostile(2, Some(http_after(429, Some(86_400))))
        .unwrap();
    let last = upgrades()[2];
    go(&mut w, week + 6 * DAY).await;
    go(&mut w, week + 6 * DAY + SLICE_MS).await;
    assert_eq!(upgrades()[2], last + 1);
    let host = w.host(&cdn).await;
    assert_eq!(host.refused_wait, Some(86_400));
    assert!(host.refused_until >= Some(at(week + 6 * DAY)));
    net.set_hostile(2, Some(http(429))).unwrap();
    let mut k = 0;
    while upgrades()[2] == last + 1 {
        k += 1;
        assert!(k <= 60, "no check after the pause");
        go(&mut w, week + 6 * DAY + k * 30 * MIN).await;
    }
    assert_eq!(w.host(&cdn).await.refused_wait, Some(21_600));
    w.stop().await;
    assert_eq!(w.collect.holds(&live), 1);
}

// Property: the failed connections of collect to a relay that died are rounds of it by their time, three in a row for
// one, also over the end of a slice: the third is a failed round and the ninth makes it `down`, each at the time of its row and
// in the round that holds it. In rounds stored `unknown` nine failed connections give no failed round, and they start
// no run: with two more after the outage the relay stays `up`. Source of truth: docs/spec/census.md#health-evidence
// ("Three sources of rounds", "Rows are judged by time"), #exit-tests (`cycle::collect_rows_by_time`).
#[tokio::test]
async fn collect_rows_by_time() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(2, Vec::new())).await.unwrap();
    let dies = w.relay(&url(&net, 0, "dies.test"), 5, T0 - MIN).await;
    let outage = w.relay(&url(&net, 1, "outage.test"), 5, T0 - MIN).await;
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    net.kill(0).await;
    let mut failed = Vec::new();
    for (slice, fails) in [(1, 2), (2, 4), (3, 3)] {
        let from = T0 + slice * SLICE_MS;
        let mut rows = Vec::new();
        for k in 0..fails {
            let at = from + 7_000 + k * 40_000;
            failed.push((at, slice + 1));
            rows.extend(w.collect.connect(&dies, at).await);
        }
        w.collect.write(rows, from + SLICE_MS - 1_000).await;
        w.judge(from + SLICE_MS).await;
    }
    assert_eq!(
        log(&w, &dies).await,
        [
            row(T0, "up", "answered", "round"),
            row(failed[2].0, "up", "failed", "round"),
            row(failed[8].0, "down", "failed", "round"),
        ]
    );
    let of: Vec<i32> = w
        .db
        .postgres()
        .query(
            "SELECT round FROM relay_state_log WHERE relay_url_id = $1 AND round_outcome = 'failed' ORDER BY at",
            &[&dies.id.0.cast_signed()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(
        of.iter().map(|r| i64::from(*r)).collect::<Vec<_>>(),
        [failed[2].1, failed[8].1]
    );

    // The network of this host goes: the relay and the canary with it.
    net.kill(1).await;
    w.canaries.net.cut_all().await;
    for slice in 4..=7 {
        let from = T0 + slice * SLICE_MS;
        let fails = if slice == 7 {
            w.canaries.net.restore_all().await.unwrap();
            2
        } else {
            3
        };
        let mut rows = Vec::new();
        for k in 0..fails {
            rows.extend(w.collect.connect(&outage, from + 7_000 + k * 40_000).await);
        }
        w.collect.write(rows, from + SLICE_MS - 1_000).await;
        w.judge(from + SLICE_MS).await;
    }
    w.stop().await;
    let unknown: Vec<u32> = rounds(&w)
        .await
        .into_iter()
        .filter(|r| (r.1.as_str(), r.2.as_str()) == ("fail", "unknown"))
        .map(|r| r.0)
        .collect();
    assert_eq!(unknown, [5, 6, 7]);
    let log = log(&w, &outage).await;
    assert!(
        log.iter().all(|l| l.2 != "failed" && l.1 == "up"),
        "{log:?}"
    );
    assert_eq!(w.health(&outage).await, words("active", "up"));
}

/// One `checks` row as the test reads it: method, type, status, reason, HTTP status, the flags (1: `Retry-After`, 2:
/// `cf-mitigated`, 4: `auth_challenge`), `host_sockets`, `at` and `last_at`.
type Row = (u8, String, String, String, u16, u8, u16, i64, i64);

/// The log of each relay computed again from `checks` and `rounds`: `core::relay_state` over the slices that the test
/// builds from SQL, each relay `active` `unknown` from `validated_ms`.
async fn computed(w: &World, relays: &[&Relay], validated_ms: i64) -> BTreeMap<u32, Vec<LogRow>> {
    let ch = w.db.clickhouse();
    let rounds: Vec<(u32, i64, i64, String)> = ch
        .query(
            "SELECT round, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(finished), toString(status) \
             FROM rounds ORDER BY round",
        )
        .fetch_all()
        .await
        .unwrap();
    let status = |s: &str| serde_json::from_value::<CheckStatus>(s.into()).unwrap();
    let reason =
        |s: &str| (!s.is_empty()).then(|| serde_json::from_value::<CheckReason>(s.into()).unwrap());
    let mut out = BTreeMap::new();
    for r in relays {
        let rows: Vec<Row> = ch
            .query(
                "SELECT written_by, toString(type), toString(status), toString(reason), ifNull(http_status, 0), \
                   toUInt8((retry_after IS NOT NULL) + 2 * (cf_mitigated IS NOT NULL) + 4 * auth_challenge), \
                   host_sockets, toUnixTimestamp64Milli(at), toUnixTimestamp64Milli(ifNull(last_at, at)) \
                 FROM checks WHERE relay_url_id = ? ORDER BY checks.at",
            )
            .bind(r.id.0)
            .fetch_all()
            .await
            .unwrap();
        let of = |kind: &str| -> Vec<&Row> { rows.iter().filter(|c| c.1 == kind).collect() };
        let (open, read, live) = (of("open"), of("read"), of("live"));
        let mut relay = relay_state::Relay::validated(validated_ms);
        let log: &mut Vec<LogRow> = out.entry(r.id.0).or_default();
        for (round, from_ms, to_ms, judged) in &rounds {
            let slice = Slice {
                round: *round,
                from_ms: *from_ms,
                to_ms: *to_ms,
                unknown: judged == "unknown",
                live: live
                    .iter()
                    .filter(|l| l.7 < *to_ms && l.8 >= *from_ms)
                    .map(|l| (l.7, l.8))
                    .collect(),
                attempts: open
                    .iter()
                    .filter(|o| (*from_ms..*to_ms).contains(&o.7))
                    .map(|o| Attempt {
                        at_ms: o.7,
                        writer: if o.0 < 128 {
                            Writer::Census
                        } else {
                            Writer::Collect
                        },
                        open: Open {
                            status: status(&o.2),
                            reason: reason(&o.3),
                            http_status: (o.4 > 0).then_some(o.4),
                            retry_after: o.5 & 1 == 1,
                            cf_mitigated: o.5 & 2 == 2,
                            host_sockets: o.6,
                        },
                        read: read
                            .iter()
                            .find(|x| (x.0, x.7) == (o.0, o.7))
                            .map(|x| Read {
                                status: status(&x.2),
                                reason: reason(&x.3),
                                auth_challenge: x.5 & 4 == 4,
                            }),
                    })
                    .collect(),
            };
            let (after, _, changes) = relay_state::judge(&relay, &slice);
            relay = after;
            log.extend(changes.iter().map(|c| {
                (
                    c.at_ms,
                    word(&c.from_state),
                    word(&c.to_state),
                    word(&c.health),
                    c.outcome.as_str().to_owned(),
                    c.reason.as_str().to_owned(),
                    c.round,
                )
            }));
        }
    }
    out
}

/// (at, from, to, health, outcome, reason, round) of a log row.
type LogRow = (i64, String, String, String, String, String, u32);

fn word<T: serde::Serialize>(w: &T) -> String {
    serde_json::to_value(w)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

// Property: over days with answered, `limited`, failed, refused and `unknown` rounds, of the checks of the census and of
// the connections and deliveries of collect, and with a census that stops and starts again in the middle of two runs of
// failures (two failed rounds of one relay, two failed connections of collect to another), `relay_state_log` in
// PostgreSQL and its copy in ClickHouse hold exactly the changes that `core::relay_state` computes again from the stored
// `checks` and `rounds`. For each relay and day the intervals of the five outcomes, cut by the slices of `rounds`, add
// up to the judged time of the day: the slices from the first round of the relay on. Source of truth:
// docs/spec/census.md#exit-tests (`cycle::state_log_outcomes`), #life-cycle ("Every change is logged"),
// docs/spec/data.md#relays.
#[tokio::test]
async fn state_log_outcomes() {
    let mut w = World::new().await;
    let limit = Hostile::LimitConn {
        per_address: 1,
        over: Over::Http503,
    };
    let net = Server::spawn(replay(4, vec![limit, http(429)]))
        .await
        .unwrap();
    let validated = T0 - MIN;
    let mut relays = Vec::new();
    for (i, host, slot) in [
        (0, "steady.test", 0),
        (1, "dies.test", 0),
        (2, "reconnects.test", 3),
        (3, "delivers.test", 3),
        (4, "limits.test", 0),
        (5, "refuses.test", 0),
    ] {
        relays.push(w.relay(&url(&net, i, host), slot, validated).await);
    }
    let [_, _, reconnects, delivers, limits, _] = &relays[..] else {
        panic!("six relays")
    };
    let (reconnects, delivers, limits) = (reconnects.clone(), delivers.clone(), limits.clone());
    for r in [&delivers, &limits] {
        let rows = w.collect.connect(r, T0 + 1_000).await;
        w.collect.write(rows, T0 + 1_000).await;
        w.socket(r, "connected").await;
    }
    w.start().await;
    for k in 0..24 {
        let from = T0 + k * 3 * HOUR;
        // What happens in the slice of round `k`, before its judgement.
        match k {
            4 => {
                net.kill(1).await;
                net.kill(2).await;
            }
            12 => {
                net.restart(1).await.unwrap();
                net.restart(2).await.unwrap();
            }
            16 => w.canaries.net.cut_all().await,
            18 => w.canaries.net.restore_all().await.unwrap(),
            _ => {}
        }
        if k % 5 != 2 {
            w.deliveries(&[&delivers], from).await;
        }
        w.deliveries(&[&limits], from).await;
        // Three connections in a row over two rounds and the restart of the census, then six in one round.
        let fails = match k {
            6 => 2,
            7 => 1,
            8 => 6,
            _ => 0,
        };
        let mut rows = Vec::new();
        for f in 0..fails {
            rows.extend(
                w.collect
                    .connect(&reconnects, from + 30_000 + f * 7_000)
                    .await,
            );
        }
        w.collect.write(rows, from + 100_000).await;
        let next = T0 + (k + 1) * 3 * HOUR;
        w.judge(next).await;
        if k == 6 {
            w.stop().await;
            w.start().await;
        }
    }
    w.stop().await;

    let all: Vec<&Relay> = relays.iter().collect();
    let computed = computed(&w, &all, validated).await;
    let mut outcomes = BTreeSet::new();
    for r in &relays {
        let want = &computed[&r.id.0];
        let pg: Vec<LogRow> = w
            .db
            .postgres()
            .query(
                "SELECT floor(extract(epoch FROM at) * 1000)::bigint, from_state, to_state, health, round_outcome, \
                   reason, round FROM relay_state_log WHERE relay_url_id = $1 AND round IS NOT NULL ORDER BY at",
                &[&r.id.0.cast_signed()],
            )
            .await
            .unwrap()
            .iter()
            .map(|l| {
                let round: i32 = l.get(6);
                (l.get(0), l.get(1), l.get(2), l.get(3), l.get(4), l.get(5), round.cast_unsigned())
            })
            .collect();
        assert_eq!(&pg, want, "{}", r.url);
        let copy: Vec<LogRow> = w
            .db
            .clickhouse()
            .query(
                "SELECT toUnixTimestamp64Milli(at), toString(from_state), toString(to_state), toString(health), \
                   toString(round_outcome), toString(reason), round FROM relay_state_log \
                 WHERE relay_url_id = ? AND round > 0 ORDER BY at",
            )
            .bind(r.id.0)
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(&copy, want, "{}", r.url);
        outcomes.extend(want.iter().map(|l| l.4.clone()));
    }
    assert_eq!(
        outcomes.into_iter().collect::<Vec<_>>(),
        ["answered", "failed", "limited", "refused", "unknown"]
    );
    // The runs of failures went on over the restart: `down` at the third failed round.
    for host in ["dies.test", "reconnects.test"] {
        let r = relays.iter().find(|r| r.url.contains(host)).unwrap();
        assert!(computed[&r.id.0].iter().any(|l| l.3 == "down"), "{host}");
    }

    // The time of each outcome in the slices, per relay and UTC day (a slice is inside one day), and the judged time.
    let sums: Vec<(u32, String, i64)> = w
        .db
        .clickhouse()
        .query(
            "SELECT l.relay_url_id, toString(toDate(r.started, 'UTC')) AS day, \
               sum(toUnixTimestamp64Milli(least(r.finished, l.next)) - toUnixTimestamp64Milli(greatest(r.started, l.at))) \
             FROM (SELECT relay_url_id, at, round_outcome, leadInFrame(at, 1, toDateTime64('2200-01-01 00:00:00', 3)) \
                     OVER (PARTITION BY relay_url_id ORDER BY at ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) \
                     AS next FROM relay_state_log) AS l CROSS JOIN rounds AS r \
             WHERE l.round_outcome IN ('answered', 'limited', 'failed', 'refused', 'unknown') \
               AND l.at < r.finished AND l.next > r.started GROUP BY l.relay_url_id, day ORDER BY l.relay_url_id, day",
        )
        .fetch_all()
        .await
        .unwrap();
    let slices: Vec<(String, i64, i64)> =
        w.db.clickhouse()
            .query(
                "SELECT toString(toDate(started, 'UTC')), toUnixTimestamp64Milli(started), \
               toUnixTimestamp64Milli(finished) FROM rounds",
            )
            .fetch_all()
            .await
            .unwrap();
    let mut judged: BTreeMap<(u32, String), i64> = BTreeMap::new();
    for (relay, log) in &computed {
        for (day, from, to) in &slices {
            let ms = to - (*from).max(log[0].0);
            if ms > 0 {
                *judged.entry((*relay, day.clone())).or_default() += ms;
            }
        }
    }
    let sums: BTreeMap<(u32, String), i64> = sums
        .into_iter()
        .map(|(r, day, ms)| ((r, day), ms))
        .collect();
    assert_eq!(sums, judged);
    assert_eq!(judged.len(), relays.len() * 3, "three days");
}

// Property: the loss of the network of this host for 40 min is no evidence of any relay. The census and collect both
// run, every relay and every canary relay refuses TCP and its open sockets end: the 8 rounds are stored `unknown` with
// `canary` `fail`, the census checks of them that failed are `unknown` `monitor`, collect's failed connections of that
// time (three and more in a row in each round) stay as they were written and count for nothing, and no relay changes
// state or health, then or in the first round after. Each round stores as `subjects` the distinct relays whose `open`
// rows it wrote. `bb_census_canary_ok` is 0 during the outage and 1 after it; each unknown round is said in the log
// with its counts, and no line has the URL or the host of a relay. Source of truth:
// docs/spec/census.md#exit-tests (`cycle::outage_drill`), #canary (the rounds, the log lines),
// docs/spec/data.md#census-tables (`subjects`), docs/spec/flow.md#metrics.
#[tokio::test]
async fn outage_drill() {
    let lines = Text::of_this_thread();
    let mut w = World::new().await;
    let net = Server::spawn(replay(12, Vec::new())).await.unwrap();
    let mut relays = Vec::new();
    for i in 0..12 {
        // Two relays in each slice of the half hour.
        let r = w
            .relay(
                &url(&net, i, &format!("drill{i}.test")),
                i64::try_from(i / 2).unwrap(),
                T0 - MIN,
            )
            .await;
        relays.push(r);
    }
    for r in &relays[..6] {
        let rows = w.collect.connect(r, T0 + 1_000).await;
        w.collect.write(rows, T0 + 1_000).await;
        w.socket(r, "connected").await;
    }
    let all: Vec<&Relay> = relays.iter().collect();
    w.publish = Some((7, Publish::default()));
    w.start().await;
    w.deliveries(&all, T0).await;
    w.judge(T0 + SLICE_MS).await;
    for r in &relays {
        assert_eq!(w.health(r).await, words("active", "up"));
    }
    w.deliveries(&all, T0 + SLICE_MS).await;
    w.judge(T0 + 2 * SLICE_MS).await;
    assert_eq!(w.metrics.canary_ok.get(), 1);

    // The checks of the slice that begins with the outage are made already: they answered.
    let signed = own_events(&w).await;
    assert!(signed.iter().any(|e| e.starts_with("30166:")), "{signed:?}");
    net.cut_all().await;
    w.canaries.net.cut_all().await;
    for k in 2..10 {
        let from = T0 + k * SLICE_MS;
        let mut rows = Vec::new();
        for r in &relays[..6] {
            assert!(w.collect.live(r, from).await.is_none());
            for f in 0..4 {
                rows.extend(w.collect.connect(r, from + 10_000 + f * 60_000).await);
            }
            w.socket(r, "backoff").await;
        }
        assert_eq!(rows.len(), 24);
        w.collect.write(rows, from + SLICE_MS - 1_000).await;
        w.judge(from + SLICE_MS).await;
        assert_eq!(w.metrics.canary_ok.get(), 0, "round {}", k + 1);
    }
    assert_eq!(own_events(&w).await, signed, "a round of the outage signs");
    // The network comes back after the checks of the next round: they failed for the same reason.
    net.restore_all().await.unwrap();
    w.canaries.net.restore_all().await.unwrap();
    let back = T0 + 10 * SLICE_MS;
    let mut rows = Vec::new();
    for r in &relays[..6] {
        rows.extend(w.collect.connect(r, back + 150_000).await);
    }
    w.collect.write(rows, back + 151_000).await;
    w.judge(back + SLICE_MS).await;
    assert_eq!(w.metrics.canary_ok.get(), 1);
    w.stop().await;

    let stored = rounds(&w).await;
    let outage: Vec<u32> = (3..=10).collect();
    for (round, canary, status) in &stored {
        let want = match outage.contains(round) {
            true => ("fail", "unknown"),
            false => ("ok", "ok"),
        };
        assert_eq!((canary.as_str(), status.as_str()), want, "round {round}");
    }
    assert_eq!(stored.len(), 11);
    for r in &relays {
        assert_eq!(w.health(r).await, words("active", "up"), "{}", r.url);
        let log = w.log(r).await;
        assert!(
            log.iter()
                .all(|l| l.1 == "active" && l.2 == "up" && l.3 != "failed"),
            "{log:?}"
        );
    }
    let ch = w.db.clickhouse();
    let of = |sql: &'static str| async move { ch.query(sql).fetch_one::<u64>().await.unwrap() };
    let census = of(
        "SELECT count() FROM checks WHERE written_by < 128 AND round IN (SELECT round FROM rounds WHERE status = 'unknown') \
         AND type = 'open' AND status = 'unknown' AND reason = 'monitor'",
    )
    .await;
    assert!(census >= 14, "{census}");
    let left = of(
        "SELECT count() FROM checks WHERE written_by < 128 AND status = 'fail' \
         AND round IN (SELECT round FROM rounds WHERE status = 'unknown')",
    )
    .await;
    assert_eq!(left, 0);
    let collect = of(
        "SELECT count() FROM checks WHERE written_by >= 128 AND type = 'open' AND status = 'fail'",
    )
    .await;
    assert_eq!(collect, 8 * 24);
    let subjects: Vec<(u32, u32, u32)> = ch
        .query(
            "SELECT round, toUInt32(any(s.subjects)), toUInt32(uniqExact(c.relay_url_id)) FROM checks AS c \
             INNER JOIN (SELECT round, subjects FROM rounds) AS s USING (round) \
             WHERE c.written_by < 128 AND c.type = 'open' AND c.status != 'skip' GROUP BY round ORDER BY round",
        )
        .fetch_all()
        .await
        .unwrap();
    assert!(subjects.iter().all(|s| s.1 == s.2), "{subjects:?}");
    let of_outage = subjects.iter().filter(|s| outage.contains(&s.0));
    assert_eq!(of_outage.count(), 8, "{subjects:?}");

    let text = lines.take();
    for round in outage {
        assert!(text.contains(&format!(
            "census round {round}: canary 0/3 reachable, DNS ok"
        )));
        assert!(
            text.contains(&format!("round {round} unknown · ")),
            "{round}"
        );
    }
    assert!(text.contains("census round 11: canary 3/3 ok · resumed"));
    let said: Vec<&str> = text.lines().filter(|l| l.contains("round ")).collect();
    assert!(said.len() >= 17);
    assert!(
        said.iter()
            .all(|l| !l.contains("ws://") && !l.contains(".test")),
        "{said:?}"
    );
}

/// `addr id` of each own event.
async fn own_events(w: &World) -> Vec<String> {
    let sql = "SELECT addr || ' ' || encode(id, 'hex') FROM own_events ORDER BY 1";
    let rows = w.db.postgres().query(sql, &[]).await.unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

// Property: a relay that is `up` and whose check failed in an outage of this host is not checked again while the probes
// fail, and is checked once more in the first round that a passed probe starts, before its next check point; from then
// on it has its cadence. Source of truth: docs/spec/census.md#canary ("Checks taken back"), #cadence (every 30 min); the times
// worked out here, the rows read with SQL.
#[tokio::test]
async fn due_again_after_an_outage() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    // Its check points: slices 1, 7 and 13.
    let r = w.relay(&url(&net, 0, "again.test"), 1, T0 - MIN).await;
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    net.cut_all().await;
    w.canaries.net.cut_all().await;
    for k in 2..=9 {
        w.judge(T0 + k * SLICE_MS).await;
    }
    net.restore_all().await.unwrap();
    w.canaries.net.restore_all().await.unwrap();
    for k in 10..=15 {
        w.judge(T0 + k * SLICE_MS).await;
    }
    w.stop().await;
    let checks: Vec<(i64, String)> = opens(&w, &r)
        .await
        .into_iter()
        .map(|o| ((o.0 - T0) / SLICE_MS, o.1))
        .collect();
    let check = |slice: i64, status: &str| (slice, status.to_owned());
    assert_eq!(
        checks,
        [
            check(0, "ok"),
            check(1, "ok"),
            check(7, "unknown"),
            check(10, "ok"),
            check(13, "ok"),
        ]
    );
    let log = w.log(&r).await;
    assert!(log.iter().all(|l| l.2 == "up"), "{log:?}");
}

// Property: a canary with no relay that it may ask proves nothing, so the round is `unknown`; a canary relay that the
// user blocked is not dialled. Source of truth: docs/spec/census.md#canary (the probe passes when 2 of 3 answer),
// #life-cycle (nobody contacts a `blocked` relay); the connections that the relay counted.
#[tokio::test]
async fn blocked_canary() {
    let mut w = World::new().await;
    let net = Server::spawn(replay(1, Vec::new())).await.unwrap();
    let r = w.relay(&url(&net, 0, "blocked.test"), 3, T0 - MIN).await;
    let hosts = w.hosts.clone();
    w.canary = Some(Canary::new(
        &[canonical(&r.url).unwrap()],
        &[],
        Box::new(move || Ok(hosts.clone())),
    ));
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    let asked = net.counters(0).upgrades.len();
    assert_eq!(asked, 2, "its check and one probe");
    Coordination::connect(&w.db.postgres_url())
        .await
        .unwrap()
        .relay_block(&canonical(&r.url).unwrap(), &w.clock)
        .await
        .unwrap();
    w.judge(T0 + 2 * SLICE_MS).await;
    w.stop().await;
    assert_eq!(net.counters(0).upgrades.len(), asked);
    let status: Vec<String> = rounds(&w).await.into_iter().map(|r| r.2).collect();
    assert_eq!(status, ["ok", "unknown"]);
    let state: RelayState = serde_json::from_value(w.health(&r).await.0.into()).unwrap();
    assert_eq!(state, RelayState::Excluded);
}

/// `relay alias <address> --of <target>`, `--none` without a target, one second later on the clock: its exit code.
async fn decide(w: &World, address: &str, target: Option<&str>) -> u8 {
    w.clock.set(w.clock.now() + 1_000);
    let co = Coordination::connect(&w.db.postgres_url()).await.unwrap();
    let url = |u: &str| -> RelayUrl { canonical(u).unwrap() };
    let decided = match target {
        Some(target) => canon::alias(&co, &url(address), &url(target), &w.clock).await,
        None => canon::unalias(&co, &url(address), &w.clock).await,
    };
    decided.unwrap().exit_code()
}

/// Every row of `relay` and of its state log.
async fn registry(w: &World) -> Vec<String> {
    w.db.postgres()
        .query(
            "SELECT row_to_json(r)::text FROM relay_url r UNION ALL SELECT row_to_json(l)::text FROM relay_state_log l \
             ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The version of the relay map that the next daily step writes.
async fn mapped(w: &World) -> u32 {
    w.clock.set(w.clock.now() + 1_000);
    match canon::daily(w.db.store(), at(w.clock.now())).await.unwrap() {
        Daily::Reloaded { version, .. } => version,
        other => panic!("{other:?}"),
    }
}

/// The relay that `r` counts under, through the relay map as every read applies it.
async fn counts_under(w: &World, r: &Relay) -> u32 {
    let sql = format!(
        "SELECT dictGetOrDefault('{}.relay_of_url_now', 'relay_id', toUInt64(?), toUInt32(?))",
        w.db.name()
    );
    let ch = w.db.clickhouse();
    let read = ch.query(&sql).bind(r.id.0).bind(r.id.0);
    read.fetch_one().await.unwrap()
}

/// Two relays at `/a` and `/b` of one endpoint, with the check points of `slots`.
async fn two_paths(w: &World, slots: [i64; 2]) -> (Handle, Relay, Relay) {
    let paths = vec![(At::Exact("/a".into()), 0), (At::Exact("/b".into()), 1)];
    let net = Server::spawn_with_paths(replay(2, Vec::new()), vec![paths])
        .await
        .unwrap();
    let door = |path: &str| format!("ws://door.test:{}/{path}", net.addr(0).port());
    let a = w.relay(&door("a"), slots[0], T0 - MIN).await;
    let b = w.relay(&door("b"), slots[1], T0 - MIN).await;
    (net, a, b)
}

// Property: while the census runs, `relay alias A --of B` makes A an alias of B with the reason `operator`, and A
// counts under B from the version that the next daily step writes; `--none` makes A `active` with the reason
// `operator`, and it counts for itself from another version. A target on another host exits 2 and changes no row.
// Source of truth: docs/spec/census.md#exit-tests (`cycle::operator_alias`), #life-cycle; the rows read with SQL and
// the relay map.
#[tokio::test]
async fn operator_alias() {
    let mut w = World::new().await;
    w.load_map().await;
    let (_net, a, b) = two_paths(&w, [0, 0]).await;
    let far = w.relay("ws://far.test:81/b", 5, T0 - MIN).await;
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    let decisions = async |w: &World| -> Vec<(String, String)> {
        let sql = "SELECT to_state, reason FROM relay_state_log WHERE relay_url_id = $1 AND reason = 'operator' ORDER BY at";
        let rows = w.db.postgres().query(sql, &[&a.id.0.cast_signed()]).await;
        let rows = rows.unwrap();
        rows.iter().map(|r| (r.get(0), r.get(1))).collect()
    };

    let before = registry(&w).await;
    assert_eq!(decide(&w, &a.url, Some(&far.url)).await, 2);
    assert_eq!(registry(&w).await, before);
    let daily = canon::daily(w.db.store(), at(w.clock.now())).await;
    assert_eq!(daily.unwrap(), Daily::Equal);

    assert_eq!(decide(&w, &a.url, Some(&b.url)).await, 0);
    assert_eq!(w.health(&a).await, words("alias", "unknown"));
    assert_eq!(decisions(&w).await, [words("alias", "operator")]);
    let version = mapped(&w).await;
    assert_eq!(counts_under(&w, &a).await, b.id.0);
    w.judge(T0 + 30 * MIN).await;
    assert_eq!(w.health(&a).await, words("alias", "unknown"));

    assert_eq!(decide(&w, &a.url, None).await, 0);
    assert_eq!(w.health(&a).await, words("active", "unknown"));
    assert_eq!(
        decisions(&w).await,
        [words("alias", "operator"), words("active", "operator")]
    );
    assert!(mapped(&w).await > version);
    assert_eq!(counts_under(&w, &a).await, a.id.0);
    w.stop().await;
}

// Property: the scope of an alias over the scheme pair of a host, and the relay map over a chain of aliases, by the
// decisions of docs/spec/census.md#exit-tests (`cycle::operator_alias_pair`), in their order: each exit code, no
// changed row after exit 2, `alias_of` of every row after each decision (only the row that the decision names changes),
// and the address that each path alias counts under after the next daily step. Source of truth: that row, #scheme-pair,
// docs/spec/data.md#canonical; `alias_of` read with SQL and the relay map as every read applies it.
#[tokio::test]
async fn operator_alias_pair() {
    let w = World::new().await;
    w.load_map().await;
    let [ws, wss] = ["ws://h.test", "wss://h.test"];
    let [ws_x, wss_x] = ["ws://h.test/x", "wss://h.test/x"];
    let [ws_o, wss_p] = ["ws://h.test/o", "wss://h.test/p"];
    let [o, r, t, u] = ["o", "r", "t", "u"].map(|path| format!("wss://h.test/{path}"));
    let [o, r, t, u] = [&o, &r, &t, &u].map(String::as_str);
    let ports = ["ws://h.test:8080", "wss://h.test:8443", "ws://h.test:443"];
    let other = "wss://g.test";
    let mut relays = BTreeMap::new();
    for url in [ws, wss, ws_x, wss_x, ws_o, wss_p, o, r, t, u, other]
        .into_iter()
        .chain(ports)
    {
        relays.insert(url, w.relay(url, 0, T0 - MIN).await);
    }
    // The target of each alias, as the decisions leave it.
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    let mut go = async |address: &str, target: Option<&str>, exit: u8| {
        let before = registry(&w).await;
        assert_eq!(
            decide(&w, address, target).await,
            exit,
            "{address} {target:?}"
        );
        match (exit, target) {
            (0, Some(target)) => {
                aliases.insert(address.to_owned(), target.to_owned());
            }
            (0, None) => {
                aliases.remove(address);
            }
            _ => assert_eq!(registry(&w).await, before, "{address} {target:?}"),
        }
        let sql = "SELECT a.url, t.url FROM relay_url a JOIN relay_url t ON t.id = a.alias_of ORDER BY a.url";
        let rows = w.db.postgres().query(sql, &[]).await.unwrap();
        let stored: BTreeMap<String, String> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
        assert_eq!(stored, aliases, "{address} {target:?}");
    };
    let under = async |address: &str, want: &str| {
        assert_eq!(
            counts_under(&w, &relays[address]).await,
            relays[want].id.0,
            "{address}"
        );
    };

    go(ws, Some(wss), 0).await;
    go(ws_x, Some(wss), 0).await;
    go(ws, None, 0).await;
    go(ws_x, None, 0).await;
    go(wss, Some(ws), 2).await;
    go(ports[0], Some(ports[1]), 2).await;
    go(ports[2], Some(wss), 2).await;
    go(ws, Some(other), 2).await;
    go(wss_x, Some(wss), 0).await;
    go(ws, Some(wss_x), 2).await;

    go(ws_x, Some(ws), 0).await;
    go(ws, Some(wss), 0).await;
    mapped(&w).await;
    under(ws_x, wss).await;
    go(ws, None, 0).await;
    mapped(&w).await;
    under(ws_x, ws).await;

    go(o, Some(r), 0).await;
    go(r, Some(t), 0).await;
    go(t, Some(u), 0).await;
    mapped(&w).await;
    under(o, u).await;
    go(r, None, 0).await;
    mapped(&w).await;
    under(o, r).await;

    go(ws_o, Some(ws), 0).await;
    go(ws, Some(wss), 0).await;
    go(wss, Some(wss_p), 0).await;
    mapped(&w).await;
    under(ws_o, wss_p).await;
    go(wss, None, 0).await;
    go(ws, None, 0).await;
    mapped(&w).await;
    under(ws_o, ws).await;
}

// Property: the census does nothing about an alias. A relay with a failed check in the open round becomes an alias of
// another path of its host: that round writes no change of it, and in the three rounds with its check point after it
// the relay gets no connection, though it answers again and is in `[census] canary`, and no row of `checks`,
// `relay_latest` and `relay_state_log`. Its target is checked in each of these rounds and stays `up`. Source of truth:
// docs/spec/census.md#alias-row ("never"); the rows read with SQL and the connections that the replay relay counted.
#[tokio::test]
async fn alias_not_judged() {
    let mut w = World::new().await;
    let (net, a, b) = two_paths(&w, [0, 0]).await;
    let canary = [
        canonical(&a.url).unwrap(),
        w.canaries.urls[0].clone(),
        w.canaries.urls[1].clone(),
    ];
    let hosts = w.hosts.clone();
    for url in &canary[1..] {
        hosts.set(url.host(), w.canaries.hosts[url.host()].clone());
    }
    w.canary = Some(Canary::new(
        &canary,
        &[],
        Box::new(move || Ok(hosts.clone())),
    ));
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    let asked = net.counters(0).upgrades.len();
    assert_eq!(asked, 2, "its check and one probe");
    net.set_hostile(0, Some(http(503))).unwrap();
    w.judge(T0 + 30 * MIN).await;
    net.set_hostile(0, None).unwrap();
    assert_eq!(decide(&w, &a.url, Some(&b.url)).await, 0);
    let asked = net.counters(0).upgrades.len();
    let since = w.clock.now();
    for k in 2..=4 {
        w.judge(T0 + k * 30 * MIN).await;
    }
    w.judge(T0 + 4 * 30 * MIN + SLICE_MS).await;
    w.stop().await;

    assert_eq!(net.counters(0).upgrades.len(), asked);
    // The last one is the failed check of the round that was open.
    let opened = opens(&w, &a).await;
    let last = opened.last().map(|o| (o.0, o.1.as_str()));
    assert_eq!(last, Some((T0 + 30 * MIN, "fail")), "{opened:?}");
    assert_eq!(log(&w, &a).await, [row(T0, "up", "answered", "round")]);
    assert_eq!(w.health(&a).await, words("alias", "unknown"));
    let latest = "SELECT toUnixTimestamp64Milli(max(at)) FROM relay_latest WHERE relay_url_id = ?";
    let latest: i64 =
        w.db.clickhouse()
            .query(latest)
            .bind(a.id.0)
            .fetch_one()
            .await
            .unwrap();
    assert!(latest < since, "{latest}");
    let of_target = opens(&w, &b).await.into_iter().map(|o| (o.0, o.1));
    let want = (0..=4).map(|k| (T0 + k * 30 * MIN, "ok".to_owned()));
    assert_eq!(of_target.collect::<Vec<_>>(), want.collect::<Vec<_>>());
    assert_eq!(w.health(&b).await, words("active", "up"));
    assert!(rounds(&w).await.iter().all(|r| r.2 == "ok"));
}

// Property: an alias that `relay alias --none` makes `active` is checked in the next round that begins, not at its
// check points (15 min and 20 min in each half hour), and that round is logged: `up` when it answered, a
// failed one that leaves it `unknown`. Source of truth: docs/spec/census.md#life-cycle (`alias` to `active` · `unknown`:
// "the first round comes as soon as possible"; the first answered and the first failed round); the rows read with SQL.
#[tokio::test]
async fn unalias_first_round() {
    let mut w = World::new().await;
    let (net, a, b) = two_paths(&w, [3, 4]).await;
    let target = format!("{}/target", a.url.trim_end_matches("/a"));
    w.relay(&target, 5, T0 - MIN).await;
    for r in [&a, &b] {
        assert_eq!(decide(&w, &r.url, Some(&target)).await, 0);
    }
    net.set_hostile(1, Some(http(503))).unwrap();
    w.start().await;
    w.judge(T0 + SLICE_MS).await;
    for r in [&a, &b] {
        assert_eq!(decide(&w, &r.url, None).await, 0);
    }
    let first = T0 + 2 * SLICE_MS;
    w.judge(first).await;
    w.judge(first + SLICE_MS).await;
    w.stop().await;
    for (r, status, health, outcome) in [
        (&a, "ok", "up", "answered"),
        (&b, "fail", "unknown", "failed"),
    ] {
        let opened = opens(&w, r).await;
        let at = opened[0].0;
        assert_eq!(
            (opened.len(), opened[0].1.as_str()),
            (1, status),
            "{opened:?}"
        );
        assert!((first..first + SLICE_MS).contains(&at), "{at}");
        assert_eq!(log(&w, r).await, [row(at, health, outcome, "round")]);
        assert_eq!(w.health(r).await, words("active", health));
    }
}
