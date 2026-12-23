//! The refusals in the day counters of the relay status rows (docs/spec/collect.md#limits, the refusal measure), by the
//! answer of the replay relay, from the actors through the tick. The rows are read with the SQL of this file.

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
        let counted = refused(refusals.clone()).await;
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
