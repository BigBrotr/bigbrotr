//! The refusals in the day counters of the relay status rows (docs/spec/collect.md#limits, the refusal measure), by the
//! answer of the replay relay, from the actors through the tick; and the tick beside a write of these rows that
//! PostgreSQL holds. The rows are read with the SQL of this file.

use bigbrotr_replay::Class as ReplayClass;
use serde_json::{Value, json};

use super::*;

/// One relay that refuses with each of `refusals`, on a host of its own: its actor runs until the tick has a refusal of
/// each relay in its row; the role then stops. Gives (`requests_day`, `refusals_day`, `outcome_reason`) of each row,
/// and the requests that each relay got.
async fn refused(refusals: Vec<Refusal>) -> Vec<(i32, Value, Option<String>, usize)> {
    let db = TempDb::new().await;
    let n = refusals.len();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 0,
        rate: Rate::off(),
        hostile: refusals.into_iter().map(Hostile::Refuse).collect(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, n).await;
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    for (relay, url) in &relays {
        role.spawn(*relay, url);
    }
    let rows = async || {
        db.postgres()
            .query(
                "SELECT requests_day, refusals_day::text, outcome_reason FROM relay_status \
                 WHERE refusals_day IS NOT NULL ORDER BY relay",
                &[],
            )
            .await
            .unwrap()
    };
    let started = wall_s();
    let mut ticks = 0;
    while rows().await.len() < n {
        ticks += 1;
        assert!(ticks < 1_000, "not every relay refused");
        role.tick(at_ms(
            i64::try_from((started + ticks * 10) * 1_000).unwrap(),
        ))
        .await;
    }
    role.stop().await;
    let rows = rows().await;
    let counted = rows.iter().enumerate().map(|(i, r)| {
        let refusals = serde_json::from_str(r.get(1)).unwrap();
        (r.get(0), refusals, r.get(2), net.counters(i).requests.len())
    });
    counted.collect()
}

/// `refused` in a run that no change of the UTC day cut: the day counters start again at 00:00.
async fn refused_in_one_day(refusals: Vec<Refusal>) -> Vec<(i32, Value, Option<String>, usize)> {
    let day = || wall_s() / 86_400;
    loop {
        let started = day();
        let counted = Box::pin(refused(refusals.clone())).await;
        if day() == started {
            return counted;
        }
    }
}

// counts::refusals_by_answer. Property: each answer of the refused class counts one refusal under its own name, which
// is the reason of the outcome too: HTTP 429, 403, and 503 with `Retry-After` on the upgrade, where no request went
// out, and a `CLOSED rate-limited:` on the live request, which counts as one request. Source of truth: the names of
// docs/spec/data.md#postgresql (`refusals_day`), by hand; the request log of the replay relay.
#[tokio::test]
async fn refusals_by_answer() {
    let upgrade = |status| Refusal::Upgrade {
        status,
        retry_after_s: Some(600),
        headers: Vec::new(),
    };
    let counted = refused_in_one_day(vec![
        upgrade(429),
        upgrade(403),
        upgrade(503),
        Refusal::RateLimited { per_minute: 0 },
    ])
    .await;
    let want = [("429", 0), ("403", 0), ("503", 0), ("rate-limited", 1)];
    for ((requests, refusals, reason, got), (answer, asked)) in counted.into_iter().zip(want) {
        assert_eq!(refusals, json!({ answer: 1 }));
        assert_eq!(reason.as_deref(), Some(answer));
        assert_eq!(
            (requests, got),
            (asked, usize::try_from(asked).unwrap()),
            "{answer}"
        );
    }
}

// counts::notice_words_apart. Property: a `NOTICE` with a rate word counts under that word, so a reader tells a relay
// that says `rate` from one that says `limit` or `slow`: three relays, one word each, in the case that the relay
// writes. Source of truth: the names of docs/spec/data.md#postgresql (`refusals_day`), by hand, and the texts of this
// test.
#[tokio::test]
async fn notice_words_apart() {
    let counted = refused_in_one_day(vec![
        Refusal::Notice("Rate exceeded"),
        Refusal::Notice("too many requests: LIMIT reached"),
        Refusal::Notice("please slow down"),
    ])
    .await;
    let want = ["notice_rate", "notice_limit", "notice_slow"];
    for ((requests, refusals, reason, got), answer) in counted.into_iter().zip(want) {
        assert_eq!(refusals, json!({ answer: 1 }));
        assert_eq!(reason.as_deref(), Some(answer));
        assert_eq!((requests, got), (1, 1), "{answer}");
    }
}

// counts::a_held_write_holds_no_heartbeat. Property: while PostgreSQL holds every write of `relay_status`, the first
// tick and the pause of a relay that refuses among them, each tick of collect still writes its `governor` row, the
// heartbeat, with its own time, and no relay row. Once the writes go on, the rows have what the last tick saw, the
// pause and every request and refusal of the held time, once; a clean stop writes a request that came after the last
// tick. Source of truth: the lock that this test holds (`pg_locks`); docs/spec/flow.md#status and
// docs/spec/data.md#postgresql (the day counters); the request log of the replay relay, and one request counted here.
#[tokio::test]
async fn a_held_write_holds_no_heartbeat() {
    let db = TempDb::new().await;
    let refuse = Refusal::Upgrade {
        status: 429,
        retry_after_s: Some(600),
        headers: Vec::new(),
    };
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::Refuse(refuse)],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 2).await;
    // Away from midnight, where the day counters start again.
    let noon = wall_s() / 86_400 * 86_400 + 43_200;
    let at = |s: u64| UNIX_EPOCH + Duration::from_secs(noon + s);
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    role.tick(at(0)).await;
    let pg = db.postgres();
    pg.batch_execute("BEGIN; LOCK TABLE relay_status IN EXCLUSIVE MODE")
        .await
        .unwrap();
    for (relay, url) in &relays {
        role.spawn(*relay, url);
    }
    let number = async |sql: &str| -> i64 { pg.query_one(sql, &[]).await.unwrap().get(0) };
    let waits =
        "SELECT count(*) FROM pg_locks WHERE NOT granted AND relation = 'relay_status'::regclass";
    let mut s = 0;
    // Both the write of a tick and the pause have come to the lock, one behind the other on their connection.
    let first = tokio::time::Instant::now();
    while number(waits).await == 0 || net.counters(0).requests.is_empty() || s < 60 {
        assert!(first.elapsed() < DEADLINE, "no write of a relay row waits");
        s += 10;
        role.heartbeat(at(s)).await;
        let row = rows::governor::read(pg).await.unwrap().unwrap();
        assert_eq!(row.at, at(s));
    }
    assert_eq!(number("SELECT count(*) FROM relay_status").await, 0);
    pg.batch_execute("COMMIT").await.unwrap();
    let newest = role.wrote.wait_for(|w| *w == Some(at(s)));
    tokio::time::timeout(DEADLINE, newest)
        .await
        .expect("the newest tick was not written in time")
        .unwrap();
    let after_ms = i64::try_from((noon + s) * 1_000).unwrap();
    role.shared.asks.request(relays[0].0, after_ms);
    role.stop_at(at(s + 10)).await;

    let written = pg
        .query(
            "SELECT requests_day, refusals_day::text, refused_until IS NOT NULL, outcome FROM relay_status \
             ORDER BY relay",
            &[],
        )
        .await
        .unwrap();
    let requests = i32::try_from(net.counters(0).requests.len() + 1).unwrap();
    let got = written
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect::<Vec<(i32, Option<String>, bool, String)>>();
    let refused = Some(r#"{"429": 1}"#.to_owned());
    let want = [
        (requests, None, false, "answered".to_owned()),
        (0, refused, true, "refused".to_owned()),
    ];
    assert_eq!(got, want);
}

// counts::an_open_session_says_its_copies. Property: a tick writes the copies so far of an open live session under its
// id, and its final row has the same number. Source of truth: the events that this test publishes; `sessions FINAL` by
// SQL. Restricted: a session with no copy says 0.
#[tokio::test]
async fn an_open_session_says_its_copies() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let (relay, url) = relays(&db, &net, 1).await.remove(0);
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    role.spawn(relay, &url);
    role.live(relay, Status::Open).await;
    let id: u64 = {
        let sql = "SELECT id FROM sessions FINAL WHERE relay = ? AND method = 'live'";
        let read = async || {
            let rows = db.clickhouse().query(sql).bind(relay.0).fetch_all::<u64>();
            rows.await.unwrap()
        };
        reached("the open row", || async { !read().await.is_empty() }).await;
        read().await[0]
    };
    let written = async || -> Value {
        let sql = "SELECT open_found::text FROM relay_status WHERE relay = $1";
        let key = i32::try_from(relay.0).unwrap();
        let row = db.postgres().query_opt(sql, &[&key]).await.unwrap();
        let text = row.and_then(|r| r.get::<_, Option<String>>(0));
        text.map_or(Value::Null, |text| serde_json::from_str(&text).unwrap())
    };
    // The stage says its numbers once a second, and a tick writes the last ones.
    let mut at = wall_s();
    let mut says = async |role: &mut Role, copies: u64| {
        let want = json!({ (id.to_string()): copies });
        for _ in 0..100 {
            at += 10;
            role.tick(at_ms(i64::try_from(at * 1_000).unwrap())).await;
            if written().await == want {
                return;
            }
            tokio::time::sleep(POLL).await;
        }
        panic!("{} and not {want}", written().await);
    };
    says(&mut role, 0).await;
    let events = synthetic_at(5, wall_s());
    for event in &events {
        net.publish(0, event.clone());
    }
    says(&mut role, 5).await;
    role.stop().await;
    let found: u64 = db
        .clickhouse()
        .query("SELECT found FROM sessions FINAL WHERE id = ? AND status != 'open'")
        .bind(id)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(found, 5);
}
