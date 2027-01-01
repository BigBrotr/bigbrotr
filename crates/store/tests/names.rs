//! The addresses that wait for a first answer, in PostgreSQL, and who lists which address, in ClickHouse.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::named::NamedIn;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::named_url::{self, New, Waits};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::testkit::ranking::{Ranked, Ranking};

/// 2026-12-09 00:00:00 UTC, and `s` seconds.
fn at(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_796_774_400 + s)
}

fn url(text: &str) -> RelayUrl {
    canonical(text).unwrap()
}

fn new(text: &str, named_in: NamedIn) -> New {
    New {
        url: url(text),
        named_in,
        named_by: None,
    }
}

fn until(since: u64, next: u64, reason: &str) -> Waits<'_> {
    Waits {
        since: at(since),
        next_at: at(next),
        reason,
    }
}

async fn due(c: &Coordination, s: u64) -> Vec<String> {
    let due = c.names_due(at(s)).await.unwrap();
    let mut due: Vec<String> = due.iter().map(|d| d.url.as_str().to_owned()).collect();
    due.sort();
    due
}

// Property: a door that is shut holds all its addresses and no other, one address holds itself alone, and an answer makes a
// relay of one and leaves the others. Source of truth: the hours that the test gives.
#[tokio::test]
async fn a_door_holds_its_addresses_and_an_answer_makes_a_relay() {
    let db = TempDb::new().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let (a, b, other) = (
        "wss://one.example/a",
        "wss://one.example/b",
        "wss://two.example",
    );
    let names = [a, b, other].map(|u| new(u, NamedIn::Tag));
    assert_eq!(
        named_url::add(db.postgres(), &names, at(0)).await.unwrap(),
        3
    );
    let again = [new(a, NamedIn::Person)];
    assert_eq!(
        named_url::add(db.postgres(), &again, at(5)).await.unwrap(),
        0
    );
    let [a, b, other] = [a, b, other].map(url);
    let text = |urls: &[&RelayUrl]| -> Vec<String> {
        urls.iter().map(|u| u.as_str().to_owned()).collect()
    };
    assert_eq!(due(&c, 0).await, text(&[&a, &b, &other]));

    c.door_shut(&a, until(10, 3_610, "port-closed"))
        .await
        .unwrap();
    assert_eq!(due(&c, 3_609).await, text(&[&other]));
    assert_eq!(due(&c, 3_610).await, text(&[&a, &b, &other]));

    c.name_waits(&a, until(3_610, 7_210, "no-answer"))
        .await
        .unwrap();
    assert_eq!(due(&c, 3_611).await, text(&[&b, &other]));

    c.name_answered(&b, at(3_620)).await.unwrap();
    assert_eq!(due(&c, 9_000).await, text(&[&a, &other]));
    let is_relay = |u: &RelayUrl| {
        format!(
            "SELECT count(*) FROM relay_url WHERE url = '{}'",
            u.as_str()
        )
    };
    let relays = async |u: &RelayUrl| -> i64 {
        db.postgres()
            .query_one(&is_relay(u), &[])
            .await
            .unwrap()
            .get(0)
    };
    assert_eq!((relays(&a).await, relays(&b).await), (0, 1));
    // A person excluded it while it waited.
    c.relay_block(&other, &Wall).await.unwrap();
    assert_eq!(due(&c, 9_000).await, text(&[&a]));
    // A relay is no name any more.
    let named = [new(b.as_str(), NamedIn::Tag)];
    assert_eq!(
        named_url::add(db.postgres(), &named, at(9_000))
            .await
            .unwrap(),
        0
    );
}

// Property: with a ranking a thousand pubkeys that nobody knows weigh nothing, and without one each pubkey weighs the same.
// Source of truth: the lists and the scores of the test.
#[tokio::test]
async fn pubkeys_that_nobody_knows_add_no_trust() {
    let db = TempDb::new().await;
    let lists = "INSERT INTO write_relay_span (pubkey, url, marker, valid_from, list, valid_to, tags_known, insert_day) ";
    let now = u64::MAX;
    for sql in [
        // 1,000 pubkeys invented for one address, one known pubkey that lists another with both markers, and an old list.
        format!(
            "{lists} SELECT toFixedString(concat('bot', toString(number)), 32), 'wss://bot.example', '', 1, '', {now}, 1, 1 FROM numbers(1000)"
        ),
        format!(
            "{lists} SELECT unhex(repeat('01', 32)), 'wss://good.example', arrayJoin(['read', 'write']), 1, '', {now}, 1, 1"
        ),
        format!("{lists} SELECT unhex(repeat('01', 32)), 'wss://old.example', '', 0, '', 1, 1, 1"),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let trust = db.store().relay_trust().await.unwrap();
    let of = |url: &str, trust: f64| (format!("wss://{url}.example"), trust);
    assert_eq!(trust, [of("bot", 1000.0), of("good", 1.0)]);

    let ranked = |n: u8, score| Ranked {
        pubkey: [n; 32],
        score,
        rank: 50,
    };
    let keys = vec![ranked(1, 0.75), ranked(2, 0.25)];
    Ranking::of(1, keys, Vec::new()).write(&db).await;
    assert_eq!(db.store().relay_trust().await.unwrap(), [of("good", 0.75)]);
}
