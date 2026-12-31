//! The page of one relay (docs/spec/web.md#relay), over a socket, against the documents of the relay.

use std::net::SocketAddr;
use std::sync::Arc;

use bigbrotr_core::doc::{Source, thousands};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::time::created_month;
use bigbrotr_core::url::{Network, canonical};
use bigbrotr_core::{Kind, Level};
use bigbrotr_query::{Collect, Query, Relays};
use bigbrotr_serve::{http, web};
use bigbrotr_store::chain::Wall;
use bigbrotr_store::coordination::Coordination;
use serde_json::Value;

use crate::common::{AGENT, OPS, app, asked, get, private, start};
use crate::first_day::first_hour;
use crate::markup::{Tag, tags, within};
use crate::watched::{
    ALIAS, ONION, TWIN, cell, chosen, hrefs, page, percent, rows, serve, watched, words,
};

const ONE: &str = "/relays/wss/r1.example";

async fn json(addr: SocketAddr, target: &str) -> Value {
    asked(addr, target, OPS).await.ok()
}

async fn shown(addr: SocketAddr, target: &str) -> Vec<Tag> {
    page(&asked(addr, target, OPS).await)
}

/// The rows of the table of the block `id`, the cells of each joined by ` | `.
fn table(page: &[Tag], id: &str) -> Vec<String> {
    let rows = rows(within(page, id)).into_iter();
    let line = |row: Vec<(String, String)>| {
        let cells: Vec<String> = row.into_iter().map(|(_, text)| text).collect();
        cells.join(" | ")
    };
    rows.map(line).collect()
}

/// `2026-12-08 14:05:03` of a time of a document.
fn second(ms: &Value) -> String {
    let ms = ms.as_i64().unwrap();
    let day = web::fmt::day(ms.div_euclid(86_400_000));
    let s = ms.rem_euclid(86_400_000) / 1_000;
    format!("{day} {:02}:{:02}:{:02}", s / 3_600, s / 60 % 60, s % 60)
}

// Property (`web::relay_choice`): the fact sheet says what a person chooses a relay by in the words of its document: its
// place among the relays of its network, what it asks for and did with a written event, how far back an audit found it,
// the live events that came from it first, and the authors that name it. A row that has no value is not drawn, and what was
// not measured has its word. Source of truth: `/v1/relays/{relay}` over the same socket, and the rows of `chosen` by hand.
#[tokio::test]
async fn relay_choice() {
    let db = chosen().await;
    let addr = serve(&db).await;
    let sheet = async |relay: &str| {
        let found = shown(addr, &format!("/relays/wss/{relay}")).await;
        words(within(&found, "sheet"))
    };
    let (eight, nine) = (sheet("r8.example").await, sheet("r9.example").await);
    let doc = json(addr, "/v1/relays/wss/r8.example").await;
    let audited = second(&doc["keeps"]["audited_ms"])[..10].to_owned();
    for fact in [
        "Reads: open, as the last check saw".to_owned(),
        "Writes: stored, kept 24 h".to_owned(),
        format!("Goes back: 90 d measured audited {audited}"),
        "Came from it first: 25.0 % of 20 live events of 2026-11".to_owned(),
        "Declared by: 1,234 authors name it".to_owned(),
    ] {
        assert!(eight.contains(&fact), "{fact}: {eight}");
    }
    for fact in [
        "Reads: a login (NIP-42), as it asked here",
        "Writes: refused",
        "Goes back: no limit seen",
        "Declared by: 1 author names it",
    ] {
        assert!(nine.contains(fact), "{fact}: {nine}");
    }
    for none in ["Came from it first", "Place by that share"] {
        assert!(!nine.contains(none), "{none}: {nine}");
    }
    let place = &json(addr, "/v1/relays/wss/r1.example").await["reach"];
    let place = format!(
        "Place by that share: {} of {} clearnet relays with a share",
        place["place"].as_u64().unwrap(),
        place["places"].as_u64().unwrap()
    );
    let watched = sheet("r1.example").await;
    assert!(watched.contains(&place), "{place}: {watched}");
    let one = sheet("r10.example").await;
    for fact in ["Writes: not tested", "Goes back: not asked again yet"] {
        assert!(one.contains(fact), "{fact}: {one}");
    }
}

/// The words of a page for a method of the documents.
fn method(of: &Value) -> &str {
    match of.as_str().unwrap() {
        "neg" => "comparison of ids",
        "req" => "history",
        word => word,
    }
}

// Property (`web::relay_page_blocks`): each block of each tab of a relay that is watched in every way says the fields of
// its documents: the facts under the title with the alias and the other relay of the host, the answer, the fact sheet, the
// checks, the sessions, the record, and the NIP-11 document with what its last version changed. Source of truth: the
// documents of `/v1` over the same socket, and the rows of `watched` and of `recorded::world`.
#[tokio::test]
async fn relay_page_blocks() {
    let db = watched().await;
    let addr = serve(&db).await;
    let doc = json(addr, "/v1/relays/wss/r1.example").await;
    let stats = json(addr, "/v1/stats/relays/wss/r1.example").await;

    let summary = shown(addr, ONE).await;
    let main = words(within(&summary, "main"));
    let since = second(&doc["discovered"]["at_ms"])[..10].to_owned();
    let head = format!(
        "Relay wss://r1.example activeupclearnetcollectedknown since {since}aliases {ALIAS}same host also as {TWIN}"
    );
    assert!(main.contains(&head), "{head}: {main}");
    for (url, href) in [
        (ALIAS, "/relays/wss/alias.example/inbox"),
        (TWIN, "/relays/ws/r1.example"),
    ] {
        assert!(hrefs(&summary).contains(&href), "{url}");
    }
    let reach = &stats["reach"];
    let hours = reach["reachable_s"].as_f64().unwrap() + reach["unreachable_s"].as_f64().unwrap();
    let hours = (hours / 3_600.0).round();
    let share = percent(reach["reachable_share"].as_f64().unwrap());
    let days = reach["days"].as_u64().unwrap();
    let open = doc["latency"]["open_p50_ms"].as_u64().unwrap();
    let read = doc["latency"]["read_p50_ms"].as_u64().unwrap();
    let events = doc["collection"]["events_30d"].as_u64().unwrap();
    let answer = format!(
        "{share} reachable, of {hours} h measured in {days} days{open} ms to open, median of 24 h{events} events \
         seen in 30 days"
    );
    assert!(main.contains(&answer), "{answer}: {main}");

    let sheet = words(within(&summary, "sheet"));
    let o = &doc["open_success"];
    let left_out = ["limited", "refused", "unknown"].map(|word| o[word].as_u64().unwrap());
    let judged = o["attempted"].as_u64().unwrap() - left_out.iter().sum::<u64>();
    let alone = &doc["collection"]["seen_on_no_other"];
    let month = alone["month"].as_str().unwrap();
    let alone_share = percent(alone["share"].as_f64().unwrap());
    let removals = &doc["collection"]["removals"];
    let gone = percent(removals["unexplained_share"].as_f64().unwrap());
    let audited = thousands(removals["audited"].as_u64().unwrap());
    for fact in [
        format!("Reachable, 30 d: {share} of {hours} h"),
        format!("Answered, 7 d: {} of {judged} round", o["ok"]),
        format!("Open, median 24 h: {open} ms"),
        format!("Read, median 24 h: {read} ms"),
        "Measured from AS 24940, area u0, IPv4 and IPv6 (About)".to_owned(),
        "Reads: open, as the last check saw".to_owned(),
        "Writes: not tested".to_owned(),
        format!("Gone with no cause, {month}: {gone} of {audited} ids"),
        format!("Events seen, 30 d: {events}"),
        format!("On no other relay, {month}: {alone_share}"),
        "History: ".to_owned(),
    ] {
        assert!(sheet.contains(&fact), "{fact}: {sheet}");
    }
    let no_other = words(within(&summary, "alone"));
    let declared = &alone["declared"];
    let told = format!(
        "{alone_share} of its events of the month, {}, were seen on no other relay here",
        alone["events"]
    );
    let split = format!(
        "a write relay for {}, does not for {}; for {} no stored relay list tells",
        declared["yes"], declared["no"], declared["unknown"]
    );
    assert!(
        no_other.contains(&told) && no_other.contains(&split),
        "{no_other}"
    );

    // the numbers of both charts are the days of the document
    let days = doc["health_days"].as_array().unwrap();
    assert_eq!(days.len(), 29);
    let numbers = table(&summary, "numbers");
    for day in days {
        let n = |field: &str| day[field].as_u64().unwrap();
        let row = format!(
            "{} | {} | {} | {} | {} | {} | {} | {} ms | {} ms",
            day["day"].as_str().unwrap(),
            n("rounds"),
            n("answered"),
            n("limited"),
            n("refused"),
            n("failed"),
            n("unknown"),
            n("open_p50_ms"),
            n("read_p50_ms")
        );
        assert!(numbers.contains(&row), "{row}: {numbers:?}");
    }
    let gap = numbers
        .iter()
        .filter(|row| row.contains("census stopped: unknown"));
    assert_eq!(gap.count(), 1);
    for day in doc["collection"]["days"].as_array().unwrap() {
        let row = format!("{} | {}", day["day"].as_str().unwrap(), day["events"]);
        assert!(numbers.contains(&row), "{row}: {numbers:?}");
    }
    let first = doc["collection"]["days"][0]["day"].as_str().unwrap();
    let list = format!("/events?relay=wss:%2F%2Fr1.example&since={first}");
    assert!(hrefs(&summary).contains(&list.as_str()), "{list}");
    assert_eq!(asked(addr, &list, OPS).await.status, 200);

    let checks = shown(addr, &format!("{ONE}?view=checks")).await;
    let latest = table(&checks, "checks");
    let of_open = &doc["latest"]["open"];
    let row = format!(
        "open | ok | {} | {} ms · v4 192.0.2.45 · tcp 61 ms, tls 22 ms, upgrade 8 ms; dns apart, 18 ms | relay",
        second(&of_open["at_ms"]),
        of_open["ms"]
    );
    assert!(latest.contains(&row), "{row}: {latest:?}");
    assert!(latest.iter().any(|row| row.starts_with("nip11 | ok | ")));
    assert!(
        latest.contains(&"write | not tested | – | – | relay".to_owned()),
        "{latest:?}"
    );
    let of_checks = json(addr, "/v1/relays/wss/r1.example/-/checks?since=30d").await;
    let list = table(&checks, "list");
    let items = of_checks["items"].as_array().unwrap();
    assert_eq!(list.len(), items.len());
    for (row, item) in list.iter().zip(items) {
        let ms = item["ms"]
            .as_u64()
            .map_or("–".to_owned(), |ms| format!("{ms} ms"));
        let of = format!(
            "{} | {} | {} | {ms} | {} | –",
            item["type"].as_str().unwrap(),
            item["status"].as_str().unwrap(),
            item["round"],
            second(&item["at_ms"])
        );
        assert_eq!(*row, of);
    }

    let of_sessions = json(addr, "/v1/relays/wss/r1.example/-/sessions").await;
    let sessions = shown(addr, &format!("{ONE}?view=sessions")).await;
    let list = rows(within(&sessions, "list"));
    let items = of_sessions["items"].as_array().unwrap();
    assert_eq!(list.len(), items.len());
    for (row, item) in list.iter().zip(items) {
        assert_eq!(cell(row, ""), item["id"].to_string());
        assert_eq!(cell(row, "method"), method(&item["method"]));
        assert_eq!(cell(row, "found"), item["found"].to_string());
        assert_eq!(cell(row, "missing"), item["missing"].to_string());
        assert!(cell(row, "ran").contains(&second(&item["started_ms"])));
        let ended = match item["status"].as_str().unwrap() {
            "open" => "still running",
            "saturated" => "the relay sent its most",
            status => status,
        };
        assert!(row.iter().any(|(_, text)| text == ended), "{row:?}");
    }
    // of 7 days: the three sessions of `watched`, each with another status
    let week = table(&sessions, "week");
    assert_eq!(
        week,
        [
            "still running | 1 | 0 | 0 | it runs now",
            "ok | 0 | 1 | 0 | the whole window; every spot check passed",
            "interrupted | 0 | 0 | 1 | a part: from its start to the last event that was read",
        ]
    );

    let record = shown(addr, &format!("{ONE}?view=collection")).await;
    let removed = table(&record, "removals");
    let items = stats["removals"].as_array().unwrap();
    assert_eq!((removed.len(), items.len()), (2, 2));
    for (row, item) in removed.iter().zip(items.iter().rev()) {
        let n = |field: &str| thousands(item[field].as_u64().unwrap());
        let of = format!(
            "{} | {} | {} | {} | {} | {} | {} | {} | {}",
            item["month"].as_str().unwrap(),
            n("retention"),
            n("superseded"),
            n("deleted"),
            n("expired"),
            n("unexplained"),
            n("back"),
            n("audited"),
            percent(item["unexplained_share"].as_f64().unwrap())
        );
        assert_eq!(*row, of);
    }
    let delays = stats["arrival_delay"].as_array().unwrap();
    let events: u64 = delays.iter().map(|b| b["events"].as_u64().unwrap()).sum();
    let under = delays.iter().filter(|b| b["to_ms"] == 1);
    let under: u64 = under.map(|b| b["events"].as_u64().unwrap()).sum();
    #[expect(
        clippy::cast_precision_loss,
        clippy::as_conversions,
        reason = "a few events"
    )]
    let first = percent(under as f64 / events as f64);
    let delay = table(&record, "delay");
    assert_eq!(delay.len(), 1);
    assert!(
        delay[0].starts_with(&format!("2026-11 | {first} | "))
            && delay[0].ends_with(&events.to_string()),
        "{delay:?}"
    );
    let coverage = json(addr, "/v1/coverage?relay=wss://r1.example").await;
    let history = table(&record, "history");
    let methods = coverage["items"][0]["methods"].as_array().unwrap();
    assert_eq!(history.len(), methods.len());
    for (row, item) in history.iter().zip(methods) {
        let covered = percent(item["covered_of_asked"].as_f64().unwrap());
        assert!(
            row.starts_with(method(&item["method"])) && row.contains(&covered),
            "{row}"
        );
    }

    let versions = json(addr, "/v1/relays/wss/r1.example/-/nip11").await;
    let docs = shown(addr, &format!("{ONE}?view=docs")).await;
    let list = table(&docs, "versions");
    let items = versions["items"].as_array().unwrap();
    assert_eq!((list.len(), items.len()), (2, 2));
    for (row, item) in list.iter().zip(items) {
        let sha256 = item["sha256"].as_str().unwrap();
        assert!(row.starts_with(&sha256[..4]), "{row}");
        assert!(row.contains(&second(&item["first_fetched_ms"])));
        assert!(row.ends_with(&second(&item["last_fetched_ms"])));
    }
    let text = words(within(&docs, "doc"));
    assert!(
        text.contains(r#""supported_nips": [ 1, 11, 77 ]"#),
        "{text}"
    );
    assert_eq!(
        table(&docs, "diff"),
        [
            r#"limitation | not in the document | {"max_limit":500}"#,
            "supported_nips | [1,11] | [1,11,77]",
            r#"version | "1.0.2" | "1.0.4""#,
        ]
    );
}

// Property: another address of a relay has a page that says of which relay, since when, and nothing else, whatever tab is
// asked for. Source of truth: `alias_of` and `alias_at_ms` of `/v1/relays/{relay}`.
#[tokio::test]
async fn relay_page_of_an_alias() {
    let db = watched().await;
    let addr = serve(&db).await;
    crate::world::pg(
        &db,
        "UPDATE relay SET alias_at = '2026-11-19 08:00Z' WHERE id = 22",
    )
    .await;
    for view in [
        "",
        "?view=checks",
        "?view=collection",
        "?view=sessions",
        "?view=docs",
    ] {
        let found = shown(addr, &format!("/relays/wss/alias.example/inbox{view}")).await;
        let main = words(within(&found, "main"));
        let says = format!("Relay {ALIAS} Alias of wss://r1.example, decided on 2026-11-19.");
        assert!(main.contains(&says), "{main}");
        assert!(hrefs(&found).contains(&ONE));
        assert!(!found.iter().any(|t| t.is("block") || t.is("tabs")));
    }
}

// Property: a relay that is down says since when, one that refuses says so in the place of its health, one that waits says
// so beside it, one behind a CDN is at the edge of it, one that collect does not read says "not collected" on each part of
// the record and keeps the parts of the census, and a time over Tor says so. Source of truth: the relays of `watched`, docs/spec/web.md#relay and
// docs/spec/census.md#refusals.
#[tokio::test]
async fn relay_page_of_each_state() {
    let db = watched().await;
    let addr = serve(&db).await;
    let of = async |target: &str| words(within(&shown(addr, target).await, "main"));
    let down = of("/relays/wss/r7.example").await;
    assert!(down.contains("activedownclearnet"), "{down}");
    let refuses = of("/relays/wss/r4.example").await;
    assert!(
        refuses.contains("activerefuses this installation since 20"),
        "{refuses}"
    );
    assert!(
        refuses.contains("(HTTP 429 with Retry-After; host paused until 20"),
        "{refuses}"
    );
    let waits = of("/relays/wss/r3.example").await;
    assert!(
        waits.contains("activeupwaiting (rate limit) until 20"),
        "{waits}"
    );
    let cdn = of("/relays/wss/r5.example").await;
    assert!(
        cdn.contains("12 ms to open at the edge of its CDN, median of 24 h"),
        "{cdn}"
    );
    assert!(cdn.contains("Place: behind the CDN cloudflare"), "{cdn}");
    let onion = of(&format!("/relays/{}", ONION.replacen("://", "/", 1))).await;
    assert!(
        onion.contains("2.3 s to open through tor, median of 24 h"),
        "{onion}"
    );

    let dormant = of("/relays/wss/r19.example").await;
    assert!(
        dormant.contains("dormant (down), checked once a day"),
        "{dormant}"
    );
    assert!(dormant.contains("not collected"), "{dormant}");
    assert!(
        dormant.contains("Events seen, 30 d: not collected"),
        "{dormant}"
    );
    let record = of("/relays/wss/r19.example?view=collection").await;
    assert!(
        record.contains("The events of this relay are not collected."),
        "{record}"
    );
    let sessions = of("/relays/wss/r19.example?view=sessions").await;
    assert!(
        sessions.contains("Its events are not collected."),
        "{sessions}"
    );
    for text in [&dormant, &record, &sessions] {
        assert!(
            text.contains(
                "The relay is dormant, and this installation collects from active relays alone."
            ),
            "{text}"
        );
        assert!(!text.contains("network is off"), "one cause: {text}");
    }
    let docs = of("/relays/wss/r19.example?view=docs").await;
    assert!(
        docs.contains("no NIP-11 document of this relay is stored yet"),
        "{docs}"
    );

    for (target, status) in [
        ("/relays/wss/nowhere.example", 404),
        ("/relays/wss/r1.example?view=map", 400),
        ("/relays/wss/r1.example?type=open", 400),
        ("/relays/wss/r1.example?view=sessions&type=open", 400),
        ("/relays/wss/r1.example?view=checks&type=fast", 400),
        ("/relays/no-relay", 404),
    ] {
        assert_eq!(asked(addr, target, OPS).await.status, status, "{target}");
    }
    // an address that is no relay here has the answer of the box, with the ways forward
    let block = async |target: &str| {
        let page = tags(asked(addr, target, OPS).await.text());
        words(within(&page, "next"))
    };
    let next = block("/relays/wss/nowhere.example").await;
    assert!(next.contains("The known relays with this host"), "{next}");
    assert_eq!(next, block("/go?q=nowhere.example").await);
}

// Property (`web::one_cause_of_no_events`): a relay that is not collected has one cause for it on its page, the one that is
// true of this installation and of this relay, and none of the others; and so has one that is collected, where the record
// does not know it as active yet or the notes are skipped. Source of truth: the configuration and the states written here,
// docs/spec/web.md#relay.
#[tokio::test]
async fn one_cause_of_no_events() {
    let db = watched().await;
    let user = Coordination::connect(&db.postgres_url()).await.unwrap();
    let blocked = canonical("wss://r10.example").unwrap();
    user.relay_block(&blocked, &Wall).await.unwrap();
    let all = Collect {
        runs: true,
        relays: Relays::Discovered,
        networks: Network::ALL.to_vec(),
        own_hosts: Default::default(),
    };
    let list = |urls: &[&str]| Collect {
        relays: Relays::List(urls.iter().map(|url| canonical(url).unwrap()).collect()),
        ..all.clone()
    };
    let onion = format!("/relays/{}", ONION.replacen("://", "/", 1));
    let causes = [
        "The relay is dormant, and this installation collects from active relays alone",
        "The operator of this installation blocked the relay",
        "Its network is off: this installation does not ask it; [collect] networks turns it on",
        "This installation collects from one relay, not this one",
        "It is none of the 2 relays that this installation collects from",
        "This installation runs only the census",
        "The statistics do not know yet that this installation collects from the relay",
        "This installation does not collect notes (kind 1)",
    ];
    let full = KindPolicy::all(Level::Full);
    let no_notes = [(Selector::Kind(Kind(1)), Level::Skip)];
    let no_notes = KindPolicy::new(&no_notes, Level::Full).unwrap();
    let texts = async |collect: Collect, kinds: KindPolicy, relay: &str| {
        let operator = Query::new(
            db.store_as(&db.reader().await).await,
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            collect,
            kinds,
            Source::default(),
        );
        let app = private(&db, operator.await.unwrap()).await;
        let addr = start(app, http::api(), web::with_api(web::pages())).await;
        let target = format!("{relay}?view=collection");
        words(within(&shown(addr, &target).await, "main"))
    };
    let says = |text: &str, cause: &str| {
        let said: Vec<&str> = causes.into_iter().filter(|c| text.contains(c)).collect();
        assert_eq!(said, [cause], "{text}");
        assert!(text.to_lowercase().contains("not collected"), "{text}");
    };

    // relay 2 is active in PostgreSQL alone, and then in the record too
    let relay = "/relays/wss/r2.example";
    says(&texts(all.clone(), full.clone(), relay).await, causes[6]);
    let active = "INSERT INTO relay_state_log (relay, at, to_state, health) VALUES (2, '2026-01-01 00:00:00', 'active', 'up')";
    crate::world::ch(&db, active).await;
    // from the time in which this installation collected notes the relay has numbers, and they stand
    let none = "ALTER TABLE deletion_compliance DELETE WHERE relay = 2 SETTINGS mutations_sync = 1";
    crate::world::ch(&db, none).await;
    says(&texts(all.clone(), no_notes, relay).await, causes[7]);

    for (collect, relay, cause) in [
        (all.clone(), "/relays/wss/r19.example", causes[0]),
        (all.clone(), "/relays/wss/r10.example", causes[1]),
        (
            Collect {
                networks: vec![Network::Clearnet],
                ..all.clone()
            },
            &*onion,
            causes[2],
        ),
        (
            list(&["wss://r1.example"]),
            "/relays/wss/r2.example",
            causes[3],
        ),
        (
            list(&["wss://r1.example", "wss://r3.example"]),
            "/relays/wss/r2.example",
            causes[4],
        ),
        (
            Collect {
                runs: false,
                ..all.clone()
            },
            "/relays/wss/r2.example",
            causes[5],
        ),
    ] {
        says(&texts(collect, full.clone(), relay).await, cause);
    }
}

// Property (`web::relay_unblocked`): a relay that a user blocked and unblocked is "unblocked, being checked" on its page
// and in the list until a check, with the state that it had, also when its checks failed before the block, and no page
// says that it is down or checked once a day. One in a run of refusals still refuses, as `relay show` says, in both.
// Source of truth: docs/spec/census.md#sentence; 10 was active and 19 dormant, and 4 refuses since 10 days.
#[tokio::test]
async fn relay_unblocked() {
    let db = watched().await;
    let user = Coordination::connect(&db.postgres_url()).await.unwrap();
    let failed = "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, reason, round) \
                  SELECT id, now() - interval '1 day', state, state, 'unknown', 'failed', 'round', 1 \
                  FROM relay WHERE id IN (10, 19)";
    crate::world::pg(&db, failed).await;
    let urls = ["wss://r10.example", "wss://r19.example"];
    for url in urls.into_iter().chain(["wss://r4.example"]) {
        let url = canonical(url).unwrap();
        user.relay_block(&url, &Wall).await.unwrap();
        user.relay_unblock(&url, &Wall).await.unwrap();
    }
    let addr = serve(&db).await;
    let of = async |target: &str| words(within(&shown(addr, target).await, "main"));
    let list = of("/relays?view=directory&scope=known&state=active,dormant&limit=100").await;
    for (url, state) in urls.iter().zip(["active", "dormant"]) {
        let page = of(&format!("/relays/{}", url.replacen("://", "/", 1))).await;
        let said = format!("{state}unblocked, being checked");
        assert!(page.contains(&said), "{said}: {page}");
        assert!(!page.contains("once a day"), "{page}");
        let host = url.strip_prefix("wss://").unwrap();
        let row = list.rsplit(host).next().unwrap();
        assert!(row.starts_with(&said), "{host}: {row}");
    }
    let refuses = "activerefuses this installation since 20";
    let page = of("/relays/wss/r4.example").await;
    assert!(page.contains(refuses), "{page}");
    let row = list.rsplit("r4.example").next().unwrap();
    assert!(row.starts_with(refuses), "{row}");
}

// Property (#2749): a dormant relay that an import brought, and that nothing has checked, is "not asked by this
// installation" on its page and in the list, and no page says that it is down or checked once a day. Source of truth:
// docs/spec/census.md#sentence; the row of the log is that of an import.
#[tokio::test]
async fn relay_of_an_import() {
    let db = watched().await;
    let brought = "DELETE FROM relay_state_log WHERE relay = 19; \
                   INSERT INTO relay_state_log (relay, at, to_state, reason) VALUES (19, now(), 'dormant', 'import:1')";
    crate::world::pg(&db, brought).await;
    let addr = serve(&db).await;
    let of = async |target: &str| words(within(&shown(addr, target).await, "main"));
    let said = "dormantnot asked by this installation";
    let page = of("/relays/wss/r19.example").await;
    assert!(page.contains(said), "{page}");
    assert!(
        !page.contains("once a day") && !page.contains("(down)"),
        "{page}"
    );
    // a state that is never collected needs no scope
    let list = of("/relays?view=directory&state=dormant&limit=100").await;
    let row = list.rsplit("r19.example").next().unwrap();
    assert!(row.starts_with(said), "{row}");
}

// Property (`web::relay_summary_reads`): the summary names the document of the relay and that of its statistics, and no
// other one, and sends to ClickHouse no more statements than these two documents do. Source of truth: the source lines of
// the page, and the statements that ClickHouse logged for the page and for the documents.
#[tokio::test]
async fn relay_summary_reads() {
    let db = watched().await;
    let addr = serve(&db).await;
    let found = shown(addr, ONE).await;
    let documents: Vec<&str> = hrefs(&found)
        .into_iter()
        .filter(|href| href.starts_with("/v1/"))
        .collect();
    assert_eq!(documents.len(), 2, "{documents:?}");
    assert_eq!(documents[0], "/v1/relays/wss/r1.example");
    assert!(documents[1].starts_with("/v1/stats/relays/wss/r1.example?since="));
    let mark = "SELECT 'the next page'";
    for target in [ONE, documents[0], documents[1]] {
        db.clickhouse().query(mark).execute().await.unwrap();
        assert_eq!(asked(addr, target, OPS).await.status, 200);
    }
    let sent: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE type != 'QueryStart' AND current_database = ? \
             AND query_kind = 'Select' AND query NOT LIKE '%query_log%' ORDER BY query_start_time_microseconds",
            8,
        )
        .await;
    let sent: Vec<usize> = sent
        .split(|sql| sql.starts_with(mark))
        .skip(1)
        .map(<[_]>::len)
        .collect();
    let [page, relay, stats] = sent[..] else {
        panic!("{sent:?}")
    };
    assert!(page > 0 && page <= relay + stats, "{sent:?}");
}

// Property: what a tab reads beside the document of the relay takes no page: where that read fails, the notice stands in
// its place, and the relay with its state, its other blocks and its tabs is there. What the request has wrong is the answer
// of the page. Source of truth: docs/spec/web.md#speed, "A block whose read fails"; a table or a
// column of this test's own database that is not there.
#[tokio::test]
async fn a_tab_fails_alone() {
    for (sql, view, lost, kept) in [
        (
            "DROP TABLE relay_lag SYNC",
            "summary",
            "The statistics of 30 days",
            "sheet",
        ),
        (
            "DROP TABLE relay_lag SYNC",
            "collection",
            "The months of its removals and of its delay",
            "history",
        ),
        (
            "DROP TABLE coverage_span SYNC",
            "collection",
            "The months of its history",
            "removals",
        ),
        // the relay has the facts of its document, and the tab alone the document as it came
        (
            "ALTER TABLE docs DROP COLUMN body",
            "docs",
            "Its NIP-11 documents",
            "",
        ),
    ] {
        let db = watched().await;
        let addr = serve(&db).await;
        let target = format!("{ONE}?view={view}");
        let lost = format!("{lost} could not be read this time.");
        // the title, the state and the answer, up to the tabs
        let head = |page: &[Tag]| {
            let mut parts = within(page, "main").split(|t| t.name == "nav");
            words(parts.nth(1).unwrap())
        };
        let whole = shown(addr, &target).await;
        assert!(!words(&whole).contains(&lost), "{}", words(&whole));
        db.clickhouse().query(sql).execute().await.unwrap();
        let left = shown(addr, &target).await;
        let text = words(&left);
        assert!(text.contains(&lost), "{lost}: {text}");
        // what was not read is not "not counted yet": no more waits for a count than before
        let waits = |page: &[Tag]| words(page).matches("not counted yet").count();
        assert_eq!(waits(&left), waits(&whole), "{text}");
        assert!(head(&left).contains("r1.example"), "{text}");
        // the answer of the summary is of its statistics
        if view != "summary" {
            assert_eq!(head(&left), head(&whole), "{lost}");
        }
        if !kept.is_empty() {
            assert!(!words(within(&left, kept)).is_empty(), "{kept}: {text}");
        }
        let wrong = asked(addr, &format!("{ONE}?view=docs&cursor=x"), OPS).await;
        assert_eq!(wrong.status, 400, "{}", wrong.text());
    }
}

// Property (`web::relay_paths_as_api`): a relay whose path has the words of a view, a separator or an escape opens its own
// page, as in the API, and `?view=` is never a part of the address of a relay. Source of truth: the six relays of
// `relay_path_vs_subresource` (crates/serve/tests/http/http.rs) and the names that their pages print.
#[tokio::test]
async fn relay_paths_as_api() {
    let db = bigbrotr_store::testkit::TempDb::new().await;
    crate::recorded::canon_loader(&db).await;
    let urls = [
        "wss://example.com",
        "wss://example.com/checks",
        "wss://example.com/-/checks",
        "wss://example.com/%2D",
        "wss://example.com/%5B",
        "ws://[2606:4700:4700::1111]:7777/nostr",
    ];
    // a host has its name once: each relay of the first host stands beside the others
    let relays = urls.iter().enumerate();
    for (n, url) in relays {
        let n = n + 1;
        let host = if n == 6 { 2 } else { 1 };
        let name = if n == 6 {
            "[2606:4700:4700::1111]"
        } else {
            "example.com"
        };
        let sql = format!(
            "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES ({host}, '{name}', 'clearnet') \
               ON CONFLICT DO NOTHING; \
             INSERT INTO relay (id, url, norm_version, host, network, state, state_at, discovered_at, \
               discovered_source) OVERRIDING SYSTEM VALUE \
             VALUES ({n}, '{url}', 1, {host}, 'clearnet', 'active', now(), now(), 'seed')"
        );
        crate::world::pg(&db, &sql).await;
        let copy = format!(
            "INSERT INTO relays (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) \
             VALUES ({n}, '{url}', 'clearnet', {host}, 1, 0, now64(3), 'seed')"
        );
        crate::world::ch(&db, &copy).await;
    }
    let addr = serve(&db).await;
    for url in urls {
        let path = http::link(
            "/relays",
            &bigbrotr_core::url::canonical(url).unwrap(),
            None,
        );
        for (view, block) in [
            ("", "sheet"),
            ("?view=checks", "checks"),
            ("?view=collection", "history"),
        ] {
            let found = shown(addr, &format!("{path}{view}")).await;
            let title = found.iter().position(|t| t.name == "h1").unwrap();
            let end = found[title..].iter().position(|t| t.name == "/h1").unwrap();
            assert_eq!(
                words(&found[title..title + end]),
                format!("Relay {url}"),
                "{path}{view}"
            );
            assert!(
                found.iter().any(|t| t.get("id") == Some(block)),
                "{path}{view}"
            );
        }
    }
}

// Property (`web::relay_operator_block`, `web::relay_operator_contact`): the block for the operator of the relay names
// this installation as its connections do, with the sockets, the checks and the events of the last day, what it asked
// today, and the page for operators; the contact stands there only when one is set. Source of truth: the document of the
// relay, and the `User-Agent` of the installation of the tests.
#[tokio::test]
async fn relay_operator_block() {
    let db = watched().await;
    let addr = serve(&db).await;
    let doc = json(addr, "/v1/relays/wss/r1.example").await;
    let found = shown(addr, ONE).await;
    let block = within(&found, "operator");
    let says = words(block);
    let sockets = &doc["live"]["sockets"];
    let checks = doc["latency"]["checks"].as_u64().unwrap();
    let received = thousands(doc["received"]["last_24h"].as_u64().unwrap());
    let asked_of = &doc["asked"];
    for line in [
        format!("This installation reads the relay as {AGENT}"),
        format!(
            "In the last 24 h: {} live socket · {} history sockets · {checks} checks · {received} events received",
            sockets["live"], sockets["history"]
        ),
        format!(
            "{} (UTC): {} connections · {} requests · 17 MB of history · 2 refusals · HTTP 429 × 2",
            asked_of["day"].as_str().unwrap(),
            asked_of["connections"],
            asked_of["requests"]
        ),
    ] {
        assert!(says.contains(&line), "{line}: {says}");
    }
    assert_eq!((sockets["live"].as_u64(), checks), (Some(1), 2));
    let operators = hrefs(block);
    assert!(
        operators
            .iter()
            .any(|href| href.ends_with("/operators") && AGENT.contains(href)),
        "{operators:?}"
    );
    assert!(
        says.contains("Contact of this installation: mailto:ops@example.org"),
        "{says}"
    );
    assert!(operators.contains(&"mailto:ops@example.org"));

    let mut app = app(&db).await;
    let serve = Arc::get_mut(&mut app).unwrap();
    serve.installation.about.contact = None;
    let addr = start(app, http::api(), web::pages()).await;
    let found = shown(addr, ONE).await;
    assert!(!words(within(&found, "operator")).contains("Contact"));
}

// Property (`web::relay_operator_refused`): while the relay refuses this installation, the block for its operator starts
// with the refusal line of the head of the page and says until when no request goes out. Source of truth: the head of the
// same page, and `refused.paused_until_ms` of the document.
#[tokio::test]
async fn relay_operator_refused() {
    let db = watched().await;
    let addr = serve(&db).await;
    let doc = json(addr, "/v1/relays/wss/r4.example").await;
    let found = shown(addr, "/relays/wss/r4.example").await;
    let until = second(&doc["refused"]["paused_until_ms"])[..16].to_owned();
    let block = words(within(&found, "operator"));
    let (_, block) = block
        .split_once("For the operator of this relay Now: ")
        .unwrap();
    let (line, after) = block.split_once(". ").unwrap();
    let pause = format!("The pause is respected: no request until {until} UTC.");
    assert!(after.starts_with(&pause), "{after}");
    let head = found.iter().position(|t| t.is("tabs")).unwrap();
    assert!(words(&found[..head]).contains(line), "{line}");
}

// Property: a visitor of a public installation gets the page of a relay with its title, its description and its canonical
// address, without the parameters of a tab; the title and the description have no text of a stranger but the host. Source
// of truth: docs/spec/web.md#share.
#[tokio::test]
async fn relay_page_to_share() {
    let db = watched().await;
    let addr = serve(&db).await;
    for view in ["", "?view=docs"] {
        let answer = get(addr, &format!("{ONE}{view}")).await;
        let found = page(&answer);
        let title = found.iter().find(|t| t.name == "title").unwrap();
        assert!(
            title.text.starts_with("r1.example · relay · "),
            "{}",
            title.text
        );
        let canonical = found
            .iter()
            .find(|t| t.get("rel") == Some("canonical"))
            .unwrap();
        assert!(
            canonical.get("href").unwrap().ends_with(ONE),
            "{canonical:?}"
        );
        let of = found
            .iter()
            .find(|t| t.get("name") == Some("description"))
            .unwrap();
        let description = of.get("content").unwrap();
        assert!(description.starts_with("up · "), "{description}");
        assert!(
            description.contains("10 events seen in 30 days. As of "),
            "{description}"
        );
    }
}

// Property: before the first closed day each tab says what it has: the summary has the events that the relay gave so far,
// those of an open session too once collect has a number of it, and no 0 before that, with no share and no empty chart;
// the checks say that no round ran, the collection says the covered part of the document or that nothing was asked, and
// claims nothing of a NIP-11 document that was not read; the comparison draws no empty strips. Source of truth: the
// document of the relay over the same socket; the sessions written here.
#[tokio::test]
async fn relay_page_before_the_first_closed_day() {
    let db = first_hour().await;
    let addr = serve(&db).await;
    // no census round came to this one
    let (url, path) = ("wss://r4.example", "wss/r4.example");
    let session = async |id: u32, ended: &str, status: &str, found: u32| {
        let sql = format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status, found) \
             VALUES ({id}, 4, 'anon', 'req', '{{}}', 0, 0, now64(3) - 60, {ended}, '{status}', {found})"
        );
        crate::world::ch(&db, &sql).await;
    };
    let received = async || {
        let summary = page(&asked(addr, &format!("/relays/{path}"), OPS).await);
        words(within(&summary, "events"))
    };
    let so_far = received().await;
    assert!(so_far.contains("0 events received so far"), "{so_far}");
    session(8_801, "0", "open", 0).await;
    let so_far = received().await;
    assert!(!so_far.contains("received so far"), "{so_far}");
    assert!(
        so_far.contains("1 open session has no number yet."),
        "{so_far}"
    );
    session(8_802, "now64(3)", "ok", 2_343).await;
    let so_far = received().await;
    assert!(so_far.contains("2,343 events received so far"), "{so_far}");
    assert!(
        so_far.contains("1 open session has no number yet."),
        "{so_far}"
    );
    let counted = "INSERT INTO relay_status (relay, at, socket, attempts, open_found) \
                   VALUES (4, now(), 'connected', 0, '{\"8801\": 57}') \
                   ON CONFLICT (relay) DO UPDATE SET open_found = EXCLUDED.open_found";
    crate::world::pg(&db, counted).await;
    let so_far = received().await;
    assert!(so_far.contains("2,400 events received so far"), "{so_far}");
    assert!(!so_far.contains("open session"), "{so_far}");
    let doc = json(addr, &format!("/v1/relays/{path}")).await;
    assert!(doc["latest"]["nip11"].is_null() && doc["latest"]["open"].is_null());
    let shown = async |view: &str| page(&asked(addr, &format!("/relays/{path}{view}"), OPS).await);
    let summary = shown("").await;
    assert!(words(within(&summary, "health")).contains("No closed day has a census round"));
    let checks = words(within(&shown("?view=checks").await, "checks"));
    assert!(
        checks.contains("No census round has checked this relay yet."),
        "{checks}"
    );
    let tab = shown("?view=collection").await;
    assert!(!words(within(&tab, "removals")).contains("declares"));
    let history = words(within(&tab, "history"));
    let says = match doc["collection"]["history"]["t_from"].as_u64() {
        None => "The past of this relay: not asked.".to_owned(),
        Some(from) => format!("The past of this relay: back to {}", created_month(from)),
    };
    assert!(history.contains(&says), "{says}: {history}");
    assert!(!history.contains("leaves events out"), "{history}");
    let seen = "UPDATE relay_status SET leaves_out_at = '2027-01-03 10:00+00' WHERE relay = 4";
    crate::world::pg(&db, seen).await;
    let history = words(within(&shown("?view=collection").await, "history"));
    let says = "This relay leaves events out of its answers, seen since 2027-01-03";
    assert!(history.contains(says), "{history}");
    let both = format!("/relays/compare?r={url}&r=wss://r1.example");
    let both = page(&asked(addr, &both, OPS).await);
    assert!(!both.iter().any(|t| t.get("id") == Some("health")));
}

// Property: the pages claim nothing of a document that no field of the relay says: the retention that the relay states is
// not "none", and after a document came back the change is not dated with its first fetch. Source of truth: the two
// documents, by hand, fetched as A, B, A.
#[tokio::test]
async fn relay_documents_claim_what_is_known() {
    let db = watched().await;
    let now = bigbrotr_core::unix_ms(std::time::SystemTime::now());
    let since = |days: i64| now - days * crate::world::DAY;
    let a = br#"{"name":"nine","retention":[{"time":86400}]}"#;
    let b = br#"{"name":"nine"}"#;
    crate::world::fetched(&db, 9, a, &[since(50), since(1)]).await;
    crate::world::fetched(&db, 9, b, &[since(30), since(20)]).await;
    let addr = serve(&db).await;
    let nine = "/relays/wss/r9.example";
    let record = shown(addr, &format!("{nine}?view=collection")).await;
    let record = words(within(&record, "removals"));
    assert!(!record.contains("declares no retention"), "{record}");
    let docs = shown(addr, &format!("{nine}?view=docs")).await;
    let diff = words(within(&docs, "diff"));
    let day = |ms: i64| web::fmt::day(ms.div_euclid(86_400_000));
    assert!(diff.contains(&day(since(20))), "{diff}");
    assert!(!diff.contains(&day(since(50))), "{diff}");
}

// Property: with the census off a relay with no closed day of rounds says that nothing here measures it, and never that a
// round comes later. Source of truth: docs/spec/web.md#states ("Census off") and `missing` of the document.
#[tokio::test]
async fn relay_with_the_census_off() {
    let db = watched().await;
    crate::world::pg(&db, "DELETE FROM role_status WHERE role = 'census'").await;
    let addr = serve(&db).await;
    let doc = json(addr, "/v1/relays/wss/r8.example").await;
    assert!(doc["health"].is_null(), "{doc}");
    let found = shown(addr, "/relays/wss/r8.example").await;
    let health = words(within(&found, "health"));
    assert!(
        health.contains("Its health and its reach are not measured here."),
        "{health}"
    );
}

// Property: the chart of the events has the 30 days of the relay's own count, also while another table of the statistics
// is days behind and the relay has no event on the last of them: no day is left out, and no day before the first is a
// zero. Source of truth: `collection.days` and `collection.complete_to` of the document.
#[tokio::test]
async fn relay_events_end_with_their_own_days() {
    let db = watched().await;
    let counted = "INSERT INTO derived_state (tbl, done_ins, epoch, canon, canon_removed, kept_months, state, updated) \
        SELECT tbl, if(tbl = 'relay_day', done_ins + 2, done_ins - 20), epoch, canon, canon_removed, kept_months, state, \
               now64(3) \
        FROM derived_state FINAL WHERE tbl IN ('relay_day', 'coverage_month')";
    crate::world::ch(&db, counted).await;
    let addr = serve(&db).await;
    let doc = json(addr, "/v1/relays/wss/r1.example").await;
    let days = doc["collection"]["days"].as_array().unwrap();
    let to = doc["collection"]["complete_to"].as_str().unwrap();
    assert!(days.last().unwrap()["day"].as_str().unwrap() < to);
    let numbers = table(&shown(addr, ONE).await, "numbers");
    let rows = numbers.iter().filter_map(|row| row.split_once(" | "));
    // those of the health have more cells, or words
    let rows: Vec<(&str, &str)> = rows.filter(|(_, n)| n.parse::<u64>().is_ok()).collect();
    let last = rows.iter().position(|(day, _)| *day == to).unwrap();
    // the chart has its newest or its oldest day first
    assert!(last == 0 || last + 1 == rows.len(), "{rows:?}");
    assert_eq!(rows.len(), 30, "{rows:?}");
    for (day, events) in rows {
        let of = days.iter().find(|of| of["day"] == day);
        let wanted = of.map_or("0".to_owned(), |of| of["events"].to_string());
        assert_eq!(events, wanted, "{day}");
    }
}
