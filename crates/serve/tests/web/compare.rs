//! Relays side by side (docs/spec/web.md#compare), over a socket, against the documents of each relay.

use std::net::SocketAddr;

use serde_json::Value;

use crate::common::{OPS, asked};
use crate::markup::{Tag, within};
use crate::recorded::D;
use crate::watched::{ALIAS, ONION, hrefs, page, percent, serve, watched, words};
use crate::world::{R, ch};

async fn json(addr: SocketAddr, target: &str) -> Value {
    asked(addr, target, OPS).await.ok()
}

/// The page that compares `urls`.
async fn compared(addr: SocketAddr, urls: &[&str]) -> Vec<Tag> {
    let urls: Vec<String> = urls
        .iter()
        .map(|url| format!("r={}", escaped(url)))
        .collect();
    page(&asked(addr, &format!("/relays/compare?{}", urls.join("&")), OPS).await)
}

fn escaped(url: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
    let byte = |b: u8| {
        if plain(b) {
            char::from(b).to_string()
        } else {
            format!("%{b:02X}")
        }
    };
    url.bytes().map(byte).collect()
}

/// The rows of the table: the name of the fact, then its cells, one for each relay.
fn facts(page: &[Tag]) -> Vec<Vec<String>> {
    let table = within(page, "facts");
    let rows = table.split(|t| t.name == "tr").skip(1);
    let cells = |row: &[Tag]| -> Vec<String> {
        let mut cells = Vec::new();
        let mut from = None;
        for (i, tag) in row.iter().enumerate() {
            match tag.name.as_str() {
                "th" | "td" => from = Some(i),
                "/th" | "/td" => cells.push(words(&row[from.take().unwrap()..i])),
                _ => {}
            }
        }
        cells
    };
    rows.map(cells).collect()
}

fn fact<'a>(rows: &'a [Vec<String>], name: &str) -> &'a [String] {
    let found = rows
        .iter()
        .find(|row| row.first().is_some_and(|first| first == name));
    &found.unwrap_or_else(|| panic!("no row {name}: {rows:?}"))[1..]
}

fn main(page: &[Tag]) -> String {
    words(within(page, "main"))
}

// Property (`web::compare_cells_equal_documents`): each cell of the comparison says the field of the documents of its own
// relay, with the base of that relay, and an address that is another name of a relay has the facts of the relay. Source of
// truth: `/v1/relays/{relay}` and `/v1/stats/relays/{relay}` of each relay over the same socket.
#[tokio::test]
async fn compare_cells_equal_documents() {
    let db = watched().await;
    let addr = serve(&db).await;
    let urls = ["wss://r1.example", "wss://r2.example", "wss://r8.example"];
    let found = compared(addr, &urls).await;
    let rows = facts(&found);
    assert_eq!(rows[0], ["Fact", urls[0], urls[1], urls[2]]);
    for (i, url) in urls.iter().enumerate() {
        let path = url.replacen("://", "/", 1);
        let doc = json(addr, &format!("/v1/relays/{path}")).await;
        let stats = json(addr, &format!("/v1/stats/relays/{path}")).await;
        assert_eq!(fact(&rows, "Health")[i], doc["health"].as_str().unwrap());
        let reach = match stats["reach"]["reachable_share"].as_f64() {
            None => "–".to_owned(),
            Some(share) => {
                let s = |field: &str| stats["reach"][field].as_f64().unwrap();
                let hours = ((s("reachable_s") + s("unreachable_s")) / 3_600.0).round();
                format!("{} of {hours} h", percent(share))
            }
        };
        assert_eq!(fact(&rows, "Reachable, 30 d")[i], reach, "{url}");
        let open = match doc["latency"]["open_p50_ms"].as_u64().unwrap() {
            1_940 => "1.9 s".to_owned(),
            ms => format!("{ms} ms"),
        };
        assert_eq!(fact(&rows, "Open, median 24 h")[i], open, "{url}");
        let read = doc["latency"]["read_p50_ms"].as_u64();
        let read = read.map_or("–".to_owned(), |ms| format!("{ms} ms"));
        assert_eq!(fact(&rows, "Read, median 24 h")[i], read, "{url}");
        let events = doc["collection"]["events_30d"].to_string();
        assert_eq!(fact(&rows, "Events seen, 30 d")[i], events, "{url}");
        let o = &doc["open_success"];
        let judged = ["limited", "refused", "unknown"].map(|word| o[word].as_u64().unwrap());
        let judged = o["attempted"].as_u64().unwrap() - judged.iter().sum::<u64>();
        let rounds = format!("{} of {judged} round", o["ok"]);
        assert!(
            fact(&rows, "Answered, 7 d")[i].starts_with(&rounds),
            "{url}"
        );
    }
    let alone = json(addr, "/v1/relays/wss/r1.example").await;
    let alone = &alone["collection"]["seen_on_no_other"];
    let name = format!("On no other relay, {}", alone["month"].as_str().unwrap());
    assert!(fact(&rows, &name)[0].starts_with(&percent(alone["share"].as_f64().unwrap())));

    let with_alias = compared(addr, &[ALIAS, "wss://r2.example"]).await;
    let rows = facts(&with_alias);
    assert_eq!(rows[0], ["Fact", "wss://r1.example", "wss://r2.example"]);
}

// Property (`web::compare_overlap_words`): the sentence of a pair has the two shares of its stored pair, each beside the
// relay that it is of; a pair with a relay outside the stored set says so and names the recipe that counts it. Source of
// truth: `/v1/stats/overlap` of the pair over the same socket.
#[tokio::test]
async fn compare_overlap_words() {
    let db = watched().await;
    // the relay 8 has events of the month, and no pair of it is stored
    let events = format!(
        "INSERT INTO relay_kind_month (relay, month, kind, ins, n) VALUES (8, 202611, 1, {D}, 5)"
    );
    ch(&db, &events).await;
    let addr = serve(&db).await;
    let found = compared(
        addr,
        &["wss://r1.example", "wss://r2.example", "wss://r8.example"],
    )
    .await;
    let pair = "relay_a=wss%3A%2F%2Fr1.example&relay_b=wss%3A%2F%2Fr2.example&month=2026-11";
    let doc = json(addr, &format!("/v1/stats/overlap?{pair}")).await;
    let item = &doc["items"][0];
    let share = |field: &str| percent(item[field].as_f64().unwrap());
    let says = words(within(&found, "overlap"));
    let sentence = format!(
        "{} of the events of wss://r1.example are also on wss://r2.example; {} the other way ({} shared).",
        share("a_in_b"),
        share("b_in_a"),
        item["shared"]
    );
    assert_ne!(share("a_in_b"), share("b_in_a"));
    assert!(says.contains(&sentence), "{sentence}: {says}");
    let outside = "wss://r1.example and wss://r8.example: not in the stored set, which has the 1,000 relays with the most \
                   events of the month. The record has the pair: SQL recipe 13.";
    assert!(says.contains(outside), "{says}");
}

// Property (`web::compare_networks`): with a relay of clearnet and one of Tor no time of the network has a number, and
// every other row has its values. Source of truth: docs/spec/web.md#compare.
#[tokio::test]
async fn compare_networks() {
    let db = watched().await;
    let addr = serve(&db).await;
    let found = compared(addr, &["wss://r1.example", ONION]).await;
    let rows = facts(&found);
    for time in ["Open, median 24 h", "Read, median 24 h"] {
        assert_eq!(fact(&rows, time), ["not compared across networks"]);
    }
    assert_eq!(fact(&rows, "Health"), ["up", "up"]);
    let said = rows.concat().concat();
    assert!(!said.contains("91 ms") && !said.contains("2.3 s"), "{said}");
}

// Property (`web::compare_inputs`): the page takes two to four relays: with none, one or five it says so and has the
// fields to write them in, and no table; a relay that the registry does not hold, and a text that is no relay, have one line
// that says so and no column, and with fewer than two others the page has the fields again, with what was given. Source of
// truth: docs/spec/web.md#compare.
#[tokio::test]
async fn compare_inputs() {
    let db = watched().await;
    let addr = serve(&db).await;
    let five: Vec<String> = (1..=5).map(|n| format!("wss://r{n}.example")).collect();
    let five: Vec<&str> = five.iter().map(String::as_str).collect();
    // an empty field of the form, and one relay in two ways, are no more relays
    let twice = ["wss://r1.example", "", "r1.example"];
    for (given, says) in [
        (&[][..], "No relay is given."),
        (&five[..1], "One relay is given."),
        (&twice, "One relay is given."),
        (&five, "5 relays are given."),
    ] {
        let found = compared(addr, given).await;
        let said = main(&found);
        assert!(
            said.contains("Compare takes two to four relays") && said.contains(says),
            "{said}"
        );
        assert!(!found.iter().any(|t| t.name == "table"));
        let fields = found.iter().filter(|t| t.get("name") == Some("r")).count();
        assert_eq!(fields, 4);
        assert!(hrefs(&found).contains(&"/relays?view=directory"));
    }
    let given = [
        "WSS://Nowhere.example:443",
        "wss://r1.example",
        "not a relay",
        "wss://r2.example",
    ];
    let found = compared(addr, &given).await;
    let rows = facts(&found);
    assert_eq!(rows[0], ["Fact", "wss://r1.example", "wss://r2.example"]);
    assert_eq!(fact(&rows, "Health")[0], "up");
    let says = |found: &[Tag]| {
        let why = words(within(found, "unknown"));
        let changed = "wss://nowhere.example: not known here. The URL rules changed what was given: scheme and host in \
                       their one form; the default port goes.";
        assert!(why.contains(changed), "{why}");
        let refused = "not a relay: no address of a relay: ";
        assert!(why.contains(refused), "{why}");
    };
    says(&found);
    assert!(main(&found).contains("2 relays side by side"));

    let found = compared(addr, &given[..3]).await;
    says(&found);
    let said = main(&found);
    assert!(
        said.contains("Only one of the given relays has facts here."),
        "{said}"
    );
    assert!(!found.iter().any(|t| t.name == "table"));
    let fields = found.iter().filter(|t| t.get("name") == Some("r"));
    let fields: Vec<&str> = fields.map(|t| t.get("value").unwrap()).collect();
    assert_eq!(fields, [given[0], given[1], given[2], ""]);
    let found = compared(addr, &[given[0], given[2]]).await;
    assert!(main(&found).contains("None of the given relays has facts here."));
}

// Property: four relays that were watched for 30 days, with every table open, leave the page under its budget, and the
// address of each relay stands once in the table of the numbers. Source of truth: the 100 KB of docs/spec/web.md#speed.
#[tokio::test]
async fn four_relays_fit_a_page() {
    let db = watched().await;
    let days = "INSERT INTO relay_health_day (relay, day, rounds, answered, limited, failed, refused, unknown, \
                  open_p50_ms, read_p50_ms, state, health) \
                SELECT relay, day, rounds, answered - relay, limited, failed + relay, refused, unknown, open_p50_ms, \
                  read_p50_ms, state, health FROM relay_health_day CROSS JOIN (SELECT arrayJoin([8, 9]) AS other) AS o \
                WHERE relay = 1";
    let days = days.replacen("SELECT relay,", "SELECT other,", 1);
    ch(
        &db,
        &days
            .replace("- relay", "- other")
            .replace("+ relay", "+ other"),
    )
    .await;
    let addr = serve(&db).await;
    let four = "/relays/compare?tables=open&r=wss://r1.example&r=wss://r2.example&r=wss://r8.example&r=wss://r9.example";
    let answer = asked(addr, four, OPS).await;
    let found = page(&answer);
    assert!(answer.body.len() < 100_000, "{}", answer.body.len());
    let numbers = within(&found, "numbers");
    let names = numbers.iter().filter(|t| t.text == "wss://r8.example");
    assert_eq!(names.count(), 1);
    let rows = numbers.iter().filter(|t| t.name == "tr").count();
    assert_eq!(rows, 1 + 4 * 30);
}

// Property: an alias beside its relay is one relay: with no other one the page asks for more, and beside another one the
// relay has one column. Source of truth: docs/spec/web.md#compare ("An alias is compared as its relay").
#[tokio::test]
async fn an_alias_beside_its_relay_is_one() {
    let db = watched().await;
    let addr = serve(&db).await;
    let found = compared(addr, &[ALIAS, "wss://r1.example"]).await;
    let said = main(&found);
    assert!(
        said.contains("Compare takes two to four relays") && said.contains("One relay is given."),
        "{said}"
    );
    let found = compared(addr, &["wss://r1.example", ALIAS, "wss://r2.example"]).await;
    let rows = facts(&found);
    assert_eq!(rows[0], ["Fact", "wss://r1.example", "wss://r2.example"]);
}

// Property: an address whose target became an alias later is compared as the relay at the end. Source of truth:
// docs/spec/web.md#compare ("An alias is compared as its relay") and docs/spec/data.md#canonical.
#[tokio::test]
async fn an_alias_of_an_alias_is_its_relay() {
    let db = watched().await;
    let far = "wss://far.example/inbox";
    crate::world::registry(&db, &[R::active(24, far, 24, "up")]).await;
    let alias = "UPDATE relay SET state = 'alias', alias_of = 22 WHERE id = 24";
    crate::world::pg(&db, alias).await;
    let addr = serve(&db).await;
    let found = compared(addr, &[far, "wss://r1.example"]).await;
    assert!(
        main(&found).contains("One relay is given."),
        "{}",
        main(&found)
    );
    let found = compared(addr, &[far, "wss://r2.example"]).await;
    let rows = facts(&found);
    assert_eq!(rows[0], ["Fact", "wss://r1.example", "wss://r2.example"]);
}

// Property: from the first closed day to the first run of the month of `overlap` the relays stand side by side, with no
// word on the events that they share. Source of truth: docs/spec/web.md#compare, and the state of the table by hand.
#[tokio::test]
async fn compare_before_the_first_month() {
    let db = watched().await;
    ch(
        &db,
        "ALTER TABLE derived_state DELETE WHERE tbl = 'overlap' SETTINGS mutations_sync = 1",
    )
    .await;
    let addr = serve(&db).await;
    let found = compared(addr, &["wss://r1.example", "wss://r2.example"]).await;
    assert_eq!(fact(&facts(&found), "Health").len(), 2);
    assert!(!found.iter().any(|t| t.get("id") == Some("overlap")));
}

// Property: the health of a relay reads as on its page: a relay that waits keeps its word and has the wait beside it, and one
// that refuses for 7 days or more has the line of its refusal in the place of it. Source of truth: docs/spec/census.md#refusals.
#[tokio::test]
async fn compared_health_of_a_refusal() {
    let db = watched().await;
    let addr = serve(&db).await;
    let found = compared(addr, &["wss://r3.example", "wss://r4.example"]).await;
    let rows = facts(&found);
    let health = fact(&rows, "Health");
    assert!(
        health[0].starts_with("up waiting (rate limit)"),
        "{health:?}"
    );
    let refuses = "refuses this installation since 20";
    assert!(health[1].starts_with(refuses), "{health:?}");
}

// Property: where the statistics of the relays cannot be read, a notice for each says so over the table, the facts of the
// registry and of the checks stand, and nobody keeps the page. Source of truth: docs/spec/web.md#compare; a table of this
// test's own database that is not there.
#[tokio::test]
async fn statistics_that_are_not_read_take_themselves_alone() {
    let db = watched().await;
    let addr = serve(&db).await;
    let urls = ["wss://r1.example", "wss://r2.example"];
    let whole = facts(&compared(addr, &urls).await);
    ch(&db, "DROP TABLE relay_lag").await;
    let target = "/relays/compare?r=wss%3A%2F%2Fr1.example&r=wss%3A%2F%2Fr2.example";
    let answer = asked(addr, target, OPS).await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    assert_eq!(answer.header("cache-control"), Some("no-store"));
    let found = page(&answer);
    let says = main(&found);
    for url in urls {
        let lost = format!("The statistics of {url}: not read this time");
        assert!(says.contains(&lost), "{lost}: {says}");
    }
    let left = facts(&found);
    assert_eq!(left[0], ["Fact", urls[0], urls[1]]);
    for name in ["Health", "Open, median 24 h"] {
        assert_eq!(fact(&left, name), fact(&whole, name), "{name}");
    }
}
