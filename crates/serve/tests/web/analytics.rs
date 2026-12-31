//! The pages of what the relays give and keep, and of the relays against each other (docs/spec/web.md#stats): their numbers
//! are those of the documents that they name. Over a socket.

use std::collections::BTreeSet;
use std::net::SocketAddr;

use bigbrotr_core::doc::{QUESTIONS, thousands};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};

use crate::common::{OPS, asked, private, query_storing, start};
use crate::markup::{Tag, within};
use crate::questions::{
    AT_ONCE, a_year, document, documents, has_cite, links, open, open_keeping, page, rows, whole,
    words,
};
use crate::recorded::{AUTHOR, D};
use crate::world::{self, R, ch};

/// The drawing in each row of the table in the element `id`.
fn drawings<'a>(page: &'a [Tag], id: &str) -> Vec<&'a [Tag]> {
    let mut cells = within(page, id).split(|t| t.name == "td" && t.is("barc"));
    cells.next();
    let drawing = |cell: &'a [Tag]| cell.split(|t| t.name == "/td").next().unwrap();
    cells.map(drawing).collect()
}

/// Asserts that the bar in each row of the table in the element `id` is the share of its item on a ground of 100 %, and that
/// a share that is not known has none.
fn bars_are_shares(page: &[Tag], id: &str, items: &[Value]) {
    let drawings = drawings(page, id);
    assert_eq!(drawings.len(), items.len());
    for (drawing, item) in drawings.iter().zip(items) {
        let bar = drawing.iter().find(|t| t.is("bar"));
        let wide = bar.map(|t| t.get("width").unwrap().strip_suffix('%').unwrap());
        let wide: Option<f64> = wide.map(|wide| wide.parse().unwrap());
        let share = item["share"].as_f64().map(|share| share * 100.0);
        assert_eq!(wide.is_some(), share.is_some(), "{item}");
        let apart = wide.unwrap_or(0.0) - share.unwrap_or(0.0);
        assert!(apart.abs() < 0.01, "{wide:?}: {item}");
    }
}

/// The rows of these questions for so many `months` that end with 2026-11, over the relays 1 to `relays`. The relays 1 and
/// 2 have one content; the relay 3 states a limit; nothing looked at what the relay 4 did with the deletion requests.
pub(crate) async fn fill(db: &TempDb, months: u32, relays: u32) {
    // the small installation has rows of the same keys
    for table in [
        "overlap",
        "arrival_spread",
        "id_checks",
        "deletion_compliance",
        "no_holder_left",
        "selective_absence",
        "selective_absence_author",
        "relay_reach",
        "relay_census_day",
        "holder_month",
    ] {
        ch(db, &format!("TRUNCATE TABLE {table}")).await;
    }
    let first = "addMonths(toDate('2026-11-01'), -toInt32(number))";
    let month = format!("toYYYYMM({first})");
    let numbers = format!("numbers({months}) ARRAY JOIN range(1, {relays} + 1) AS relay");
    let kinds = "ARRAY JOIN [1, 3, 6, 7, 10002, 30023] AS kind";
    // the events of a relay; the relay 2 has almost those of the relay 1
    let events = |relay: &str| {
        format!(
            "(if({relay} = 2, 991500, 1000000 - {relay} * 8000 * 20 / {relays}) + number * 100)"
        )
    };
    for sql in [
        // each pair in both directions; the shared events are a part of those of the smaller relay
        format!(
            "INSERT INTO overlap (r1, month, r2, n, as_of) \
             SELECT r1, {month}, r2, toUInt64(multiIf(r1 = r2, {}, r1 + r2 = 3, 990000, \
                    least({}, {}) * (90 - abs(toInt32(r1) - r2) * 60 / {relays}) / 100)), {D} \
             FROM numbers({months}) ARRAY JOIN range(1, least({relays}, 40) + 1) AS r1 \
             ARRAY JOIN range(1, least({relays}, 40) + 1) AS r2",
            events("r1"),
            events("r1"),
            events("r2")
        ),
        format!(
            "INSERT INTO arrival_spread (month, kind, kb, b, ins, n) \
             SELECT {month}, kind, band, b, {D}, intDiv(400000 / band, 1 + abs(b - 6 - band / 5)) \
             FROM numbers({months}) {kinds} ARRAY JOIN [2, 3, 5, 10, 20, 50] AS band ARRAY JOIN range(30) AS b"
        ),
        format!(
            "INSERT INTO id_checks (relay, month, claim, ins, served, not_served, not_checkable) \
             SELECT relay, {month}, c.1, {D}, c.2, c.3 + relay % 7, relay % 4 FROM {numbers} \
             ARRAY JOIN [('announced', 118, 2), ('known', 3, 80)] AS c WHERE relay != 5"
        ),
        // too few answers for a share, and none that says either
        format!(
            "INSERT INTO id_checks (relay, month, claim, ins, served, not_served, not_checkable) \
             SELECT 5, {month}, c.1, {D}, c.2, 0, 3 FROM numbers({months}) \
             ARRAY JOIN [('announced', 7), ('known', 0)] AS c"
        ),
        format!(
            "INSERT INTO deletion_compliance (month, relay, kind, told, still_served, still_announced, removed, as_of) \
             SELECT {month}, relay, kind, 9000 - relay * 10, 0, if(relay = 4, 0, 1200), if(relay = 4, 0, 5100 + relay), {D} \
             FROM {numbers} {kinds}"
        ),
        // nobody audited a holder of an event of the kind 6
        format!(
            "INSERT INTO no_holder_left (month, kind, events, not_audited, caused, none_left, as_of) \
             SELECT {month}, kind, 1000000 + number * 1000, if(kind = 6, 1000000 + number * 1000, 52000), \
                    if(kind = 6, 0, 8100), if(kind = 6, 0, 1200 + number), {D} \
             FROM numbers({months}) {kinds}"
        ),
        format!(
            "INSERT INTO selective_absence (month, relay, kind, expected, refused_or_never, removed, audited, as_of) \
             SELECT {month}, relay, kind, 700000 - relay * 900, 6100 + relay, if(relay = 4, 0, 11), if(relay = 4, 0, 500000), {D} \
             FROM {numbers} {kinds}"
        ),
        format!(
            "INSERT INTO selective_absence_author \
             (month, relay, author, kind, expected, days, refused_or_never, removed, audited, as_of) \
             SELECT {month}, relay, unhex('{AUTHOR}'), 1, 40, 6, 38, 1, 39, {D} FROM {numbers}"
        ),
        format!(
            "INSERT INTO relay_reach (relay, day, reachable_s, unreachable_s, unknown_s, refused_s, checks, open_ms, read_ms) \
             SELECT relay, toDate({D} - number), 86000 - relay * 90, 400 + relay * 90, 0, 0, 6, [80 + relay, 90], [120 + relay] \
             FROM numbers(20) ARRAY JOIN range(3, {relays} + 1) AS relay"
        ),
        // the census has no row of the day before the last one
        format!(
            "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) \
             SELECT toDate({D} - number), s.1, 'all', '', s.2 - number, s.2 - number, 900, 40 FROM numbers(400) \
             ARRAY JOIN [('answered', 1200), ('known', 2000)] AS s WHERE number != 1"
        ),
        // the last one is of the last day alone
        format!(
            "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) \
             SELECT toDate({D} - number), 'answered', 'software', v.1, v.2 - number, 1000, v.2 - number, 3 FROM numbers(400) \
             ARRAY JOIN [('strfry', 640), ('<script>alert(1)</script>', 520), ('nostream', 410), ('khatru', 405), \
                         ('new', 401)] AS v WHERE number != 1 AND (v.1 != 'new' OR number = 0)"
        ),
        // four of the longest texts of strangers, on as many days as one document has room for
        format!(
            "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) \
             SELECT toDate({D} - number), 'answered', 'tls_issuer', concat(repeat('\u{202e}', 60), toString(1000 + k)), \
                    400 - k, 1000, 400 - k, 0 FROM numbers(125) ARRAY JOIN range(4) AS k"
        ),
        // one value a day for as many days as a chart has, and on the last day as many more as the document has room for
        format!(
            "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) \
             SELECT toDate({D} - if(number < 400, number, 0)), 'known', 'software', \
                    concat(repeat('\u{202e}', 60), toString(1000 + greatest(number, 399) - 399)), \
                    2000 - greatest(number, 399), 2000, 900, 40 FROM numbers(500)"
        ),
        // on this day the documents were read, and no relay stated a version
        format!(
            "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) \
             SELECT toDate({D} - 3), 'answered', 'retention_declared', 'no', 900, 900, 800, 3"
        ),
        // the operators whose key one relay alone states are one row with no value
        format!(
            "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) \
             SELECT toDate({D} - number), 'answered', 'operator', v.1, v.2, 50, v.2, 0 FROM numbers(2) \
             ARRAY JOIN [('', 30), (repeat('ab', 32), 12)] AS v"
        ),
        // more values than a document has rows, each of the longest text of a stranger
        format!(
            "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) \
             SELECT toDate({D} - 20 * d), 'answered', 'version', concat(repeat('\u{202e}', 60), leftPad(toString(number), 4, '0')), \
                    900 - number, 1000, 900 - number, 0 FROM numbers(600) ARRAY JOIN [0, 1] AS d"
        ),
        format!(
            "INSERT INTO holder_month (month, dim, key, position, events, notes, on_one_relay, as_of) \
             SELECT {first}, g.1, g.2, g.3, g.4 + number, g.5, g.6, {D} FROM numbers({months}) ARRAY JOIN \
             [('cover', '1', 1, 900000, 0, 0), ('cover', '2', 2, 100000, 0, 0), \
              ('no_other_host', 'example.com', 0, 45000, 9000, 40000), ('no_other_network', 'clearnet', 0, 990000, 9000, 40000), \
              ('no_other_address', '192.0.2.7', 0, 46000, 9000, 39000), \
              ('no_other_country', 'DE', 0, 210000, 9000, 25000), ('no_other_country', 'relay:3', 0, 1500, 9, 1500), \
              ('no_other_country', 'cdn:cloudflare', 0, 8200, 7, 90)] AS g"
        ),
        format!(
            "INSERT INTO holder_month (month, dim, key, position, events, notes, on_one_relay, as_of) \
             SELECT {first}, 'no_other_software', concat(repeat('\u{202e}', 60), leftPad(toString(k), 4, '0')), 0, 700 - k, 1, 0, {D} \
             FROM numbers({months}) ARRAY JOIN range(120) AS k"
        ),
        // what a relay states as its software can look like the URL of another one
        format!(
            "INSERT INTO holder_month (month, dim, key, position, events, notes, on_one_relay, as_of) \
             SELECT {first}, 'no_other_software', s.1, 0, s.2, 1, 0, {D} FROM numbers({months}) \
             ARRAY JOIN [('wss://r3.example', 900), ('\u{202e}live://x', 800)] AS s"
        ),
    ] {
        ch(
            db,
            &format!("{sql} SETTINGS max_partitions_per_insert_block = 0"),
        )
        .await;
    }
}

/// So many relays with long names after the twenty of the fixture.
pub(crate) async fn more_relays(db: &TempDb, to: u32) {
    let name = "a-relay-of-a-long-and-telling-name.community";
    let relays: Vec<R> = (21..=to)
        .map(|n| R::active(n, &format!("wss://r{n}.{name}.example/inbox"), n, "up"))
        .collect();
    world::registry(db, &relays).await;
}

/// The year of the other questions, with the rows of these.
pub(crate) async fn filled() -> TempDb {
    let db = a_year().await;
    fill(&db, 13, 20).await;
    db
}

fn count(n: &Value) -> String {
    thousands(n.as_u64().unwrap())
}

fn share(n: &Value) -> String {
    format!("{:.1} %", n.as_f64().unwrap() * 100.0)
}

fn items(doc: &Value) -> &Vec<Value> {
    doc["items"].as_array().unwrap()
}

/// Every page of one of these questions has its question, its document, the cite line of it byte for byte and the command
/// of the terminal; each link that changes it answers; each field of its form is a parameter of its document; and its SQL
/// runs over the views.
async fn has_the_form(db: &TempDb, addr: SocketAddr, name: &str, target: &str) -> Vec<Tag> {
    let page = page(addr, target).await;
    let text = words(&page);
    let of = QUESTIONS.iter().find(|of| of.name == name).unwrap();
    assert!(
        text.contains(of.asks) && text.contains(of.meaning),
        "{target}: {text}"
    );
    let cite = document(addr, &page, 0).await["cite"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(has_cite(&page, &cite), "{target}: {cite}: {text}");
    let command = cite.rsplit_once(" · ").unwrap().1;
    let command = format!("in a terminal: {command}");
    assert!(text.contains(&command), "{target}: {command}: {text}");
    let path = target.split('?').next().unwrap();
    let own = links(&page)
        .into_iter()
        .filter(|href| href.starts_with(path));
    let own = own.map(str::to_owned);
    let is_field = |tag: &&Tag| tag.name == "input" && tag.get("type") == Some("text");
    let door = |tag: &Tag| {
        let field = tag.get("name").filter(|name| *name != "q")?;
        let value = match field {
            "kinds" | "min_answers" | "min_checks" => "7",
            "relay" => "wss://r1.example",
            // the two of a pair go together
            "relay_a" => "wss://r1.example&relay_b=wss://r2.example",
            "relay_b" => "wss://r1.example&relay_a=wss://r2.example",
            "days" => "30",
            "network" => "tor",
            "group_containment" | "author_share" | "relay_share" => "0.5",
            "group_min_shared" => "1000",
            "largest" => "30",
            "as_of" => "2026-12-09",
            _ => "2026-11",
        };
        Some(format!("/v1{path}?{field}={value}"))
    };
    let doors = page.iter().filter(is_field).filter_map(door);
    let every: BTreeSet<String> = documents(&page)
        .into_iter()
        .chain(own)
        .chain(doors)
        .collect();
    let answers = |of: String| async move {
        let answer = asked(addr, &of, OPS).await;
        assert_eq!(answer.status, 200, "{target}: {of}: {}", answer.text());
    };
    stream::iter(every)
        .for_each_concurrent(AT_ONCE, answers)
        .await;
    let sql = within(&page, "cite").iter().filter(|t| t.name == "pre");
    for sql in sql {
        let sql = sql.text.replace("bb.", &format!("{}.bb_", db.name()));
        let of = format!("SELECT count() FROM ({sql})");
        let of: u64 = db.clickhouse().query(&of).fetch_one().await.unwrap();
        assert!(of > 0, "{target}: {sql}");
    }
    page
}

// Property (`web::analytics_pages_from_documents`): the rows of each page are the items of the document that it names, in
// its order; a share of too few answers, a relay that nobody audited and a relay that states a limit say so in place of a
// number; and with `relay` the page has the months of that relay. Source of truth: the documents over the same socket,
// docs/spec/web.md#stats, "The pages".
#[tokio::test]
async fn analytics_pages_from_documents() {
    let db = filled().await;
    let addr = open_keeping(&db).await;

    // the time between the arrivals: a chart for each band
    let target = "/stats/arrival-spread";
    let spread = has_the_form(&db, addr, "arrival_spread", target).await;
    let doc = document(addr, &spread, 0).await;
    let last: Vec<&Value> = items(&doc)
        .iter()
        .filter(|item| item["month"] == "2026-11")
        .collect();
    // the chart has a row for each number of relays, with the same times as its numbers
    let bands = rows(&spread, "nums-spread");
    assert_eq!(bands.len(), 6);
    assert_eq!(
        bands.iter().map(|row| &*row[0]).collect::<Vec<_>>(),
        [
            "2 relays",
            "3 to 4 relays",
            "5 to 9 relays",
            "10 to 19 relays",
            "20 to 49 relays",
            "50 or more relays"
        ]
    );
    for (row, item) in bands.iter().zip(&last) {
        assert_eq!(row[1], count(&item["events"]));
        let under = item["p50_ms"]["to_ms"].as_u64().unwrap();
        if under < 1_000 {
            assert_eq!(row[2], format!("under {under} ms"));
        }
    }
    let text = words(&spread);
    assert!(text.contains("Live arrivals at this host only"), "{text}");
    let months = rows(&spread, "months");
    let wanted: Vec<&str> = months.last().unwrap()[1..].iter().map(|c| &**c).collect();
    let halves: Vec<&str> = bands.iter().map(|row| &*row[2]).collect();
    assert_eq!((months.len(), wanted), (11, halves));
    has_the_form(
        &db,
        addr,
        "arrival_spread",
        "/stats/arrival-spread?kinds=7&since=2026-08",
    )
    .await;

    // the answers to the spot checks, by relay
    let target = "/stats/spot-checks";
    let checks = has_the_form(&db, addr, "spot_checks", target).await;
    let doc = document(addr, &checks, 0).await;
    let seen = rows(&checks, "relays");
    assert_eq!(seen.len(), items(&doc).len());
    for (row, item) in seen.iter().zip(items(&doc)) {
        let relay = item["relay"].as_str().unwrap();
        assert_eq!(row[0], relay);
        let of = |claim: &str, share_at: &str| {
            let counts = &item[claim];
            let answers =
                counts["served"].as_u64().unwrap() + counts["not_served"].as_u64().unwrap();
            match &counts[share_at] {
                Value::Null if answers == 0 => "no answer".to_owned(),
                Value::Null => format!("fewer than 20 answers{answers} answers"),
                n => format!("{}of {} answers", share(n), thousands(answers)),
            }
        };
        let glued = |cell: &str| cell.replace(' ', "");
        let listed = of("announced", "not_served_share");
        assert_eq!(glued(&row[1]), glued(&listed), "{relay}");
        assert_eq!(row[2], count(&item["announced"]["not_checkable"]));
        let absent = of("claimed_absent", "served_share");
        assert_eq!(glued(&row[3]), glued(&absent), "{relay}");
        assert_eq!(row[4], count(&item["claimed_absent"]["not_checkable"]));
    }
    assert!(
        seen.iter()
            .any(|row| row[1].contains("fewer than 20 answers"))
    );
    assert!(seen.iter().any(|row| row[3] == "no answer"));
    for sort in ["served_share", "relay"] {
        let target = format!("{target}?sort={sort}");
        let page = has_the_form(&db, addr, "spot_checks", &target).await;
        let doc = document(addr, &page, 0).await;
        let wanted: Vec<&str> = items(&doc)
            .iter()
            .map(|item| item["relay"].as_str().unwrap())
            .collect();
        let seen = rows(&page, "relays");
        let seen: Vec<&str> = seen.iter().map(|row| &*row[0]).collect();
        assert_eq!(seen, wanted, "{target}");
    }
    let one = "/stats/spot-checks?relay=wss%3A%2F%2Fr1.example";
    let one = has_the_form(&db, addr, "spot_checks", one).await;
    let doc = document(addr, &one, 0).await;
    let months = rows(&one, "months");
    // the months are counted from the running one, which has no answer yet
    assert_eq!((months.len(), items(&doc).len()), (11, 11));
    assert_eq!(months.last().unwrap()[0], "2026-11");
    assert!(
        words(&one)
            .contains("in November 2026: the relay had listed the id, and did not give the event")
    );

    // what the relays did with the deletion requests
    let target = "/stats/deletion-compliance";
    let told = has_the_form(&db, addr, "deletion_compliance", target).await;
    let doc = document(addr, &told, 0).await;
    let seen = rows(&told, "relays");
    assert_eq!(seen.len(), 20);
    for (row, item) in seen.iter().zip(items(&doc)) {
        let relay = item["relay"].as_str().unwrap();
        assert_eq!(row[0], relay);
        assert_eq!(row[1], count(&item["told"]));
        assert_eq!(row[5], count(&item["unknown"]));
        let is_known = relay != "wss://r4.example";
        for (cell, field) in [(&row[3], "still_announced"), (&row[4], "removed")] {
            let wanted = if is_known {
                count(&item[field])
            } else {
                "not asked again yet".to_owned()
            };
            assert_eq!(*cell, wanted, "{relay}: {field}");
        }
    }
    // the relay that was told the most is first
    assert_eq!(seen[0][0], "wss://r1.example");
    // each relay has one line of what it did, with the numbers of its row, and the key names the parts
    let drawn = drawings(&told, "relays");
    assert_eq!(drawn.len(), seen.len());
    for (line, item) in drawn.iter().zip(items(&doc)) {
        let parts = [
            ("still served", "still_served"),
            ("still announced", "still_announced"),
            ("removed", "removed"),
            ("not known", "unknown"),
        ];
        let parts = parts.map(|(name, of)| (name, item[of].as_u64().unwrap_or(0)));
        let wanted = parts.iter().filter(|(_, n)| *n > 0);
        let wanted: Vec<String> = wanted
            .map(|(name, n)| format!("{name} {}", thousands(*n)))
            .collect();
        let titles: Vec<&str> = line.iter().filter_map(|t| t.get("title")).collect();
        assert_eq!(titles, wanted, "{item}");
    }
    let key = within(&told, "relays");
    for name in ["still served", "still announced", "removed", "not known"] {
        assert!(key.iter().any(|t| t.text == name), "{name}");
    }
    let one = "/stats/deletion-compliance?relay=wss%3A%2F%2Fr2.example&kinds=1,7";
    let one = has_the_form(&db, addr, "deletion_compliance", one).await;
    assert_eq!(rows(&one, "months").len(), 22);
    let unknown = "/stats/deletion-compliance?relay=wss%3A%2F%2Fr4.example";
    let unknown = page(addr, unknown).await;
    let text = words(&unknown);
    assert!(
        text.contains("nothing looked at any of the 8,960 notes of November 2026"),
        "{text}"
    );

    // the events that no audited holder has, by month
    let target = "/stats/no-holder-left";
    let left = has_the_form(&db, addr, "no_holder_left", target).await;
    let doc = document(addr, &left, 0).await;
    let seen = rows(&left, "nums-over-time");
    assert_eq!((seen.len(), items(&doc).len()), (12, 11));
    for (row, item) in seen.iter().zip(items(&doc)) {
        let wanted = ["none_left", "events", "caused", "not_audited"].map(|of| count(&item[of]));
        assert_eq!(row[0], item["month"].as_str().unwrap());
        assert_eq!(row[1..5], wanted);
    }
    let text = words(&left);
    for wanted in [
        "1,200 notes of November 2026 that no audited holder still has",
        "Relays outside this installation may still hold these events",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    let unknown = "/stats/no-holder-left?kinds=6";
    let unknown = has_the_form(&db, addr, "no_holder_left", unknown).await;
    let seen = rows(&unknown, "nums-over-time");
    // eleven months with one reason are one row
    assert_eq!(seen[0], ["2026-01 to 2026-11", "not asked again yet"]);
    let kinds = rows(&unknown, "kinds");
    let six = kinds
        .iter()
        .find(|row| row[0].starts_with("kind 6 "))
        .unwrap();
    assert_eq!(
        six[2..4],
        ["not asked again yet", "not asked again yet"],
        "{six:?}"
    );
    has_the_form(
        &db,
        addr,
        "no_holder_left",
        "/stats/no-holder-left?kinds=1,7&since=all",
    )
    .await;

    // the expected events, and the authors whose events are missing: the other causes stand before every number
    let target = "/stats/selective-absence";
    let absence = has_the_form(&db, addr, "selective_absence", target).await;
    let doc = document(addr, &absence, 0).await;
    let seen = rows(&absence, "relays");
    assert_eq!(seen.len(), items(&doc).len());
    for (row, item) in seen.iter().zip(items(&doc)) {
        assert_eq!(row[0], item["relay"].as_str().unwrap());
        assert_eq!(
            row[1..4],
            [
                count(&item["expected"]),
                share(&item["missing_share"]),
                count(&item["refused_or_never"])
            ]
        );
        let is_audited = item["audited"] != 0;
        assert_eq!(row[4] == "not asked again yet", !is_audited, "{row:?}");
    }
    let main = words(within(&absence, "main"));
    let causes = main
        .find("An event can be missing for other causes")
        .unwrap();
    assert!(
        causes < main.find("Each relay, November 2026").unwrap(),
        "{main}"
    );
    let authors = rows(&absence, "authors");
    assert_eq!(authors.len(), 20);
    assert!(authors[0][4].contains("39 of 40"), "{:?}", authors[0]);

    // how much of the time a relay was reachable, and how fast it answered: two measures
    let target = "/stats/relay-reach";
    let reach = has_the_form(&db, addr, "relay_reach", target).await;
    let doc = document(addr, &reach, 0).await;
    let seen = rows(&reach, "relays");
    assert_eq!(seen.len(), items(&doc).len());
    for (row, item) in seen.iter().zip(items(&doc)) {
        assert_eq!(row[0], item["relay"].as_str().unwrap());
        let wanted = match &item["reachable_share"] {
            Value::Null => "not measured".to_owned(),
            n => share(n),
        };
        assert_eq!(row[2], wanted, "{row:?}");
        assert_eq!(row[6], count(&item["checks"]));
    }
    let text = words(&reach);
    for wanted in ["Open, median", "Read, median", "the 30 ended days to"] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    has_the_form(
        &db,
        addr,
        "relay_reach",
        "/stats/relay-reach?days=90&network=clearnet",
    )
    .await;
}

// Property (`web::relays_of_each_day`): the page of the census has the relays of each day of its document, with those of the
// other scope beside the answer; a day with no census is a gap and no 0; by one fact it has the values of the last day in
// the order of the document, each with the relays of which the fact is known, and the relays of the first day; more values
// than the document has room for have the table alone, whole up to its rows; and a text of a stranger does nothing. Source
// of truth: the documents over the same socket, docs/spec/web.md#stats.
#[tokio::test]
async fn relays_of_each_day() {
    let db = filled().await;
    let addr = open_keeping(&db).await;
    let target = "/stats/relay-census";
    let every = has_the_form(&db, addr, "relay_census", target).await;
    let doc = document(addr, &every, 0).await;
    let days = rows(&every, "nums-over-time");
    // the 30 days, of which one has no census
    assert_eq!((days.len(), items(&doc).len()), (30, 29));
    for item in items(&doc) {
        let row = days.iter().find(|row| row[0] == item["day"]).unwrap();
        let wanted = ["relays", "addresses", "addresses_cdn"].map(|of| count(&item[of]));
        assert_eq!(row[1..4], wanted, "{row:?}");
    }
    let gap = days.iter().find(|row| row[0] == "2026-12-08").unwrap();
    assert_eq!(gap[1], "not measured here");
    let text = words(&every);
    for wanted in [
        "1,200 relays answered a check on 9 December 2026",
        "2,000 were known at the end of that day",
        "900 addresses outside a CDN",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    let one = "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) \
               SELECT toDate('2025-10-01'), arrayJoin(['answered', 'known']), 'all', '', 1, 1, 1, 0";
    ch(&db, one).await;
    let one = page(
        addr,
        "/stats/relay-census?since=2025-10-01&until=2025-10-01",
    )
    .await;
    let says = words(within(&one, "main"));
    assert!(
        says.contains("1 was known at the end of that day"),
        "{says}"
    );
    let known = has_the_form(
        &db,
        addr,
        "relay_census",
        "/stats/relay-census?scope=known&since=2026-10",
    )
    .await;
    let text = words(&known);
    assert!(
        text.contains("2,000 relays known at the end of 9 December 2026"),
        "{text}"
    );

    // by one fact: a line for the four largest, and a row for each value of the last day
    let target = "/stats/relay-census?by=software";
    let by = has_the_form(&db, addr, "relay_census", target).await;
    let doc = document(addr, &by, 0).await;
    let on = |day: &str| {
        let own = items(&doc).iter().filter(|item| item["day"] == day);
        own.cloned().collect::<Vec<Value>>()
    };
    let first = items(&doc)[0]["day"].as_str().unwrap();
    let seen = rows(&by, "values");
    assert_eq!((seen.len(), on("2026-12-09").len()), (5, 5));
    for (row, item) in seen.iter().zip(&on("2026-12-09")) {
        let start = on(first)
            .into_iter()
            .find(|then| then["value"] == item["value"]);
        let start = start.map_or_else(|| "0".to_owned(), |then| count(&then["relays"]));
        let wanted = [
            item["value"].as_str().unwrap().to_owned(),
            count(&item["relays"]),
            count(&item["counted"]),
            share(&item["share"]),
            count(&item["addresses"]),
            count(&item["addresses_cdn"]),
            start,
        ];
        assert_eq!(*row, wanted);
    }
    bars_are_shares(&by, "values", &on("2026-12-09"));
    assert!(
        by.iter()
            .all(|tag| tag.name != "script" || !tag.text.contains("alert"))
    );
    let text = words(&by);
    for wanted in [
        "640 relays on 9 December 2026: stated software strfry",
        "64.0 % of the 1,000 relays of which it is known",
        "The lines are the four values with the most relays on the last day.",
        "One relay can have several values of a fact, or none.",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    let lines = rows(&by, "nums-over-time");
    let last: Vec<&str> = lines.last().unwrap()[1..].iter().map(|c| &**c).collect();
    assert_eq!(
        last[..8],
        [
            "640", "1,000", "520", "1,000", "410", "1,000", "405", "1,000"
        ]
    );

    // more values than the document has rows
    let target = "/stats/relay-census?by=version";
    let many = has_the_form(&db, addr, "relay_census", target).await;
    let doc = document(addr, &many, 1).await;
    let seen = rows(&many, "values");
    // values of 480 bytes: each is cut, so the page has its fifty rows
    assert_eq!((seen.len(), items(&doc).len()), (50, 100));
    for (row, item) in seen.iter().zip(items(&doc)) {
        assert_eq!(item["day"], "2026-12-09");
        assert_eq!(row[1], count(&item["relays"]));
    }
    let text = words(&many);
    for wanted in [
        "too many values for a chart",
        "Not every row has its room here: those with the most relays come first.",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    assert!(
        !many
            .iter()
            .any(|tag| tag.get("id") == Some("nums-over-time"))
    );

    // the page has no list of the days that a next page could go on with: the file has one
    let text = words(within(&many, "main"));
    assert!(!text.contains("The rest of it"), "{text}");
    let text = words(within(&many, "cite"));
    assert!(text.contains("the first 500 rows; the next page"), "{text}");

    // the last day of a request is one of the census, and says when nothing measured the fact on it, which is not "none",
    // and when no relay had a value
    for (until, day, wanted) in [
        (
            "2026-12-08",
            "2026-12-07",
            "not measured here on 7 December 2026: stated version",
        ),
        (
            "2026-12-06",
            "2026-12-06",
            "none of the relays has a value on 6 December 2026: stated version",
        ),
    ] {
        let target = format!("/stats/relay-census?by=version&until={until}");
        let silent = page(addr, &target).await;
        let text = words(within(&silent, "main"));
        assert!(text.contains(wanted), "{wanted}: {text}");
        let of_day = format!("/v1/stats/relay-census?by=version&since={day}&until={day}");
        let of_day = asked(addr, &of_day, OPS).await.ok();
        assert_eq!(of_day["items"].is_null(), wanted.starts_with("not"));
        // the document has the values of another day
        assert!(!items(&document(addr, &silent, 0).await).is_empty());
        for never in [
            "None has",
            "No relay has a known",
            "too many values",
            "The rest of it",
        ] {
            assert!(!text.contains(never), "{never}: {text}");
        }
    }

    // a day with no census is no day of the past that "is not over", and a relay has no date
    for (by, wanted) in [
        ("all", "The census has no number on 8 December 2026."),
        ("software", "None has one on 8 December 2026."),
    ] {
        let target = format!("/stats/relay-census?since=2026-12-08&until=2026-12-08&by={by}");
        let text = words(within(&page(addr, &target).await, "main"));
        assert!(text.contains(wanted), "{wanted}: {text}");
        for never in ["None has a date", "no day or month that is over"] {
            assert!(!text.contains(never), "{never}: {text}");
        }
    }

    // a row with no value has its words
    let operators = page(addr, "/stats/relay-census?by=operator").await;
    let seen = rows(&operators, "values");
    assert_eq!(seen[0][..2], ["keys that one relay each states", "30"]);
    // the other one is a key, and leads to the page of its holder; the answer is of it
    let text = words(&operators);
    let wanted = "12 relays on 9 December 2026: stated operator npub1";
    assert!(text.contains(wanted), "{text}");
    let href = links(within(&operators, "values"))[0];
    assert!(href.starts_with("/authors/npub1"), "{href}");
    let (head, tail) = (&href[9..26], &href[href.len() - 7..]);
    assert_eq!(seen[1][..2], [&*format!("{head}…{tail}"), "12"]);

    // a long text of a stranger has its start and its end in the answer, in the key and in the table
    let long = page(addr, "/stats/relay-census?by=tls_issuer&since=2026-11").await;
    let cut = &rows(&long, "values")[0][0];
    assert!(
        cut.starts_with("\\u{202e}") && cut.contains('…') && cut.ends_with("1000"),
        "{cut}"
    );
    assert!(cut.chars().count() <= 65, "{cut}");
    let answer = long.iter().find(|tag| tag.get("class") == Some("ans-w"));
    assert!(answer.unwrap().text.chars().count() < 120, "{answer:?}");
    let keys = long.iter().filter(|tag| tag.get("class") == Some("kp"));
    let longest = keys.map(|tag| tag.text.chars().count()).max();
    assert!(longest.unwrap() < 60, "{longest:?}");

    // a fact that nothing measured is no list with no value
    let write = words(&page(addr, "/stats/relay-census?by=write").await);
    assert!(
        write.contains("The relays of each day are not tested."),
        "{write}"
    );
}

// Property (`web::events_of_one_group`): the page of the groups has the events of each month that were seen on one host
// only, with those on one relay and those of which the host is not known; the seven properties of the month, one of which
// the census knew of no relay, which is no 0; with `by` the groups of that property in the order of the document; and it
// says where the events were seen, never that no other relay has them. Source of truth: the documents over the same socket,
// docs/spec/web.md#stats.
#[tokio::test]
async fn events_of_one_group() {
    let db = filled().await;
    let addr = open_keeping(&db).await;
    let target = "/stats/one-group";
    let every = has_the_form(&db, addr, "one_group", target).await;
    let doc = document(addr, &every, 0).await;
    let of = |month: &str, by: &str| {
        let own = items(&doc).iter();
        own.filter(|item| item["month"] == month && (by.is_empty() || item["by"] == by))
            .cloned()
            .collect::<Vec<Value>>()
    };
    let months = rows(&every, "nums-over-time");
    // the month that runs has no number yet
    assert_eq!(months.len(), 12);
    for row in &months[..11] {
        let item = &of(&row[0], "host")[0];
        let wanted = [
            share(&item["share"]),
            count(&item["events"]),
            count(&item["of_events"]),
            count(&item["on_one_relay"]),
            count(&item["not_known"]),
        ];
        assert_eq!(
            row[1..6].concat().replace(' ', ""),
            wanted.concat().replace([' ', '%'], "")
        );
    }
    assert_eq!(months[11][1], "not counted yet");
    let not_known = "not measured here";
    let cells = |item: &Value| {
        let number = |n: &Value| {
            if n.is_null() {
                not_known.to_owned()
            } else {
                count(n)
            }
        };
        let part = &item["share"];
        let share = match part.as_f64() {
            None => not_known.to_owned(),
            Some(0.0) => "0 %".to_owned(),
            Some(_) => share(part),
        };
        [
            number(&item["events"]),
            share,
            number(&item["notes"]),
            count(&item["on_one_relay"]),
            count(&item["not_known"]),
        ]
    };
    let seen = rows(&every, "groups");
    let own = of("2026-11", "");
    assert_eq!((seen.len(), own.len()), (7, 7));
    for (row, item) in seen.iter().zip(&own) {
        assert_eq!(row[1..6], cells(item), "{row:?}");
    }
    bars_are_shares(&every, "groups", &own);
    // the census knew the AS of no relay, and operators, but none of them alone
    let silent = seen.iter().filter(|row| row[1] == not_known).count();
    assert_eq!(
        silent,
        own.iter().filter(|item| item["events"].is_null()).count()
    );
    assert_eq!((silent, &*seen[2][1], &*seen[5][1]), (1, not_known, "0"));
    let text = words(&every);
    for wanted in [
        "45.0 k events of November 2026 seen on one host only",
        "4.5 % of the 1,000,000 events of the month that a relay had",
        "Seen on: a relay outside this installation can hold these events too",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }

    let target = "/stats/one-group?by=country&since=2026-08";
    let by = has_the_form(&db, addr, "one_group", target).await;
    // the line to cite is of a document that has the number of the page: that of the months, not that of the groups
    let months = document(addr, &by, 0).await;
    let of_month = |item: &&Value| item["month"] == "2026-11" && item["by"] == "country";
    assert!(
        items(&months).iter().any(|item| of_month(&item)),
        "{months}"
    );
    let fold = within(&by, "cite");
    let line = whole(
        fold,
        fold.iter().position(|tag| tag.name == "code").unwrap(),
    );
    assert!(line.ends_with(months["cite"].as_str().unwrap()), "{line}");
    let doc = document(addr, &by, 1).await;
    let seen = rows(&by, "groups");
    assert_eq!((seen.len(), items(&doc).len()), (3, 3));
    for (row, item) in seen.iter().zip(items(&doc)) {
        assert_eq!(row[0], item["name"].as_str().unwrap());
        assert_eq!(row[1..6], cells(item), "{row:?}");
    }
    assert_eq!(
        [&*seen[1][0], &*seen[2][0]],
        ["cdn:cloudflare", "wss://r3.example"]
    );
    assert!(links(within(&by, "groups")).contains(&"/relays/wss/r3.example"));
    let many = has_the_form(&db, addr, "one_group", "/stats/one-group?by=software").await;
    // a name that a stranger states takes the room of a short one, so the page has its fifty rows
    assert_eq!(rows(&many, "groups").len(), 50);
    let rest = "Not every row has its room here: those with the most events come first.";
    assert!(words(&many).contains(rest));
    // a software is a text also where it looks like the URL of a relay
    let seen = rows(&many, "groups");
    assert_eq!(
        [&*seen[0][0], &*seen[1][0]],
        ["wss://r3.example", "\\u{202e}live://x"]
    );
    let to = links(within(&many, "groups"));
    assert!(!to.iter().any(|href| href.starts_with("/relays")), "{to:?}");

    // a document of fewer rows than a month has would leave out the property of the chart
    let few = page(addr, "/stats/one-group?by=country&limit=3").await;
    let text = words(within(&few, "main"));
    assert!(!text.contains("no event seen"), "{text}");

    // a property that no relay had is said, and no list with no group
    let none = page(addr, "/stats/one-group?by=asn").await;
    for page in [&every, &by, &many, &none] {
        let main = words(within(page, "main")).to_lowercase();
        for never in ["no other relay", "lost", "unique"] {
            assert!(!main.contains(never), "{never}: {main}");
        }
    }
    let none = words(within(&none, "main"));
    let wanted =
        "the AS of no relay was known when the 1,000,000 events of November 2026 were counted";
    assert!(none.contains(wanted), "{none}");
    assert!(!none.contains("without its tags"), "{none}");
}

// Property: in a month with more kinds than one answer of a document has, the kind with the most events is the first row of
// "Each kind", whatever its number, and the document that the table links to has it first. Source of truth: the rows
// written here: 501 kinds with few events, and the kind 65,000 with the most.
#[tokio::test]
async fn the_largest_kind_is_first_among_many() {
    let db = a_year().await;
    fill(&db, 1, 3).await;
    let kinds = "(SELECT if(number = 501, 65000, 40000 + number) AS kind, if(number = 501, 9000000, 5) AS events FROM numbers(502))";
    for sql in [
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes) SELECT toDate('2026-11-04'), kind, {D}, events, 1 FROM {kinds}"
        ),
        format!(
            "INSERT INTO delay_first (month, kind, b, late, ins, n) SELECT 202611, kind, 3, 'no', {D}, events FROM {kinds}"
        ),
        format!(
            "INSERT INTO replication (month, kind, k, ins, delta) SELECT 202611, kind, 2, {D}, events FROM {kinds}"
        ),
        format!(
            "INSERT INTO no_holder_left (month, kind, events, not_audited, caused, none_left, as_of) \
             SELECT 202611, kind, events, 0, 0, 1, {D} FROM {kinds}"
        ),
    ] {
        ch(&db, &sql).await;
    }
    let addr = open(&db).await;
    for path in ["replication", "delay", "no-holder-left"] {
        let page = page(addr, &format!("/stats/{path}?month=2026-11")).await;
        let kinds = within(&page, "kinds");
        let seen = rows(&page, "kinds");
        assert!(seen[0][0].contains("65000"), "{path}: {:?}", seen[0]);
        assert_eq!(seen[0][1], "9,000,000", "{path}");
        assert!(
            words(kinds).contains("those with the most events come first"),
            "{path}"
        );
        let hrefs = links(kinds);
        let href = hrefs.iter().find(|href| href.starts_with("/v1/stats/"));
        let doc: Value = asked(addr, href.unwrap(), OPS).await.ok();
        assert_eq!(doc["items"][0]["kind"], 65_000, "{path}: {href:?}");
    }
}

// Property (`web::overlap_thresholds_in_url`): the form of the overlap has the two numbers of the groups of one content, a
// request with others forms the groups again and changes no pair, and the address holds them; the matrix has the relays
// with the most events and the shares of the document; a stored pair is there month by month, and a pair that is not in
// the stored set says so with the recipe. Source of truth: the documents over the same socket, docs/spec/web.md#stats.
#[tokio::test]
async fn overlap_thresholds_in_url() {
    let db = filled().await;
    let addr = open_keeping(&db).await;
    let start = has_the_form(&db, addr, "overlap", "/stats/overlap").await;
    let of = |page: &[Tag], name: &str| {
        let field = page.iter().find(|tag| tag.get("name") == Some(name));
        field.and_then(|tag| tag.get("value")).map(str::to_owned)
    };
    assert_eq!(of(&start, "group_containment").as_deref(), Some(""));
    let doc = document(addr, &start, 0).await;
    let pairs = rows(&start, "pairs");
    assert_eq!((pairs.len(), items(&doc).len()), (20, 20));
    for (row, item) in pairs.iter().zip(items(&doc)) {
        let wanted = [
            item["relay_a"].as_str().unwrap().to_owned(),
            item["relay_b"].as_str().unwrap().to_owned(),
            count(&item["shared"]),
            share(&item["a_in_b"]),
            share(&item["b_in_a"]),
            share(&item["jaccard"]),
        ];
        assert_eq!(row[..6], wanted);
    }
    assert_eq!(pairs[0][6], "one content");
    let groups = words(within(&start, "groups"));
    assert!(
        groups.contains("wss://r1.example, wss://r2.example"),
        "{groups}"
    );
    let text = words(&start);
    assert!(
        text.contains(
            "19 different contents on the 20 relays with the most events of November 2026"
        ),
        "{text}"
    );

    // the matrix: a row for each relay, the shares in whole percent
    let doc = document(addr, &start, 1).await;
    let numbers = rows(&start, "numbers");
    assert_eq!(numbers.len(), 20);
    assert_eq!(numbers[0][0], "1 r1.example", "{:?}", numbers[0]);
    let pair = items(&doc).iter().find(|item| {
        item["relay_a"] == "wss://r1.example" && item["relay_b"] == "wss://r3.example"
    });
    let wanted = (pair.unwrap()["a_in_b"].as_f64().unwrap() * 100.0).round();
    let third = numbers
        .iter()
        .position(|row| row[0].ends_with(" r3.example"));
    assert_eq!(numbers[0][2 + third.unwrap()], wanted.to_string());
    let ranked = words(within(&start, "one"));
    assert!(ranked.contains("r2.example"), "{ranked}");

    // other numbers in the form: other groups, the same pairs
    let wide = "/stats/overlap?group_containment=0.8&group_min_shared=1000";
    let wide = has_the_form(&db, addr, "overlap", wide).await;
    assert_eq!(of(&wide, "group_containment").as_deref(), Some("0.8"));
    assert_eq!(of(&wide, "group_min_shared").as_deref(), Some("1000"));
    let pairs_of = |page: &[Tag]| -> Vec<Vec<String>> {
        let rows = rows(page, "pairs");
        rows.into_iter().map(|row| row[..6].to_vec()).collect()
    };
    assert_eq!(pairs_of(&wide), pairs_of(&start));
    let others = words(within(&wide, "groups"));
    assert_ne!(others, groups);
    assert!(others.contains("80.0 % or more"), "{others}");
    let doc = document(addr, &wide, 0).await;
    let joined = doc["groups"]["months"][0]["joined"].as_array().unwrap();
    assert!(!joined.is_empty());
    for group in joined {
        // the page names twelve relays of a group
        let group = group.as_array().unwrap().iter().take(12);
        let group: Vec<&str> = group.map(|relay| relay.as_str().unwrap()).collect();
        assert!(others.contains(&group.join(", ")), "{group:?}: {others}");
    }
    let every = links(&wide);
    let mut months = every
        .iter()
        .filter(|href| href.starts_with("/stats/overlap?") && href.contains("month="));
    assert!(
        months.all(|href| href.contains("group_containment=0.8")),
        "{every:?}"
    );

    // one relay, and one pair month by month
    has_the_form(
        &db,
        addr,
        "overlap",
        "/stats/overlap?relay=wss%3A%2F%2Fr7.example",
    )
    .await;
    let pair = "/stats/overlap?relay_a=wss%3A%2F%2Fr1.example&relay_b=wss%3A%2F%2Fr3.example";
    let pair = has_the_form(&db, addr, "overlap", pair).await;
    let doc = document(addr, &pair, 0).await;
    let seen = rows(&pair, "nums-over-time");
    // the month that runs is counted after its end
    assert_eq!((seen.len(), items(&doc).len()), (12, 11));
    for (row, item) in seen.iter().zip(items(&doc)) {
        assert_eq!(row[0], item["month"].as_str().unwrap());
        for (cell, field) in [(&row[1], "a_in_b"), (&row[2], "b_in_a")] {
            let percent = item[field].as_f64().unwrap() * 100.0;
            let shown: f64 = cell.parse().unwrap();
            assert!((shown - percent).abs() < 0.05, "{field}: {row:?}");
        }
    }
    ch(
        &db,
        "ALTER TABLE overlap DELETE WHERE r1 = 19 OR r2 = 19 SETTINGS mutations_sync = 2",
    )
    .await;
    let out = "/stats/overlap?relay_a=wss%3A%2F%2Fr1.example&relay_b=wss%3A%2F%2Fr19.example";
    let out = words(&page(addr, out).await);
    assert!(
        out.contains("not among the 1,000 largest") && out.contains("SQL recipe 13"),
        "{out}"
    );

    // the relays of the pairs as a parameter: the parts of one relay have it no more, and no link asks for both
    let few = has_the_form(&db, addr, "overlap", "/stats/overlap?largest=3").await;
    assert_eq!(rows(&few, "pairs").len(), 3);
    let one = words(within(&few, "one"));
    assert!(
        one.contains("Where else the events of r1.example are"),
        "{one}"
    );
}

/// Takes away the rows of `table` that `what` names.
async fn without(db: &TempDb, table: &str, what: &str) {
    let sql = format!("ALTER TABLE {table} DELETE WHERE {what} SETTINGS mutations_sync = 2");
    ch(db, &sql).await;
}

/// Collect reads each relay but the one with the id 19.
const ACTIVE: &str = "INSERT INTO relay_state_log (relay, at, to_state, health) \
                      SELECT number, '2026-01-01 00:00:00', 'active', 'up' FROM numbers(1, 18)";

// Property: a relay with no row says so of itself, and not of every relay; a relay or a kind that is not collected now has
// the last month in which it has numbers; a relay of which nothing is known after the requests has no 0; and the kinds of a
// month begin with the one that has the most events, however many there are. Source of truth: the rows written here,
// docs/spec/web.md#states ("unknown is not zero") and #stats-page, part 2.
#[tokio::test]
async fn a_relay_with_no_row_says_it_of_itself() {
    let db = filled().await;
    ch(&db, ACTIVE).await;
    for (table, relays) in [
        ("overlap", "r1 = 7 OR r2 = 7"),
        ("id_checks", "relay = 7"),
        ("deletion_compliance", "relay = 7"),
        ("selective_absence", "relay = 7"),
        ("relay_reach", "relay = 7"),
        // the relay 19 is dormant
        ("overlap", "(r1 = 19 OR r2 = 19) AND month = 202611"),
        ("deletion_compliance", "kind = 7 AND month = 202611"),
    ] {
        without(&db, table, relays).await;
    }
    let check =
        format!("INSERT INTO id_checks VALUES (4, 202611, 'deleted_target', {D} - 9, 0, 1, 0)");
    ch(&db, &check).await;
    let more = format!(
        "INSERT INTO arrival_spread (month, kind, kb, b, ins, n) \
         SELECT 202611, 100 + number, band, 6, {D}, 2000000 + number FROM numbers(150) ARRAY JOIN [2, 3, 5, 10, 20, 50] AS band"
    );
    ch(&db, &more).await;
    let addr = open(&db).await;
    for (path, wanted) in [
        ("overlap", "The relay shares no event with another one"),
        ("spot-checks", "The relay was not asked again by an id"),
        (
            "deletion-compliance",
            "The relay held no note as the deletion request for it came",
        ),
        ("selective-absence", "No note was expected on the relay"),
        ("relay-reach", "The relay was not checked"),
    ] {
        let target = format!("/stats/{path}?relay=wss://r7.example");
        let text = words(&page(addr, &target).await);
        assert!(text.contains(wanted), "{target}: {text}");
    }
    let gone = words(&page(addr, "/stats/overlap?relay=wss://r19.example").await);
    assert!(
        gone.contains("The pairs that share the most events, October 2026"),
        "{gone}"
    );

    let told = page(addr, "/stats/deletion-compliance?relay=wss://r4.example").await;
    let last = rows(&told, "months").pop().unwrap();
    // every month of the relay has the same words, so they stand once above the table (docs/spec/web.md#said-once)
    assert_eq!(last[2..5], ["\u{2013}"; 3], "{last:?}");
    let once = "Still served, Still announced, Removed: not asked again yet";
    let text = words(within(&told, "months"));
    assert!(text.contains(once), "{text}");

    let spread = rows(&page(addr, "/stats/arrival-spread").await, "kinds");
    assert_eq!((spread.len(), &*spread[0][0]), (12, "kind 249"));

    let store = db.store_as(&db.reader().await).await;
    let of = |kind, level| (Selector::Kind(Kind(kind)), level);
    let skipped = [of(5, Level::Meta), of(7, Level::Skip)];
    let skipped = KindPolicy::new(&skipped, Level::Full).unwrap();
    let core = query_storing(&db, store, skipped).await;
    let pages = web::with_api(web::pages());
    let addr = start(private(&db, core).await, http::api(), pages).await;
    let text = words(&page(addr, "/stats/deletion-compliance?kinds=7").await);
    assert!(text.contains("Each relay, October 2026"), "{text}");
    // the requests have no tags: that says nothing of the relay, which the census checks
    let tab = page(addr, "/relays/wss/r7.example?view=collection").await;
    let text = words(within(&tab, "deletion-compliance"));
    assert!(text.contains("stored without its tags"), "{text}");
    assert!(!text.contains("no census round"), "{text}");
}

// Property: where the relays of the events were not recorded a page says so, and never that there is none, also of the
// months of one table alone. Source of truth: docs/spec/web.md#states, "Provenance off for the period" and "Provenance
// off, then on".
#[tokio::test]
async fn months_not_recorded_are_no_answer() {
    let db = filled().await;
    for sql in [
        "TRUNCATE TABLE config_log",
        "INSERT INTO config_log (at, provenance, levels, since) VALUES ('2025-12-01 00:00:00', 'off', '{\"default\":\"full\"}', 0)",
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT toDate('2026-01-15') + number * 30, 1, toUInt16(toDate('2026-01-16') + number * 30), 50, 1, 0 FROM numbers(11)",
        "INSERT INTO seen_day (ins, month, events) \
         SELECT toUInt16(toDate('2026-01-16') + number * 30), toStartOfMonth(toDate('2026-01-15') + number * 30), 50 \
         FROM numbers(11)",
    ] {
        ch(&db, sql).await;
    }
    let addr = open(&db).await;
    // a relay that collect does not read has no number of any month, and its months keep their word
    let one = page(addr, "/stats/deletion-compliance?relay=wss://r1.example").await;
    let text = words(within(&one, "main"));
    assert!(text.contains("are not collected."), "{text}");
    // the word that every month has stands once above the table
    assert!(text.contains("Told: not recorded"), "{text}");
    let seen = rows(&one, "months");
    assert!(
        !seen.is_empty() && seen.iter().all(|row| row[1] == "\u{2013}"),
        "{seen:?}"
    );

    ch(&db, ACTIVE).await;
    let addr = open(&db).await;
    for path in [
        "overlap",
        "arrival-spread",
        "deletion-compliance",
        "deletion-compliance?relay=wss://r1.example",
        "no-holder-left",
        "selective-absence",
        "one-group",
    ] {
        let page = page(addr, &format!("/stats/{path}")).await;
        let text = words(within(&page, "main"));
        assert!(text.contains("are not recorded"), "{path}: {text}");
        assert!(!text.contains("None has a date"), "{path}: {text}");
    }

    // on again since August: the months before have the word, and the later ones their numbers
    let on = "INSERT INTO config_log (at, provenance, levels, since) VALUES ('2026-08-01 00:00:00', 'all', '{\"default\":\"full\"}', 0)";
    ch(&db, on).await;
    let addr = open(&db).await;
    let months: Vec<String> = (1..=7).map(|month| format!("2026-{month:02}")).collect();
    for (path, table) in [
        ("arrival-spread", "months"),
        ("no-holder-left", "nums-over-time"),
        ("one-group", "nums-over-time"),
        ("deletion-compliance?relay=wss://r1.example", "months"),
        ("selective-absence?relay=wss://r1.example", "months"),
    ] {
        let page = page(addr, &format!("/stats/{path}")).await;
        let doc = document(addr, &page, 0).await;
        assert_eq!(doc["not_recorded"], json!(months), "{path}");
        let seen = rows(&page, table);
        let says_so =
            |row: &&Vec<String>| row[1..].iter().any(|cell| cell.contains("not recorded"));
        let (off, counted): (Vec<_>, Vec<_>) = seen.iter().partition(says_so);
        let off: Vec<&str> = off.iter().map(|row| &*row[0]).collect();
        // the table of a chart has the months side by side with one reason in one row
        match table {
            "months" => assert_eq!(off, months, "{path}: {seen:?}"),
            _ => assert_eq!(off, ["2026-01 to 2026-07"], "{path}: {seen:?}"),
        }
        assert!(!counted.is_empty(), "{path}: {seen:?}");
    }
}

// Property: a chart of one month a page says nothing of the months of the other pages, also where months between them are not
// recorded: these stand right before the month after them, and no month is "no event seen". Source of truth: every month of
// the rows written here has events; docs/spec/web.md#states, "Provenance off, then on".
#[tokio::test]
async fn a_page_of_a_chart_says_nothing_of_the_other_pages() {
    let db = filled().await;
    for sql in [
        "TRUNCATE TABLE config_log",
        "INSERT INTO config_log (at, provenance, levels, since) VALUES \
         ('2025-12-01 00:00:00', 'all', '{\"default\":\"full\"}', 0), \
         ('2026-03-01 00:00:00', 'off', '{\"default\":\"full\"}', 0), \
         ('2026-05-01 00:00:00', 'all', '{\"default\":\"full\"}', 0)",
        "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
         SELECT toDate('2026-01-15') + number * 30, 1, toUInt16(toDate('2026-01-16') + number * 30), 50, 1, 0 FROM numbers(11)",
        "INSERT INTO seen_day (ins, month, events) \
         SELECT toUInt16(toDate('2026-01-16') + number * 30), toStartOfMonth(toDate('2026-01-15') + number * 30), 50 \
         FROM numbers(11)",
    ] {
        ch(&db, sql).await;
    }
    let addr = open(&db).await;
    for path in [
        "/stats/no-holder-left",
        "/stats/one-group",
        "/stats/replication",
    ] {
        let mut target = format!("{path}?limit=1");
        for n in 1..=4 {
            let page = page(addr, &target).await;
            let doc = document(addr, &page, 0).await;
            let month = &items(&doc)[0]["month"];
            let text = words(within(&page, "main"));
            assert!(!text.contains("no event seen"), "{target}, {month}: {text}");
            let seen = rows(&page, "nums-over-time");
            let off = seen.iter().filter(|row| row[1] == "not recorded");
            let off: Vec<&str> = off.map(|row| &*row[0]).collect();
            let wanted: &[&str] = if n == 3 { &["2026-03 to 2026-04"] } else { &[] };
            assert_eq!(off, wanted, "{target}, {month}: {seen:?}");
            let next = doc["next"].as_str().unwrap();
            let next = links(&page).into_iter().find(|href| href.contains(next));
            target = next.unwrap().to_owned();
        }
    }
}

// Property: an answer says no more than was counted: only the first page of a list knows the relay that shares the most, a
// month of low coverage and one whose last count failed say so beside the number and in the chart, a share has the number
// that it is of, and a month that still runs has no change. Source of truth: the rows written here, and
// docs/spec/web.md#state-of-a-period.
#[tokio::test]
async fn an_answer_says_what_was_counted() {
    let db = filled().await;
    for table in ["no_holder_left", "overlap"] {
        without(&db, table, "month = 202609").await;
    }
    let failed = "INSERT INTO role_status (role, at, state, since, fields) VALUES ('maintain', now(), 'running', now(), \
                  '{\"failed\": [{\"table\": \"no_holder_left\", \"waits_for\": null, \"why\": \"memory\", \
                      \"months\": [\"2026-09\", \"2026-10\"], \"tries\": 3, \"reason\": \"there was not enough memory for it\", \
                      \"since_ms\": 1796785200000, \"tried_ms\": 1796792820000, \"next_ms\": 4076008200000}, \
                     {\"table\": \"overlap\", \"waits_for\": null, \"why\": \"memory\", \
                      \"months\": [\"2026-09\", \"2026-10\"], \"tries\": 3, \"reason\": \"there was not enough memory for it\", \
                      \"since_ms\": 1796785200000, \"tried_ms\": 1796792820000, \"next_ms\": 4076008200000}]}') \
                  ON CONFLICT (role) DO UPDATE SET fields = excluded.fields";
    db.postgres().batch_execute(failed).await.unwrap();
    let addr = open(&db).await;

    let most = "no other relay had more of them";
    let first = page(addr, "/stats/overlap?relay=wss://r7.example&limit=5").await;
    assert!(words(&first).contains(most), "{}", words(&first));
    let next = links(&first)
        .into_iter()
        .find(|href| href.contains("cursor="));
    let second = page(addr, next.unwrap()).await;
    assert_eq!(rows(&second, "pairs").len(), 5);
    assert!(!words(&second).contains(most), "{}", words(&second));

    for (target, line) in [
        ("/stats/no-holder-left", 1),
        (
            "/stats/overlap?relay_a=wss://r1.example&relay_b=wss://r3.example",
            1,
        ),
    ] {
        let page = page(addr, target).await;
        let table = rows(&page, "nums-over-time");
        let of = |month: &str| table.iter().find(|row| row[0] == month).unwrap();
        assert_eq!(of("2026-09")[line], "failed, tried again", "{table:?}");
        let mark = "its last count failed";
        assert!(of("2026-10").last().unwrap().contains(mark), "{table:?}");
        assert!(!of("2026-11").last().unwrap().contains(mark), "{table:?}");
    }

    let low = words(&page(addr, "/stats/one-group?month=2026-03").await);
    let says = "of March 2026 (low coverage) seen on one host only";
    assert!(low.contains(says), "{low}");
    let runs = words(&page(addr, "/stats/replication?month=2026-12").await);
    assert!(
        runs.contains("so far") && !runs.contains("November: "),
        "{runs}"
    );
    let checks = "/stats/spot-checks?relay=wss://r1.example";
    let page = page(addr, checks).await;
    let doc = document(addr, &page, 0).await;
    let last = items(&doc).last().unwrap();
    let counts = &last["announced"];
    let answers = counts["served"].as_u64().unwrap() + counts["not_served"].as_u64().unwrap();
    let says = format!("of {} answers in November 2026", thousands(answers));
    assert!(words(&page).contains(&says), "{says}: {}", words(&page));
}

// Property: a relay of which no event is known to be missing, and none was audited, has the words for that and no 0, in the
// list and on its own; and in the first week of an installation the page of the arrivals says when the first numbers come,
// not that the next count brings them. Source of truth: the rows written here, docs/spec/api.md#res-stats and
// docs/spec/statistics.md#arrival-spread.
#[tokio::test]
async fn what_is_not_known_is_no_zero() {
    let db = filled().await;
    without(&db, "selective_absence", "relay = 8 AND month = 202611").await;
    without(&db, "arrival_spread", "true").await;
    for sql in [
        format!(
            "INSERT INTO selective_absence (month, relay, kind, expected, refused_or_never, removed, audited, as_of) \
             VALUES (202611, 8, 1, 500, 0, 0, 0, {D})"
        ),
        "TRUNCATE TABLE config_log".to_owned(),
        format!(
            "INSERT INTO config_log (at, provenance, levels, since) \
             VALUES (toDateTime(toDate({D} - 1)), 'all', '{{\"default\":\"full\"}}', 0)"
        ),
    ] {
        ch(&db, &sql).await;
    }
    let addr = open(&db).await;
    let list = page(addr, "/stats/selective-absence").await;
    let of_list = rows(&list, "relays");
    let row = of_list.iter().find(|row| row[0] == "wss://r8.example");
    let not = "not asked again yet";
    assert_eq!(row.unwrap()[1..6], ["500", not, "—", not, "—"]);
    let doc = document(addr, &list, 0).await;
    let item = items(&doc)
        .iter()
        .find(|i| i["relay"] == "wss://r8.example");
    for field in [
        "missing_share",
        "refused_or_never",
        "removed",
        "authors_standing_out",
    ] {
        let item = item.unwrap();
        let said = (&item[field], &item["missing"][field]);
        assert_eq!(said, (&Value::Null, &json!("not_audited")), "{field}");
    }
    let one = "/stats/selective-absence?relay=wss://r8.example";
    let one = words(&page(addr, one).await);
    let says = "none of the 500 notes of November 2026 that were expected on the relay is known to be missing";
    assert!(one.contains(says), "{one}");
    assert!(!one.contains("was expected on the relay"), "{one}");
    let two = "not asked again yet it removed";
    assert!(one.contains(two) && !one.contains("it never gave"), "{one}");

    let spread = words(&page(addr, "/stats/arrival-spread").await);
    for wanted in [
        "No number yet: an event has 7 days to arrive on other relays",
        "The first ones are those of 2026-12-16",
    ] {
        assert!(spread.contains(wanted), "{wanted}: {spread}");
    }
    assert!(!spread.contains("not counted yet"), "{spread}");
}

// Property: while the last closed month waits for its count, a list of relays is of the month before it, also when the
// request has more rows than one page; and a month that the reader names stays the one of the page. Source of truth: the
// rows written here, docs/spec/web.md#stats-page, part 2.
#[tokio::test]
async fn a_month_that_waits_has_the_one_before_it() {
    let db = filled().await;
    for table in [
        "overlap",
        "id_checks",
        "deletion_compliance",
        "selective_absence",
    ] {
        let sql = "DELETE WHERE month >= 202611 SETTINGS mutations_sync = 2";
        ch(&db, &format!("ALTER TABLE {table} {sql}")).await;
    }
    let addr = open(&db).await;
    for (path, head) in [
        (
            "/stats/overlap",
            "The pairs that share the most events, October 2026",
        ),
        ("/stats/spot-checks", "Each relay, October 2026"),
        ("/stats/deletion-compliance", "Each relay, October 2026"),
        ("/stats/selective-absence", "Each relay, October 2026"),
    ] {
        let text = words(&page(addr, path).await);
        assert!(text.contains(head), "{path}: {text}");
        let named = words(&page(addr, &format!("{path}?month=2026-11")).await);
        assert!(
            !named.contains("Each relay,") && !named.contains("The pairs that"),
            "{named}"
        );
        assert!(named.contains("November 2026"), "{path}: {named}");
    }

    // of one relay too: where its months go on after the page, and on its own page
    let one = "/stats/deletion-compliance?relay=wss://r1.example&limit=2";
    let text = words(&page(addr, one).await);
    assert!(
        text.contains("of the 8,990 notes of October 2026"),
        "{text}"
    );
    let text = words(&page(addr, "/relays/wss/r1.example?view=collection").await);
    let head = "Events that the relay was expected to hold, October 2026";
    assert!(text.contains(head), "{text}");

    // and the last month that has a number, where more of them wait than are tried
    let sql = "DELETE WHERE month >= 202608 SETTINGS mutations_sync = 2";
    ch(&db, &format!("ALTER TABLE deletion_compliance {sql}")).await;
    let text = words(&page(addr, "/stats/deletion-compliance").await);
    assert!(text.contains("Each relay, July 2026"), "{text}");
}

// Property (`web::analytics_pages_from_documents`, the page of a relay; `stats_words_v08`): the three blocks of the tab
// Collection have the numbers of the documents that the tab names; and no page of these questions has a word that says more
// than was measured. Source of truth: the documents over the same socket.
#[tokio::test]
async fn stats_words_v08() {
    let db = filled().await;
    let addr = open(&db).await;
    let relay = page(addr, "/relays/wss/r1.example?view=collection").await;
    let named = documents(&relay);
    let doc_of = async |path: &str| {
        let of = named.iter().find(|of| of.starts_with(path));
        asked(addr, of.unwrap(), OPS).await.ok()
    };

    let doc = doc_of("/v1/stats/spot-checks").await;
    let seen = rows(&relay, "spot-checks");
    assert_eq!((seen.len(), items(&doc).len()), (11, 11));
    for (row, item) in seen.iter().zip(items(&doc)) {
        assert_eq!(row[0], item["month"].as_str().unwrap());
        assert!(row[1].starts_with(&share(&item["announced"]["not_served_share"])));
        assert!(row[3].starts_with(&share(&item["claimed_absent"]["served_share"])));
    }
    let doc = doc_of("/v1/stats/deletion-compliance").await;
    let seen = rows(&relay, "deletion-compliance");
    assert_eq!((seen.len(), items(&doc).len()), (11, 11));
    for (row, item) in seen.iter().zip(items(&doc)) {
        assert_eq!(row[0], item["month"].as_str().unwrap());
        let wanted = ["still_announced", "removed"].map(|of| count(&item[of]));
        assert_eq!((&row[1], &row[3..5]), (&count(&item["told"]), &wanted[..]));
        // the last cell of all has the line under the table after it
        assert!(row[5].starts_with(&count(&item["unknown"])), "{row:?}");
    }
    let doc = doc_of("/v1/stats/selective-absence").await;
    let block = within(&relay, "selective-absence");
    let text = words(block);
    // the kinds, then the author
    let seen = rows(&relay, "selective-absence");
    assert_eq!((seen.len(), items(&doc).len()), (7, 6));
    for (row, item) in seen.iter().zip(items(&doc)) {
        assert!(
            row[0].starts_with(&format!("kind {} ", item["kind"])),
            "{row:?}"
        );
        let wanted = [
            count(&item["expected"]),
            share(&item["missing_share"]),
            count(&item["refused_or_never"]),
        ];
        assert_eq!(row[1..4], wanted);
    }
    let causes = text
        .find("An event can be missing for other causes")
        .unwrap();
    assert!(causes < text.find(&*seen[0][1]).unwrap(), "{text}");

    let one = "relay=wss%3A%2F%2Fr1.example";
    for target in [
        "/stats/arrival-spread".to_owned(),
        "/stats/no-holder-left".to_owned(),
        "/stats/spot-checks".to_owned(),
        format!("/stats/spot-checks?{one}"),
        "/stats/deletion-compliance".to_owned(),
        format!("/stats/deletion-compliance?{one}"),
        "/stats/selective-absence".to_owned(),
        format!("/stats/selective-absence?{one}"),
        "/relays/wss/r1.example?view=collection".to_owned(),
    ] {
        let page = page(addr, &target).await;
        let main = words(within(&page, "main")).to_lowercase();
        for word in [
            "propagation",
            "censor",
            "evidence",
            "lost from nostr",
            "availability",
        ] {
            assert!(!main.contains(word), "{target}: {word}: {main}");
        }
    }
}

// Property (`web::relay_page_reach`): the page of a relay leads from its reachable share to the row of it, which has the
// measured, the unknown and the refused hours, both medians with the number of their values, and the network; the time that
// nothing judged is in no share. Source of truth: `/v1/stats/relay-reach` over the same socket.
#[tokio::test]
async fn relay_page_reach() {
    let db = filled().await;
    ch(&db, "TRUNCATE TABLE relay_reach").await;
    // one day of 24 hours: 12 with an answer, 4 with none, 6 that nothing judged, 2 of a refusal
    ch(
        &db,
        &format!(
            "INSERT INTO relay_reach (relay, day, reachable_s, unreachable_s, unknown_s, refused_s, checks, open_ms, read_ms) \
             VALUES (1, {D}, 43200, 14400, 21600, 7200, 6, [80, 90, 200], [120])"
        ),
    )
    .await;
    let addr = open(&db).await;
    let relay = page(addr, "/relays/wss/r1.example").await;
    let sheet = within(&relay, "sheet");
    let row = links(sheet)
        .into_iter()
        .find(|href| href.starts_with("/stats/relay-reach?relay="));
    let reach = page(addr, row.unwrap()).await;
    let seen = rows(&reach, "relays");
    let glued: Vec<String> = seen[0].iter().map(|cell| cell.replace(' ', "")).collect();
    let wanted = [
        "wss://r1.example",
        "clearnet",
        "75.0%",
        "16h",
        "6h",
        "2h",
        "6",
        "90msof3values",
        "120msof1value",
    ];
    assert_eq!(
        (seen.len(), &glued[..]),
        (1, &wanted.map(str::to_owned)[..])
    );
}

// Property (`web::analytics_as_of_field`): only the questions whose tables have an insert day take the day of the numbers,
// and at an earlier day their page has the numbers of that day; the page of a question that keeps only its last state has
// no such field, and says that. Source of truth: `per_insert_day` of the core, docs/spec/statistics.md#v08.
#[tokio::test]
async fn analytics_as_of_field() {
    let db = filled().await;
    // twenty more answers on the last insert day
    ch(
        &db,
        &format!("INSERT INTO id_checks VALUES (1, 202611, 'announced', {D} - 1, 0, 20, 0)"),
    )
    .await;
    let addr = open(&db).await;
    for (name, path) in [
        ("overlap", "/stats/overlap"),
        ("arrival_spread", "/stats/arrival-spread"),
        ("spot_checks", "/stats/spot-checks"),
        ("deletion_compliance", "/stats/deletion-compliance"),
        ("no_holder_left", "/stats/no-holder-left"),
        ("selective_absence", "/stats/selective-absence"),
    ] {
        let of = QUESTIONS.iter().find(|of| of.name == name).unwrap();
        let is_kept = of.built.unwrap().question.per_insert_day();
        let page = page(addr, path).await;
        let has_field = page.iter().any(|tag| tag.get("name") == Some("as_of"));
        assert_eq!(has_field, is_kept, "{path}");
        let words = words(&page);
        let is_last = words.contains("Only the last count is kept:");
        assert_eq!(is_last, !is_kept, "{path}: {words}");
    }
    let of_day = async |day: &str| {
        let target = format!("/stats/spot-checks?month=2026-11&as_of={day}");
        let page = page(addr, &target).await;
        let doc = document(addr, &page, 0).await;
        let at = rows(&page, "relays");
        let row = at.into_iter().find(|row| row[0] == "wss://r1.example");
        let item = items(&doc)
            .iter()
            .find(|item| item["relay"] == "wss://r1.example");
        let answers = item.map(|item| {
            item["announced"]["served"].as_u64().unwrap()
                + item["announced"]["not_served"].as_u64().unwrap()
        });
        (row, answers)
    };
    let (row, answers) = of_day("2026-12-09").await;
    assert_eq!(answers, Some(141));
    assert!(row.unwrap()[1].contains("of 141 answers"));
    let (row, answers) = of_day("2026-12-08").await;
    assert_eq!(answers, Some(20));
    assert!(row.unwrap()[1].contains("of 20 answers"));
}

// Property (`web::a_long_time_ends_at_the_newest_month`): a request of more months than one page of its document has shows
// the newest ones, also in the documents that the page links, and "Earlier ones" leads through the others down to the first
// one, each month once. Source of truth: the hundred months written here, docs/spec/web.md#stats-page.
#[tokio::test]
async fn a_long_time_ends_at_the_newest_month() {
    let db = a_year().await;
    fill(&db, 100, 5).await;
    let first = "addMonths(toDate('2026-11-01'), -toInt32(number))";
    let kinds = "FROM numbers(100) ARRAY JOIN [1, 3, 6, 7, 10002, 30023] AS kind";
    for table in ["author_volume_month", "replication", "delay_first"] {
        ch(&db, &format!("TRUNCATE TABLE {table}")).await;
    }
    for sql in [
        format!(
            "INSERT INTO author_volume_month (month, scope, kind, label, b, authors, events, in_no_other, top, as_of) \
             SELECT {first}, 'kind', kind, '', 0, 900, 15000, 90, arrayMap(i -> 40, range(200)), {D} {kinds}"
        ),
        format!(
            "INSERT INTO replication (month, kind, k, ins, delta) \
             SELECT toYYYYMM({first}), kind, 2, {D}, 3000 {kinds}"
        ),
        format!(
            "INSERT INTO delay_first (month, kind, b, late, ins, n) \
             SELECT toYYYYMM({first}), kind, 3, 'no', {first}, 4000 {kinds}"
        ),
        // a delay is of the events of a month, and the year has fourteen months of them
        format!(
            "INSERT INTO kind_day (day, kind, ins, n, bytes, readded) \
             SELECT {first}, kind, {D}, 5000, 5000, 0 {kinds}"
        ),
        // seven hundred days that end with the day of the numbers
        format!(
            "INSERT INTO active_authors (period, start, n, as_of) \
             SELECT 'day', toDate({D} - 400 - number), 5000, {D} FROM numbers(300)"
        ),
        format!(
            "INSERT INTO relay_census_day (day, scope, dim, value, relays, counted, addresses, addresses_cdn) \
             SELECT toDate({D} - 400 - number), 'answered', 'all', '', 700, 700, 600, 40 FROM numbers(300)"
        ),
    ] {
        ch(
            &db,
            &format!("{sql} SETTINGS max_partitions_per_insert_block = 0"),
        )
        .await;
    }
    let addr = open(&db).await;
    let written: Vec<String> = (0..100)
        .map(|n| 2018 * 12 + 7 + n)
        .map(|n| format!("{}-{:02}", n / 12, n % 12 + 1))
        .collect();
    let six = "kinds=1,3,6,7,10002,30023";
    // under a chart stands a table of its newest months, and a list of the months is one itself
    let walks = [
        (format!("/stats/author-volume?{six}"), "nums-over-time"),
        (format!("/stats/replication?{six}"), "nums-over-time"),
        (format!("/stats/no-holder-left?{six}"), "nums-over-time"),
        ("/stats/one-group?by=host".to_owned(), "nums-over-time"),
        (format!("/stats/delay?{six}"), "months"),
        ("/stats/arrival-spread?kinds=1".to_owned(), "months"),
        (
            format!("/stats/deletion-compliance?relay=wss://r1.example&{six}"),
            "months",
        ),
        (
            format!("/stats/selective-absence?relay=wss://r1.example&{six}"),
            "months",
        ),
    ];
    let walk = |(target, id): (String, &'static str)| {
        let written = &written;
        async move {
            let mut at = format!("{target}&since=2018-08");
            let mut found: Vec<String> = Vec::new();
            for part in 0.. {
                let of = page(addr, &at).await;
                // the document that the page links has what the page shows
                let doc = document(addr, &of, 0).await;
                assert_eq!(doc["next"], Value::Null, "{at}");
                let months = items(&doc)
                    .iter()
                    .map(|item| item["month"].as_str().unwrap());
                let mut months: Vec<String> = months.map(str::to_owned).collect();
                months.dedup();
                // the month that still runs has a number in some of them
                months.retain(|month| month != "2026-12");
                let has_number = |row: &&Vec<String>| {
                    let mut cells = row[1..].iter();
                    !row[0].starts_with("2026-12")
                        && cells.any(|cell| cell.contains(char::is_numeric))
                };
                let table = rows(&of, id);
                let last = table.iter().rfind(has_number).unwrap();
                assert_eq!(last[0].get(..7), months.last().map(|m| &**m), "{at}");
                if part == 0 {
                    assert_eq!(months.last().unwrap(), "2026-11", "{target}");
                    assert!(months.len() < 100, "{target}: not one page more");
                    let text = words(&of);
                    assert!(
                        text.contains("Earlier ones, from August 2018 on"),
                        "{target}: {text}"
                    );
                    // the list of the authors has room for some months alone: the newest ones, the newest first
                    if target.contains("absence") {
                        let authors = rows(&of, "authors");
                        let months = [&*authors[0][2], &*authors[1][2]];
                        assert_eq!(months, ["2026-11", "2026-10"]);
                    }
                }
                months.append(&mut found);
                found = months;
                let earlier = of.iter().find(|tag| tag.text.contains("Earlier ones"));
                match earlier.and_then(|link| link.get("href")) {
                    Some(href) => at = href.replace("&amp;", "&"),
                    None => break,
                }
            }
            assert_eq!(&found, written, "{target}");
        }
    };
    stream::iter(walks).for_each_concurrent(AT_ONCE, walk).await;
    for target in ["/stats/authors?", "/stats/relay-census?"] {
        let of = page(addr, &format!("{target}since=2020-01")).await;
        let days = rows(&of, "nums-over-time");
        assert_eq!(days.last().unwrap()[0], "2026-12-09", "{target}");
        // the table has the newest of the days that the chart draws, one of which can have no number
        assert_eq!(days.len(), 24, "{target}");
        assert!(
            items(&document(addr, &of, 0).await).len() >= 399,
            "{target}"
        );
        let text = words(&of);
        assert!(
            text.contains("back 400 days at most. Earlier ones, from 9 January 2025 on"),
            "{target}: {text}"
        );
    }
}
