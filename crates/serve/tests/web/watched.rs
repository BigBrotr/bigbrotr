//! An installation whose relays are in every state that a page of a relay has words for: the 20 relays of
//! `recorded::world`, whose first ones the census and collect watch at the time of the test, and four more addresses.

use std::net::SocketAddr;
use std::time::SystemTime;

use bigbrotr_core::unix_ms;
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;

use crate::common::{Answer, app, start};
use crate::first_day::collecting;
use crate::markup::{Tag, said, tags};
use crate::recorded::{D, canon_loader, world};
use crate::world::{self, Chk, DAY, HOUR, MIN, R, Ses, Status, ch, pg};

pub(crate) const ONION: &str =
    "ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion";
/// Another address of `wss://r1.example`.
pub(crate) const ALIAS: &str = "wss://alias.example/inbox";
/// The same host as `wss://r1.example`, without TLS.
pub(crate) const TWIN: &str = "ws://r1.example";
/// The two documents that `wss://r1.example` gave, the older one first.
pub(crate) const BEFORE: &str = r#"{"name":"one","supported_nips":[1,11],"version":"1.0.2"}"#;
pub(crate) const NOW: &str =
    r#"{"name":"one","supported_nips":[1,11,77],"version":"1.0.4","limitation":{"max_limit":500}}"#;

/// What each of the first relays is, beside the healthy others:
/// 1 is watched in every way; 2 has two of three checks failed in 24 h; 3 refuses since 3 days and 4 since 10; 5 is
/// behind a CDN; 6 was not checked for longer than its evidence holds; 7 is down; 19 is dormant since 3 days; 21 is on Tor.
pub(crate) async fn watched() -> TempDb {
    let db = world().await;
    canon_loader(&db).await;
    let now = unix_ms(SystemTime::now());
    let more = [
        R::active(21, ONION, 21, "up"),
        R::active(22, ALIAS, 22, "up").alias_of(1),
    ];
    world::registry(&db, &more).await;
    twin(&db).await;
    // the job of the month 2026-11 ran, up to the closed day of the other tables
    let ran = format!(
        "INSERT INTO job (name, state, checkpoint) VALUES ('monthly:seen_only_here', 'done', '{{\"202611\": {D}}}')"
    );
    pg(&db, &ran).await;
    collecting(&db).await;
    db.census_measures(SystemTime::now()).await;
    // a heartbeat holds for 30 s, and a test on a busy host takes longer
    let words = "UPDATE role_status SET at = now() + interval '1 hour' WHERE role = 'census'; \
                 UPDATE relay SET health_until = now() - interval '1 hour' WHERE id = 6; \
                 UPDATE relay SET health = 'down' WHERE id = 7";
    pg(&db, words).await;
    let asleep = "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, reason, round) \
                  VALUES (19, now() - interval '3 days', 'active', 'dormant', 'unknown', 'failed', 'down-7d', 1)";
    pg(&db, asleep).await;

    let since = |days: i64| now - days * DAY;
    world::rounds(&db, since(12), now, &[]).await;
    let mut rows = Vec::new();
    // a check a minute and a half before its age has another word
    let at = now - 4 * MIN - MIN / 2;
    let ok = |relay: u32, at: i64, ms: u32| Chk::census("open", relay, relay, at, "ok").ms(ms);
    for relay in [1_u32, 8, 9, 10] {
        rows.push(Chk {
            phases: [Some(18), Some(61), Some(22), Some(8)],
            family: Some("v4"),
            ip: Some("::ffff:192.0.2.45"),
            ..ok(relay, at, 90 + relay)
        });
        rows.push(Chk::census("read", relay, relay, at, "ok").ms(130 + relay));
        rows.push(ok(relay, at - 6 * HOUR, 90 + relay));
    }
    rows.push(ok(2, at, 1_940));
    for hours in [1, 2] {
        let failed = Chk::census("open", 2, 2, at - hours * HOUR, "fail");
        rows.push(failed.reason("timeout"));
    }
    for (relay, days) in [(3_u32, 3), (4, 10)] {
        rows.push(ok(relay, since(days) - HOUR, 80));
        let refusals = (0..days * 2).map(|half| since(days) + half * 12 * HOUR + MIN);
        for at in refusals {
            let refused = |kind| Chk {
                retry_after: Some("600"),
                ..Chk::census(kind, relay, relay, at, "fail")
            };
            rows.push(refused("open").http(429));
            rows.push(Chk::census("read", relay, relay, at, "skip").reason("dependency"));
        }
        let status = Status {
            socket: "refused",
            class: Some("paged"),
            at: now,
            refused_until: Some(now + HOUR),
            refused_since: Some(since(days)),
            seen_on_no_other: None,
        };
        world::status(&db, relay, &status).await;
    }
    rows.push(Chk {
        cdn: "cloudflare",
        family: Some("v4"),
        ip: Some("::ffff:203.0.113.9"),
        ..ok(5, at, 12)
    });
    rows.push(ok(5, at - 6 * HOUR, 12));
    rows.push(ok(6, since(2), 70));
    for round in 1..=4 {
        let failed = Chk::census("open", 7, 7, at - round * HOUR, "fail");
        rows.push(failed.reason("port-closed"));
    }
    rows.push(ok(21, at, 2_340));
    rows.push(ok(21, at - 6 * HOUR, 2_340));
    world::checks(&db, &rows).await;

    let connected = Status {
        socket: "connected",
        class: Some("nip77"),
        at: now,
        ..Status::default()
    };
    world::status(&db, 1, &connected).await;
    let sessions = [
        Ses::open(11, 1, "live", now - 5 * HOUR),
        Ses::closed(12, 1, "req", now - 4 * HOUR, now - 3 * HOUR, 41),
        Ses {
            status: "interrupted",
            missing: 3,
            ..Ses::closed(13, 1, "neg", now - 3 * HOUR, now - 2 * HOUR, 7)
        },
    ];
    world::sessions(&db, &sessions).await;
    asked_today(&db, now).await;
    days_of_health(&db, now).await;
    world::fetched(&db, 1, BEFORE.as_bytes(), &[since(60), since(40)]).await;
    world::fetched(&db, 1, NOW.as_bytes(), &[since(20), at]).await;
    db
}

/// A relay on the host of the relay 1, which `world::registry` cannot write a second time.
async fn twin(db: &TempDb) {
    let of = format!(
        "INSERT INTO relay (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
           discovered_source) OVERRIDING SYSTEM VALUE \
         VALUES (23, '{TWIN}', 1, 1, 'clearnet', 'active', 'up', now(), now(), 'seed')"
    );
    pg(db, &of).await;
    let copy = format!(
        "INSERT INTO relays (id, url, network, host, norm_version, secret_path, discovered_at, discovered_source) \
         VALUES (23, '{TWIN}', 'clearnet', 1, 1, 0, now64(3), 'seed')"
    );
    ch(db, &copy).await;
}

/// The counters of the relay 1 of this UTC day.
async fn asked_today(db: &TempDb, now: i64) {
    let day = now.div_euclid(DAY);
    let counts = format!(
        "UPDATE relay_status SET day = date '1970-01-01' + {day}, conns_day = 31, requests_day = 412, \
           served_today = 17000000, refusals_day = '{{\"HTTP 429\": 2}}' WHERE relay = 1"
    );
    pg(db, &counts).await;
}

/// The last 30 closed days of the relays 1, 2 and 21, but the tenth day back, when no round ran.
async fn days_of_health(db: &TempDb, now: i64) {
    let today = now.div_euclid(DAY);
    let sql = format!(
        "INSERT INTO relay_health_day (relay, day, rounds, answered, limited, failed, refused, unknown, open_p50_ms, \
           read_p50_ms, state, health) \
         SELECT relay, toDate({today} - back), 288, 280 - back, 2, back, 3, 3, 80 + back, 120 + back, 'active', 'up' \
         FROM (SELECT number AS back FROM numbers(1, 30)) AS b ARRAY JOIN [1, 2, 21] AS relay WHERE back != 10"
    );
    ch(db, &sql).await;
}

/// `watched` where 8 and 9 have every fact that a person chooses a relay by: 8 is open, kept the event of the write probe
/// and goes 90 days back; 9 asks for a login, refuses the event, has no limit seen and gave direct messages before.
pub(crate) async fn chosen() -> TempDb {
    let db = watched().await;
    let now = unix_ms(SystemTime::now());
    let day = i64::from(D) * DAY;
    let check = |relay: u32, kind: &str, at: i64, (status, reason): (&str, &str), event: &str| {
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, probe_event) \
             VALUES ('{kind}', {relay}, {relay}, fromUnixTimestamp64Milli({at}), 1, 1, 1, '{status}', '{reason}', {event})"
        )
    };
    let event = format!("unhex('{}')", "07".repeat(32));
    let wrote = now - 25 * HOUR;
    let audit = |id: u32, relay: u32| {
        let (from, ended) = ((day - 100 * DAY) / 1_000, day / 1_000 - 600);
        format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status, compared) \
             VALUES ({id}, {relay}, 'anon', 'neg', '{{\"since\":{from},\"until\":{0}}}', {from}, {0}, {0}, {ended}, \
               'ok', 100)",
            ended - 60
        )
    };
    let sql = [
        check(8, "write", wrote, ("ok", ""), &event),
        check(8, "stored", wrote + MIN, ("ok", ""), &event),
        check(8, "retained", wrote + 24 * HOUR, ("ok", ""), &event),
        check(9, "write", wrote, ("fail", "blocked"), &event),
        check(9, "read", now - MIN, ("fail", "auth-required"), "NULL"),
        audit(900, 8),
        audit(901, 9),
        format!(
            "INSERT INTO retention (relay, at, session, access, t_from, t_min, n) \
             VALUES (8, {0} - 600, 900, 'anon', {0} - 100 * 86400, {0} - 600 - 90 * 86400, 4)",
            day / 1_000
        ),
        format!(
            "INSERT INTO relay_list_stats (class, key, authors, declarations, write_authors, read_authors, as_of) \
             VALUES ('relay', '8', 1234, 1300, 1234, 9, {D}), ('relay', '9', 1, 1, 1, 0, {D})"
        ),
        format!(
            "INSERT INTO restricted_served (relay, month, kind, ins, events) \
             VALUES (9, '2026-11-01', 4, {D} - 3, 3)"
        ),
        format!(
            "INSERT INTO relay_first (relay, month, declared, ins, arrived_first, arrived_live) \
             VALUES (8, '2026-11-01', 'yes', {D} - 12, 5, 20)"
        ),
        format!(
            "INSERT INTO derived_state (tbl, done_ins, epoch, canon, kept_months, state, updated) \
             SELECT arrayJoin(['relay_list_stats', 'restricted_served', 'relay_first', 'relay_removal_month']), {D}, 1, \
                    max(version), [], 'ok', now64(3) FROM relay_canon"
        ),
    ];
    for sql in sql {
        ch(&db, &sql).await;
    }
    db
}

/// A serve with the pages and the API over `db`: a request without a token is one of a visitor.
pub(crate) async fn serve(db: &TempDb) -> SocketAddr {
    start(app(db).await, http::api(), web::with_api(web::pages())).await
}

/// The page of an answer, which is `200`.
pub(crate) fn page(answer: &Answer) -> Vec<Tag> {
    assert_eq!(answer.status, 200, "{}", answer.text());
    tags(answer.text())
}

/// The words of `tags` with one space where the page has any.
pub(crate) fn words(tags: &[Tag]) -> String {
    said(tags).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The rows of the tables of `tags`: each cell under its label, the first one under `""`.
pub(crate) fn rows(tags: &[Tag]) -> Vec<Vec<(String, String)>> {
    let mut rows = Vec::new();
    for row in tags.split(|t| t.name == "tr").skip(1) {
        let mut cells = Vec::new();
        for cell in row.split_inclusive(|t| t.name == "/td") {
            let Some(at) = cell.iter().position(|t| t.name == "td") else {
                continue;
            };
            let label = cell[at].get("data-k").unwrap_or_default().to_owned();
            // the text after the end of a cell is of no cell
            let end = cell.iter().position(|t| t.name == "/td").unwrap();
            cells.push((label, words(&cell[at..end])));
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    rows
}

/// The cell of `row` under `label`.
pub(crate) fn cell<'a>(row: &'a [(String, String)], label: &str) -> &'a str {
    let found = row.iter().find(|(name, _)| name == label);
    found.map_or_else(|| panic!("no {label}: {row:?}"), |(_, text)| text)
}

/// The addresses of every link of `tags`.
pub(crate) fn hrefs(tags: &[Tag]) -> Vec<&str> {
    tags.iter().filter_map(|t| t.get("href")).collect()
}

/// A share of a document from 0.1 % on, as a page writes it.
pub(crate) fn percent(share: f64) -> String {
    let v = share * 100.0;
    if v == 0.0 {
        "0 %".to_owned()
    } else {
        format!("{v:.1} %")
    }
}
