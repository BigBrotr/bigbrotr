//! The coverage of the history (docs/spec/web.md#coverage), over a socket.

use bigbrotr_core::time::created_month;
use bigbrotr_serve::{http, web};

use crate::chart::{marks, seen_at};
use crate::common::{OPS, app, asked, start};
use crate::markup::{Tag, said, tags, within};
use crate::recorded::world;
use crate::world::{R, ch, pg, registry};

/// The words of the cells of each row of the table in `block`.
fn rows(page: &[Tag], block: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<Tag>> = Vec::new();
    for tag in within(page, block) {
        match tag.name.as_str() {
            "tr" => rows.push(Vec::new()),
            _ => rows
                .last_mut()
                .into_iter()
                .for_each(|row| row.push(tag.clone())),
        }
    }
    let cells = |row: &Vec<Tag>| -> Vec<String> {
        let row = row.split(|tag| tag.name == "/tr").next().unwrap();
        let cells = row.split(|tag| tag.name == "/td");
        let words = cells.map(|cell| said(cell).trim().to_owned());
        words.filter(|words| !words.is_empty()).collect()
    };
    // the first row is the head
    rows.iter().skip(1).map(cells).collect()
}

// Property (`web::coverage_parts_add_up`): each month of the page has the five parts of the document, which add up to
// its collected relays, in the numbers and under a pointer on the chart; each relay of the document has one row in the same
// order. Source of truth: the two documents of `/v1/coverage`.
#[tokio::test]
async fn coverage_parts_add_up() {
    let db = world().await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let page = asked(addr, "/coverage", OPS).await;
    assert_eq!(page.status, 200, "{}", page.text());
    let page = tags(page.text());

    let months = asked(addr, "/v1/coverage?by=month&limit=12", OPS)
        .await
        .ok();
    let items = months["items"].as_array().unwrap();
    assert!(!items.is_empty(), "{months}");
    let shown = rows(&page, "nums-months");
    assert_eq!(shown.len(), items.len());
    let chart = crate::chart::under_a_pointer(within(&page, "months"));
    // the oldest month first, in the wide drawing and then in the narrow one
    assert_eq!(chart.len(), 2 * items.len());
    let chart = chart[..items.len()].iter().rev();
    for ((item, cells), tip) in items.iter().zip(&shown).zip(chart) {
        let number = |field: &str| item[field].as_u64().unwrap();
        let parts = [
            "relays_covered",
            "partial",
            "refused",
            "paused",
            "not_asked",
        ]
        .map(number);
        assert_eq!(parts.iter().sum::<u64>(), number("relays_collected"));
        assert_eq!(
            cells[0].replace(" so far", "").replace(" low coverage", ""),
            item["month"].as_str().unwrap()
        );
        let wanted: Vec<String> = [number("relays_collected")]
            .iter()
            .chain(&parts)
            .map(u64::to_string)
            .collect();
        assert_eq!(cells[1..7], wanted, "{item}");
        let names = ["Covered", "Partly", "Refused", "Paused", "Not asked"];
        for (name, n) in names.into_iter().zip(parts) {
            let said = tip.to_lowercase();
            let wanted = format!(" · {} · {n}", name.to_lowercase());
            assert!(said.contains(&wanted), "{wanted}: {tip}");
        }
    }

    // the line under the chart names closed months alone, and the numbers end on 9 December
    let low = said(within(&page, "months"));
    let low = low.rsplit("Low coverage").next().unwrap();
    assert!(
        low.contains("November 2026") && !low.contains("December 2026"),
        "{low}"
    );

    let relays = asked(addr, "/v1/coverage", OPS).await.ok();
    let items = relays["items"].as_array().unwrap();
    assert!(!items.is_empty(), "{relays}");
    let shown = rows(&page, "relays");
    assert_eq!(shown.len(), items.len());
    for (item, cells) in items.iter().zip(&shown) {
        assert_eq!(cells[0], item["relay"].as_str().unwrap());
    }

    // one filter is one link away, and the parameters are those of the document; what a session is of stands closed until
    // the request has it
    let links: Vec<&str> = within(&page, "relays")
        .iter()
        .filter_map(|t| t.get("href"))
        .collect();
    assert!(links.contains(&"/coverage?method=neg"), "{links:?}");
    let more = |page: &[Tag]| {
        let fold = page.iter().find(|t| t.is("others")).unwrap();
        fold.get("open").is_some()
    };
    assert!(!more(&page));
    let neg = asked(addr, "/coverage?method=neg", OPS).await;
    assert!(more(&tags(neg.text())));
    for query in ["network=clearnet", "status=refused"] {
        let page = asked(addr, &format!("/coverage?{query}"), OPS).await;
        let is_more = query.starts_with("status");
        assert_eq!(more(&tags(page.text())), is_more, "{query}");
    }
    let doc = asked(addr, "/v1/coverage?method=neg", OPS).await.ok();
    assert_eq!(
        rows(&tags(neg.text()), "relays").len(),
        doc["items"].as_array().unwrap().len()
    );
    assert_eq!(
        asked(addr, "/coverage?method=live&x=1", OPS).await.status,
        400
    );
}

// Property (`coverage::one_row_per_relay`): a relay that one method read whole has one row, how far back that is, no share and
// no word of what the other one failed; its own page has a row for each of the two. Source of truth: the rows written here.
#[tokio::test]
async fn one_row_per_relay() {
    let db = world().await;
    let refused = "INSERT INTO coverage_span SELECT relay, access, 'neg', [], [], [(spans[1].1, spans[1].2, 'refused')], as_of \
        FROM coverage_span FINAL WHERE relay = 1";
    ch(&db, refused).await;
    let closed = "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
        SELECT 990, relay, access, 'req', '{\"since\":0,\"until\":1}', spans[1].1, spans[1].2, now64(3), now64(3), 'ok' \
        FROM coverage_span FINAL WHERE relay = 1 AND method = 'req'";
    ch(&db, closed).await;
    let from =
        "SELECT toUInt64(spans[1].1) FROM coverage_span FINAL WHERE relay = 1 AND method = 'req'";
    let from: u64 = db.clickhouse().query(from).fetch_one().await.unwrap();
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let page = asked(addr, "/coverage?since=2026-11-05&until=2026-11-20", OPS).await;
    let shown = rows(&tags(page.text()), "relays");
    let of: Vec<_> = shown
        .iter()
        .filter(|r| r[0].contains("r1.example"))
        .collect();
    let [row] = of[..] else {
        panic!("one row: {shown:?}");
    };
    assert_eq!(row[2], format!("back to {}", created_month(from)));
    assert_eq!(row.last().unwrap(), "none");
    // the statement is of the method that covered it
    let page = tags(page.text());
    let sql = page.iter().find(|tag| tag.name == "pre").unwrap();
    assert!(sql.text.contains("method = 'req'"), "{}", sql.text);

    // a time that the other method covered is no "refused", and nobody reads that the relay was not asked
    let refused = asked(addr, "/coverage?status=refused", OPS).await;
    let text = said(&tags(refused.text()));
    assert!(text.contains("choose a method to see"), "{text}");
    assert!(!text.contains("not asked, not empty"), "{text}");

    let neg = asked(addr, "/coverage?method=neg", OPS).await;
    let shown = rows(&tags(neg.text()), "relays");
    // its one window that stopped, and the band says why
    assert_eq!(shown[0].last().unwrap(), "1", "{shown:?}");
    assert!(
        shown[0][1].contains("comparison of ids · refused"),
        "{shown:?}"
    );

    let own = asked(addr, "/relays/wss/r1.example?view=collection", OPS).await;
    let methods = rows(&tags(own.text()), "history");
    let methods: Vec<&str> = methods.iter().map(|row| row[0].as_str()).collect();
    assert_eq!(methods, ["comparison of ids", "history"]);
}

// Property (docs/spec/web.md, "Statistic that failed"): the page and the relay page say that the last count of the windows
// failed, also for one relay alone, with the reason and how far the numbers go; once that nobody knows it, while maintain has
// not read the state of its jobs; and nothing when no count failed. Source of truth: the failure written here.
#[tokio::test]
async fn a_failed_count_is_said() {
    const IN_DOUBT: &str = "It is not known now whether the last count of these numbers failed";
    let db = world().await;
    let reason = "there was not enough memory for relay 1 alone";
    let failed = serde_json::json!([{ "table": "coverage_span", "waits_for": null, "why": "memory", "months": [],
        "reason": reason, "since_ms": 1_796_785_200_000_i64, "tries": 1, "tried_ms": 1_796_785_200_000_i64, "next_ms": null }]);
    for (failed, is_said) in [(serde_json::json!([]), false), (failed, true)] {
        let state = format!(
            "INSERT INTO role_status (role, at, state, since, fields) VALUES \
             ('maintain', now(), 'running', now(), jsonb_build_object('failed', '{failed}'::jsonb)) \
             ON CONFLICT (role) DO UPDATE SET fields = EXCLUDED.fields"
        );
        pg(&db, &state).await;
        let addr = start(app(&db).await, http::api(), web::pages()).await;
        for path in ["/coverage", "/relays/wss/r1.example?view=collection"] {
            let page = asked(addr, path, OPS).await;
            assert_eq!(page.status, 200, "{path}");
            let words = said(&tags(page.text()));
            for wanted in ["The last count of these numbers failed", reason] {
                assert_eq!(words.contains(wanted), is_said, "{path}, {wanted}: {words}");
            }
            assert!(!words.contains(IN_DOUBT), "{path}: {words}");
        }
    }
    pg(
        &db,
        "UPDATE role_status SET fields = fields - 'failed' WHERE role = 'maintain'",
    )
    .await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    for path in ["/coverage", "/relays/wss/r1.example?view=collection"] {
        let page = asked(addr, path, OPS).await;
        let words = said(&tags(page.text()));
        assert_eq!(words.matches(IN_DOUBT).count(), 1, "{path}: {words}");
    }
}

// Property: a page of twelve months and of 20 relays with long addresses keeps its budget, with 13 windows and 6 gaps for
// each relay, with three times of other looks in every 60 days, with a window or a gap on each day of seven years, and with
// ten stopped windows and a short hole before each of them (`0`). A higher `limit` gives the same page, with the way to the
// others. Source of truth: "100 KB" of docs/spec/web.md#speed.
#[tokio::test]
async fn coverage_fits_a_page() {
    for days in [365, 60, 2, 0] {
        let db = world().await;
        let name = |n: u32| {
            format!("wss://relay-{n}.a-long-name-of-a-provider.europe-west4.example/inbox/of/{n}")
        };
        let relays: Vec<R> = (100..140)
            .map(|n| R::active(n, &name(n), n, "up"))
            .collect();
        registry(&db, &relays).await;
        // each is collected to the last day, and a month has relays that covered a part, refused, were paused or not asked
        for sql in [
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
             SELECT 1000 + number, 100 + number, 'anon', 'req', '{}', 1793491200, 1796860000, \
                    toDateTime64('2026-12-09 01:00:00', 3, 'UTC') AS at, at + 100, 'ok' FROM numbers(40)",
            "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, statuses, as_of) \
             SELECT 100 + number % 40, toYYYYMM(addMonths(toDate('2026-01-01'), intDiv(number, 40))), 'anon', 'req', \
                    [2592000, 1000000, 0, 0][1 + number % 5], 2592000, [], \
                    map(['ok', 'interrupted', 'refused_auth', 'refused'][1 + number % 5], 3), 20796 \
             FROM numbers(480) WHERE number % 5 < 4",
        ] {
            ch(&db, sql).await;
        }
        // half of each period is covered, a window failed after it, and nobody asked for the rest; the other method
        // failed everywhere
        let sql = format!(
            "INSERT INTO coverage_span WITH {days} * 86400 AS period, \
                    arrayMap(k -> toUInt64(1577836800 + k * period), range(intDiv(219024000, period) + 1)) AS starts, \
                    toUInt64(intDiv(period, 2)) AS half, toUInt64(intDiv(period, 3)) AS third \
             SELECT 100 + number % 40, 'anon', if(number < 40, 'req', 'neg'), \
                    if(number < 40, arrayMap(t -> (t, least(t + half, 1796860800), []), starts), []), \
                    [], arrayMap(t -> (t + half, t + half + third, 'interrupted'), arrayPopBack(starts)), 20796 \
             FROM numbers(80)"
        );
        let stopped = "INSERT INTO coverage_span \
             SELECT 100 + number, 'anon', 'req', [], [], \
                    arrayMap(k -> (toUInt64(1577923200 + k * 21896000), toUInt64(1577919600 + (k + 1) * 21896000), \
                                   ['interrupted', 'saturated', 'refused'][1 + k % 3]), range(10)), 20796 \
             FROM numbers(40)";
        let sql = if days == 0 { stopped } else { &sql };
        ch(&db, sql).await;
        let addr = start(app(&db).await, http::api(), web::pages()).await;
        let page = asked(addr, "/coverage?limit=500", OPS).await;
        assert_eq!(page.status, 200, "{}", page.text());
        assert!(page.text().len() < 100_000, "{days}: {}", page.text().len());
        let found = tags(page.text());
        assert_eq!(rows(&found, "relays").len(), 20);
        let mut links = found.iter().filter_map(|t| t.get("href"));
        let next = links.find(|link| link.contains("cursor=")).unwrap();
        let next = asked(addr, next, OPS).await;
        assert_eq!(rows(&tags(next.text()), "relays").len(), 20);
        let page = asked(addr, "/coverage", OPS).await;
        assert_eq!(page.status, 200, "{}", page.text());
        let found = tags(page.text());
        assert_eq!(rows(&found, "relays").len(), 20);
        let months = rows(&found, "nums-months");
        assert_eq!(months.len(), 12);
        assert!(months[1][3..7].iter().all(|n| n != "0"), "{months:?}");
        // eleven months in a row are one
        let low = said(within(&found, "months"));
        assert!(
            low.contains("covered: January 2026 to November 2026"),
            "{low}"
        );
        let bytes = page.text().len();
        assert!(bytes < 100_000, "{days}: {bytes}");
    }
}

// Property: the page says of a covered month what the count takes for one: nine tenths of it, not all. Source of truth: the
// rows written here, a month read to 92 % on one relay and to 89 % on the other.
#[tokio::test]
async fn a_covered_month_is_nine_tenths_read() {
    let db = world().await;
    ch(
        &db,
        "INSERT INTO coverage_month (relay, month, access, method, covered_s, window_s, kinds_skipped, as_of) VALUES \
         (1, 202611, 'anon', 'req', 2384640, 2592000, [], 20796), (2, 202611, 'anon', 'req', 2306880, 2592000, [], 20796)",
    )
    .await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let page = asked(addr, "/coverage", OPS).await;
    let page = tags(page.text());
    let months = rows(&page, "nums-months");
    let november = months.iter().find(|r| r[0].starts_with("2026-11")).unwrap();
    // the collected relays, then covered and partly
    assert_eq!(november[2..4], ["1", "1"], "{november:?}");
    assert!(said(&page).contains("at least 90 % of the month"));
}

// Property: the list and the page of a relay say the same of its band. Eleven seconds that were read up to a point, in years
// that are covered, colour no pixel; their time stands in the title of the band and beside the stopped windows. Source
// of truth: the rows written here, eleven windows of one second. In the list their number leads to the sessions.
#[tokio::test]
async fn seconds_are_no_months_on_both_pages() {
    let db = world().await;
    let relays: Vec<R> = (100..120)
        .map(|n| R::active(n, &format!("wss://relay{n}.example"), n, "up"))
        .collect();
    registry(&db, &relays).await;
    let sql = "INSERT INTO coverage_span \
         WITH arrayMap(k -> toUInt64(1577836800 + k * 19900000), range(12)) AS starts \
         SELECT 100 + number, 'anon', 'req', \
                arrayMap(k -> (starts[k], if(k = 12, toUInt64(1796860800), starts[k + 1] - 1), []), range(1, 13)), [], \
                arrayMap(k -> (starts[k + 1] - 1, starts[k + 1], 'saturated'), range(1, 12)), 20796 FROM numbers(20)";
    ch(&db, sql).await;
    let addr = start(app(&db).await, http::api(), web::pages()).await;
    let list = asked(addr, "/coverage?limit=20", OPS).await;
    let list = tags(list.text());
    let own = asked(addr, "/relays/wss/relay105.example?view=collection", OPS).await;
    let own = tags(own.text());
    let row = within(&list, "relays");
    let link = |t: &Tag| t.get("href") == Some("/relays/wss/relay105.example");
    let row = &row[row.iter().position(link).unwrap()..];
    let said_of = |row: &[Tag]| {
        let band = &row[row.iter().position(|t| t.is("ch-band")).unwrap()..];
        let title = band.iter().find(|t| t.name == "title").unwrap();
        let drawn = marks(band, "", 160.0);
        let colours: Vec<String> = (0..160)
            .map(|x| seen_at(&drawn, f64::from(x) + 0.5).class.clone())
            .collect();
        let cell = |t: &Tag| t.get("data-k") == Some("stopped windows");
        let cell = &row[row.iter().position(cell).unwrap()..];
        let end = cell.iter().position(|t| t.name == "/td").unwrap();
        (title.text.clone(), colours, said(&cell[..end]))
    };
    let (title, colours, stopped) = said_of(row);
    assert!(
        title.ends_with(" · covered up to a point: 11 seconds"),
        "{title}"
    );
    assert!(
        colours.iter().all(|class| class == "cell-full"),
        "{colours:?}"
    );
    assert_eq!(stopped.trim(), "11 11 seconds in all");
    let sessions = |t: &Tag| t.get("href") == Some("/relays/wss/relay105.example?view=sessions");
    assert!(row.iter().any(sessions));
    let (own_title, own_colours, months) = said_of(within(&own, "history"));
    assert_eq!((own_title, own_colours), (title, colours));
    assert!(
        months.ends_with("8 more\u{a0}· 11 seconds in all"),
        "{months}"
    );

    // no session of history is written here, as for windows that the operator asked apart: the words are of these windows
    let far = "back to 2020-01, but for 11 s";
    let row = said(row);
    assert!(row.contains(far) && !row.contains("not asked"), "{row}");
    let own = said(&own);
    let words = format!("The past of this relay: {far}");
    assert!(own.contains(&words), "{own}");
}

// Property: where the read of one of the two lists fails, its notice stands in its place and the other list is there;
// a request that is wrong, and a failure of both, is the answer of the page. Source of truth: docs/spec/web.md#speed, "A
// block whose read fails"; a table of this test's own database that is not there.
#[tokio::test]
async fn one_list_fails_alone() {
    for (table, lost, kept) in [
        (
            "coverage_month",
            "The months could not be read this time.",
            "relays",
        ),
        (
            "coverage_span",
            "The windows of each relay could not be read this time.",
            "nums-months",
        ),
    ] {
        let db = world().await;
        let addr = start(app(&db).await, http::api(), web::pages()).await;
        ch(&db, &format!("DROP TABLE {table}")).await;
        let page = asked(addr, "/coverage", OPS).await;
        assert_eq!(page.status, 200, "{table}: {}", page.text());
        let page = tags(page.text());
        assert!(said(&page).contains(lost), "{table}: {}", said(&page));
        assert!(!rows(&page, kept).is_empty(), "{table}: {kept}");
        let wrong = asked(addr, "/coverage?limit=x", OPS).await;
        assert_eq!(wrong.status, 400, "{table}: {}", wrong.text());
        // on the page of the list alone it is the answer
        if table == "coverage_month" {
            let alone = asked(addr, "/coverage?by=month", OPS).await;
            assert!(alone.status >= 500, "{}", alone.status);
        }
    }
}
