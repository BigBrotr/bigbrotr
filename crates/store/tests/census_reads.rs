//! The reads of the census (docs/spec/code.md#dependency-rules, rule 7; docs/spec/census.md#health-evidence,
//! #canary; docs/spec/collect.md#limits). Every ClickHouse read runs as the user `census`, the user of the role. The
//! rows are SQL written here; each expected answer is a hand count of those rows or the test's own query.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::net::Ipv6Addr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::relay_state::{CheckReason, Open, Outcome, Read, Writer};
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_store::census_reads::{CanaryCount, Check, DocVersion, LogHead, Periodic, StoredDoc};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::limited_rounds;
use bigbrotr_store::pg::rows::relay_state::Change;
use bigbrotr_store::pg::rows::relay_status::HostStatus;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::writer::{CheckKind, CheckRow};

/// 2026-12-01T00:00:00Z: the start of a month, so a range around it crosses a partition of `checks`.
const MONTH: i64 = 1_796_083_200_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

fn t(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// Inserts a host row and returns its id.
async fn host(db: &TempDb, name: &str, network: &str) -> i32 {
    db.postgres()
        .query_one(
            "INSERT INTO host (name, network) VALUES ($1, $2) RETURNING id",
            &[&name, &network],
        )
        .await
        .unwrap()
        .get(0)
}

/// Inserts a relay row of `host` (`None`: an import pseudo relay) and returns its id.
#[allow(clippy::too_many_arguments)]
async fn relay(
    db: &TempDb,
    url: &str,
    host: Option<i32>,
    network: &str,
    state: &str,
    health: &str,
    state_at: i64,
    recheck_at: Option<i64>,
) -> i32 {
    db.postgres()
        .query_one(
            "INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, recheck_at, discovered_at, \
               discovered_source) VALUES ($1, 1, $2, $3, $4, $5, $6, $7, $6, 'operator') RETURNING id",
            &[
                &url,
                &host,
                &network,
                &state,
                &health,
                &t(state_at),
                &recheck_at.map(t),
            ],
        )
        .await
        .unwrap()
        .get(0)
}

/// Inserts a `relay_state_log` row: (relay, at, from, to, health, outcome, reason, round).
#[allow(clippy::too_many_arguments)]
async fn log(
    db: &TempDb,
    relay: i32,
    at: i64,
    from: Option<&str>,
    to: &str,
    health: &str,
    outcome: Option<&str>,
    reason: &str,
) {
    db.postgres()
        .execute(
            "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, reason, round) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, CASE WHEN $6::text IS NULL THEN NULL ELSE 7 END)",
            &[&relay, &t(at), &from, &to, &health, &outcome, &reason],
        )
        .await
        .unwrap();
}

/// The log row as `Change` holds it.
fn change(
    relay: i32,
    at: i64,
    state: RelayState,
    health: Health,
    outcome: Option<Outcome>,
    reason: &str,
) -> Change {
    Change {
        relay,
        at: t(at),
        state,
        health,
        alias_of: None,
        round_outcome: outcome,
        reason: reason.to_owned(),
        round: outcome.map(|_| 7),
    }
}

// Property: on a registry of every state and health, with a relay that has no `relay_status` and no log row, an
// import pseudo relay and a tor relay, `census_relays` gives each `active` and `dormant` relay with a host, with its
// host and `refused_since`, in id order; `state_log_heads` gives per relay its newest row, its newest answered round,
// its newest change of state and whether it was ever `active` or `alias`, and an empty head for a relay with no row;
// `due_candidates` gives the due `waiting` rows of the networks asked for, the oldest first; `Coordination::host` sums the counts of the two
// relays of one host in the hour and the day of its time only. Source of truth: the seeded values by hand, and the
// test's own SQL for the candidates and the host sums.
#[tokio::test]
async fn registry_equals_sql() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let coord = Coordination::connect(&db.postgres_url()).await.unwrap();
    let a = host(&db, "a.example.com", "clearnet").await;
    let b = host(&db, "b.example.com", "clearnet").await;
    let onion = "oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion";
    let o = host(&db, onion, "tor").await;
    let t0 = MONTH;
    let up = relay(
        &db,
        "wss://a.example.com/1",
        Some(a),
        "clearnet",
        "active",
        "up",
        t0,
        None,
    )
    .await;
    let failed_one = relay(
        &db,
        "wss://a.example.com/2",
        Some(a),
        "clearnet",
        "active",
        "down",
        t0 + 1,
        None,
    )
    .await;
    let down = relay(
        &db,
        "wss://b.example.com",
        Some(b),
        "clearnet",
        "active",
        "down",
        t0 + 2,
        None,
    )
    .await;
    let dormant = relay(
        &db,
        "wss://b.example.com/d",
        Some(b),
        "clearnet",
        "dormant",
        "unknown",
        t0 + 3,
        Some(t0 + DAY),
    )
    .await;
    let alias = relay(
        &db,
        "wss://b.example.com/l",
        Some(b),
        "clearnet",
        "alias",
        "unknown",
        t0,
        None,
    )
    .await;
    let blocked = relay(
        &db,
        "wss://b.example.com/x",
        Some(b),
        "clearnet",
        "excluded",
        "unknown",
        t0,
        None,
    )
    .await;
    relay(
        &db,
        "import:folder-7",
        None,
        "import",
        "active",
        "unknown",
        t0,
        None,
    )
    .await;
    let tor = relay(
        &db,
        &format!("ws://{onion}"),
        Some(o),
        "tor",
        "active",
        "unknown",
        t0 + 4,
        None,
    )
    .await;
    // A pause wrote the status rows of host b; `up` gets a row from a count; `failed_one` and `tor` have none.
    let refused = t(t0 + HOUR);
    db.postgres()
        .execute(
            "INSERT INTO relay_status (relay_url_id, at, socket, attempts, refused_since) \
             SELECT id, $2, 'probing', 0, $2 FROM relay_url WHERE host = $1",
            &[&b, &refused],
        )
        .await
        .unwrap();
    coord
        .count_connection(RelayId(u32::try_from(up).unwrap()), t(t0))
        .await
        .unwrap();

    let got = census.census_relays().await.unwrap();
    assert!(got.refused.is_empty());
    let got: Vec<_> = got
        .relays
        .iter()
        .map(|r| {
            (
                i32::try_from(r.id.0).unwrap(),
                r.url.as_str().to_owned(),
                i32::try_from(r.host).unwrap(),
                r.network,
                r.state,
                r.health,
                r.state_at,
                r.recheck_at,
                r.refused_since,
            )
        })
        .collect();
    let n = Network::Clearnet;
    let want = vec![
        (
            up,
            "wss://a.example.com/1".to_owned(),
            a,
            n,
            RelayState::Active,
            Health::Up,
            t(t0),
            None,
            None,
        ),
        (
            failed_one,
            "wss://a.example.com/2".to_owned(),
            a,
            n,
            RelayState::Active,
            Health::Down,
            t(t0 + 1),
            None,
            None,
        ),
        (
            down,
            "wss://b.example.com".to_owned(),
            b,
            n,
            RelayState::Active,
            Health::Down,
            t(t0 + 2),
            None,
            Some(refused),
        ),
        (
            dormant,
            "wss://b.example.com/d".to_owned(),
            b,
            n,
            RelayState::Dormant,
            Health::Unknown,
            t(t0 + 3),
            Some(t(t0 + DAY)),
            Some(refused),
        ),
        (
            tor,
            format!("ws://{onion}"),
            o,
            Network::Tor,
            RelayState::Active,
            Health::Unknown,
            t(t0 + 4),
            None,
            None,
        ),
    ];
    assert_eq!(got, want);

    // The log: `up` was validated, answered, then failed; `dormant` went down to dormant, then failed a round there;
    // `alias` was made an alias; `blocked` only ever was blocked; `failed_one` has no row.
    log(&db, up, t0, None, "active", "unknown", None, "validated").await;
    log(
        &db,
        up,
        t0 + HOUR,
        Some("active"),
        "active",
        "up",
        Some("answered"),
        "round",
    )
    .await;
    log(
        &db,
        up,
        t0 + 2 * HOUR,
        Some("active"),
        "active",
        "down",
        Some("failed"),
        "round",
    )
    .await;
    log(
        &db,
        dormant,
        t0,
        Some("active"),
        "dormant",
        "unknown",
        Some("failed"),
        "down-7d",
    )
    .await;
    log(
        &db,
        dormant,
        t0 + DAY,
        Some("dormant"),
        "dormant",
        "unknown",
        Some("failed"),
        "round",
    )
    .await;
    log(
        &db,
        alias,
        t0,
        Some("dormant"),
        "alias",
        "unknown",
        None,
        "operator",
    )
    .await;
    log(
        &db, blocked, t0, None, "excluded", "unknown", None, "operator",
    )
    .await;
    let ids: Vec<RelayId> = [blocked, failed_one, up, dormant, alias, up]
        .iter()
        .map(|&r| RelayId(u32::try_from(r).unwrap()))
        .collect();
    let heads = census.state_log_heads(&ids).await.unwrap();
    let head = |relay: i32, newest, answered_at, state_change, ever| LogHead {
        relay: RelayId(u32::try_from(relay).unwrap()),
        newest,
        answered_at,
        state_change,
        ever_active_or_alias: ever,
    };
    let validated = change(
        up,
        t0,
        RelayState::Active,
        Health::Unknown,
        None,
        "validated",
    );
    let mut want = vec![
        head(
            up,
            Some(change(
                up,
                t0 + 2 * HOUR,
                RelayState::Active,
                Health::Down,
                Some(Outcome::Failed),
                "round",
            )),
            Some(t(t0 + HOUR)),
            Some(validated),
            true,
        ),
        head(failed_one, None, None, None, false),
        head(
            dormant,
            Some(change(
                dormant,
                t0 + DAY,
                RelayState::Dormant,
                Health::Unknown,
                Some(Outcome::Failed),
                "round",
            )),
            None,
            Some(change(
                dormant,
                t0,
                RelayState::Dormant,
                Health::Unknown,
                Some(Outcome::Failed),
                "down-7d",
            )),
            true,
        ),
        head(
            alias,
            Some(change(
                alias,
                t0,
                RelayState::Alias,
                Health::Unknown,
                None,
                "operator",
            )),
            None,
            Some(change(
                alias,
                t0,
                RelayState::Alias,
                Health::Unknown,
                None,
                "operator",
            )),
            true,
        ),
        head(
            blocked,
            Some(change(
                blocked,
                t0,
                RelayState::Excluded,
                Health::Unknown,
                None,
                "operator",
            )),
            None,
            Some(change(
                blocked,
                t0,
                RelayState::Excluded,
                Health::Unknown,
                None,
                "operator",
            )),
            false,
        ),
    ];
    want.sort_by_key(|h| h.relay);
    assert_eq!(heads, want);

    // Candidates: due on Tor, due, due later, due but expired, with no planned attempt, due at the same time (url order).
    let tor = format!("ws://{}.onion", "a".repeat(56));
    for (url, next, status) in [
        (tor.as_str(), Some(t0 - 9), "waiting"),
        ("wss://c1.example.com", Some(t0 - 2), "waiting"),
        ("wss://c2.example.com", Some(t0 + 1), "waiting"),
        ("wss://c3.example.com", Some(t0 - 3), "expired"),
        ("wss://c4.example.com", None, "waiting"),
        ("wss://c0.example.com", Some(t0 - 2), "waiting"),
        ("wss://c5.example.com", Some(t0), "waiting"),
    ] {
        db.postgres()
            .execute(
                "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, \
                   next_attempt_at, status) VALUES ($1, $5, $2, 'event', $2, $3, $4)",
                &[
                    &url,
                    &t(t0 - DAY),
                    &next.map(t),
                    &status,
                    &canonical(url).unwrap().network().as_str(),
                ],
            )
            .await
            .unwrap();
    }
    let sql: Vec<String> = db
        .postgres()
        .query(
            "SELECT url FROM candidate WHERE status = 'waiting' AND next_attempt_at <= $1 AND network = 'clearnet' \
             ORDER BY next_attempt_at, url LIMIT 2",
            &[&t(t0)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let due: Vec<String> = census
        .due_candidates(t(t0), &[Network::Clearnet], &[], 2)
        .await
        .unwrap()
        .iter()
        .map(|c| c.url.as_str().to_owned())
        .collect();
    assert_eq!(due, sql);
    assert_eq!(due, ["wss://c0.example.com", "wss://c1.example.com"]);
    for (networks, due) in [
        (&[Network::Clearnet, Network::Tor][..], 4),
        (&[Network::Clearnet], 3),
        (&[Network::Tor], 1),
        (&[], 0),
    ] {
        let read = census.due_candidates(t(t0), networks, &[], 10).await;
        let read = read.unwrap();
        assert_eq!(read.len(), due, "{networks:?}");
        assert!(read.iter().all(|c| networks.contains(&c.url.network())));
    }
    // Past the hosts that are named, whatever stands before the limit.
    let without = ["c0.example.com".to_owned(), "example.com".to_owned()];
    let read = census.due_candidates(t(t0), &[Network::Clearnet], &without, 1);
    let read = read.await.unwrap();
    assert_eq!(read[0].url.as_str(), "wss://c1.example.com");

    // The host of `up` and `failed_one`: counts in two hours and two days.
    let up_id = RelayId(u32::try_from(up).unwrap());
    let flaky_id = RelayId(u32::try_from(failed_one).unwrap());
    for (r, at) in [
        (flaky_id, t0 + 10 * 60_000),
        (flaky_id, t0 + 20 * 60_000),
        (up_id, t0 + HOUR + 1),
        (flaky_id, t0 + DAY),
    ] {
        coord.count_connection(r, t(at)).await.unwrap();
    }
    let own = |at: i64| {
        let pg = db.postgres();
        async move {
            let r = pg
                .query_one(
                    "SELECT coalesce(sum(conns_day) FILTER (WHERE day = ($2::timestamptz AT TIME ZONE 'UTC')::date), 0)::bigint \
                     FROM relay_status s JOIN relay_url r ON r.id = s.relay_url_id WHERE r.host = $1",
                    &[&a, &t(at - at.rem_euclid(DAY))],
                )
                .await
                .unwrap();
            r.get::<_, i64>(0)
        }
    };
    let a_id = u32::try_from(a).unwrap();
    // `up` counted at t0 and an hour later on day 0, `failed_one` twice on day 0 and once on day 1. Each row keeps its
    // newest day only: day 0 holds the 2 of `up`, day 1 the 1 of `failed_one`. The last one of the host is back 1 min
    // after its time.
    for (at, day) in [(t0 + HOUR + 2, 2), (t0 + DAY + 5, 1)] {
        let got = coord.host(a_id, t(at)).await.unwrap();
        assert_eq!((got.conns_day, day), (own(at).await, day), "{at}");
        assert_eq!(got.conns_full, Some(t(t0 + DAY + 60_000)));
    }
    assert_eq!(
        coord.host(u32::MAX, t(t0)).await.unwrap(),
        HostStatus {
            refused_until: None,
            refused_wait: None,
            conns_full: None,
            conns_day: 0,
            requests_day: 0,
            refusals_day: 0,
            sockets: 0,
        }
    );
}

/// The `relay_status` rows of `host`: (relay, refused_until, conns_day), by relay.
async fn host_rows(db: &TempDb, host: i32) -> Vec<(i32, Option<SystemTime>, i32)> {
    db.postgres()
        .query(
            "SELECT s.relay_url_id, s.refused_until, s.conns_day FROM relay_status s JOIN relay_url r ON r.id = s.relay_url_id \
             WHERE r.host = $1 ORDER BY s.relay_url_id",
            &[&host],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

// Property: a URL with no relay row, of a host with 2 relays, reads the pause and the budget of that host and the state
// and the budget of its lowest relay id, a URL of a relay those of that relay. `count_url` takes one of the budget of
// the host and of the row that was read, and `give_back` gives it back; `pause_url` reaches both rows. A URL of a
// host with no relay (no host row, or a host row with no relay) gives `None`, counts nothing and pauses nothing, and
// the status table is as before. Two connections that count the URL at once lose no count. Source of truth: the rows
// read by the test's SQL, hand counts.
#[tokio::test]
async fn url_budget() {
    let db = TempDb::new().await;
    let coord = Coordination::connect(&db.postgres_url()).await.unwrap();
    let h = host(&db, "two.example.com", "clearnet").await;
    let low = relay(
        &db,
        "wss://two.example.com/a",
        Some(h),
        "clearnet",
        "active",
        "up",
        MONTH,
        None,
    )
    .await;
    let high = relay(
        &db,
        "wss://two.example.com/b",
        Some(h),
        "clearnet",
        "dormant",
        "unknown",
        MONTH,
        None,
    )
    .await;
    host(&db, "empty.example.com", "clearnet").await;
    let at = MONTH + 5 * 60_000;
    let id = |r: i32| RelayId(u32::try_from(r).unwrap());
    for r in [low, high, high] {
        coord.count_connection(id(r), t(at)).await.unwrap();
    }
    coord
        .pause_host(id(high), t(at), t(at + 60_000), 60)
        .await
        .unwrap();

    let new = canonical("wss://two.example.com/new").unwrap();
    let (_, status) = coord.url_host(&new, t(at)).await.unwrap().unwrap();
    assert_eq!(status.conns_full, Some(t(at + 3 * 60_000)));
    assert_eq!(status.refused_until, Some(t(at + 60_000)));
    assert_eq!(status.refused_wait, Some(60));
    let lowest = ("wss://two.example.com/a", RelayState::Active);
    let own = ("wss://two.example.com/b", RelayState::Dormant);
    for (url, (counts, state), conns) in [
        ("wss://two.example.com/new", lowest, 1),
        ("wss://two.example.com/b", own, 2),
    ] {
        let url = canonical(url).unwrap();
        let (row, _) = coord.url_host(&url, t(at)).await.unwrap().unwrap();
        let got = (row.url.as_str(), row.state, row.conns_full);
        assert_eq!(got, (counts, state, Some(t(at + conns * 300_000))), "{url}");
    }

    assert!(coord.count_url(&new, t(at + 1)).await.unwrap());
    let fulls = async || {
        let (row, host) = coord.url_host(&new, t(at + 2)).await.unwrap().unwrap();
        (row.conns_full, host.conns_full)
    };
    let four = (Some(t(at + 2 * 300_000)), Some(t(at + 4 * 60_000)));
    assert_eq!(fulls().await, four);
    assert!(coord.count_url(&new, t(at + 1)).await.unwrap());
    coord.give_back(&new).await.unwrap();
    assert_eq!(fulls().await, four);
    assert_eq!(
        host_rows(&db, h).await,
        [
            (low, Some(t(at + 60_000)), 3),
            (high, Some(t(at + 60_000)), 2)
        ]
    );
    assert_eq!(
        coord
            .pause_url(&new, t(at + 3), t(at + HOUR), 120)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        host_rows(&db, h).await,
        [(low, Some(t(at + HOUR)), 3), (high, Some(t(at + HOUR)), 2)]
    );

    // Race: two connections count the URL 10 times each at once, beside counts of the relay itself: no count is lost.
    let other = Coordination::connect(&db.postgres_url()).await.unwrap();
    async fn counts(coord: &Coordination, url: Option<&RelayUrl>, relay: RelayId, at: i64) {
        for i in 0..10 {
            match url {
                Some(url) => assert!(coord.count_url(url, t(at + i)).await.unwrap()),
                None => coord.count_connection(relay, t(at + i)).await.unwrap(),
            }
        }
    }
    tokio::join!(
        counts(&coord, Some(&new), id(low), at + 10),
        counts(&other, Some(&new), id(low), at + 10),
        counts(&other, None, id(low), at + 10),
    );
    let (_, status) = coord.url_host(&new, t(at + 30)).await.unwrap().unwrap();
    assert_eq!(
        (status.conns_day, status.conns_full),
        (35, Some(t(at + 34 * 60_000)))
    );

    let before: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM relay_status", &[])
        .await
        .unwrap()
        .get(0);
    for url in ["wss://unknown.example.com", "wss://empty.example.com/x"] {
        let url = canonical(url).unwrap();
        assert_eq!(coord.url_host(&url, t(at)).await.unwrap(), None, "{url}");
        assert!(!coord.count_url(&url, t(at)).await.unwrap(), "{url}");
        coord.give_back(&url).await.unwrap();
        assert_eq!(
            coord
                .pause_url(&url, t(at), t(at + HOUR), 60)
                .await
                .unwrap(),
            0,
            "{url}"
        );
    }
    let after: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM relay_status", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(after, before);
}

/// One `checks` row as a `VALUES` tuple of the columns of `CHECK_COLUMNS`.
#[allow(clippy::too_many_arguments)]
fn check(
    kind: &str,
    relay: u32,
    at: i64,
    method: u8,
    status: &str,
    reason: &str,
    http_status: Option<u16>,
    headers: (bool, bool),
    host_sockets: u16,
    auth: u8,
    last_at: Option<i64>,
) -> String {
    let null = |v: Option<String>| v.unwrap_or_else(|| "NULL".to_owned());
    format!(
        "('{kind}', {host}, {relay}, fromUnixTimestamp64Milli(toInt64({at})), {round}, 1, {method}, '{status}', \
         '{reason}', {http}, {retry}, {cf}, {host_sockets}, {auth}, {last})",
        host = relay + 1_000,
        round = if method < 128 { 9 } else { 0 },
        http = null(http_status.map(|s| s.to_string())),
        retry = if headers.0 { "'120'" } else { "NULL" },
        cf = if headers.1 { "'challenge'" } else { "NULL" },
        last = null(last_at.map(|l| format!("fromUnixTimestamp64Milli(toInt64({l}))"))),
    )
}

const CHECK_COLUMNS: &str = "type, host, relay_url_id, at, round, monitor, written_by, status, reason, http_status, \
                             retry_after, cf_mitigated, host_sockets, auth_challenge, last_at";

async fn insert_checks(db: &TempDb, rows: &[String]) {
    db.clickhouse()
        .query(&format!(
            "INSERT INTO checks ({CHECK_COLUMNS}) VALUES {}",
            rows.join(", ")
        ))
        .execute()
        .await
        .unwrap();
}

// Property: the evidence of `[from, to)` across a month boundary (two partitions of `checks`) is the `open` and
// `read` rows of both writers with `at` in it, the row at `from` in and the row at `to` out, and the `live` rows whose
// `[at, last_at]` overlaps it: one from before `from` into it is in, one that ends 1 ms before `from` is out, one with
// no `last_at` counts at `at`; other types are out; in `at` order, `open` before `read` at one time; each field as
// stored. Source of truth: the rows written here and docs/spec/census.md#health-evidence, by hand.
#[tokio::test]
async fn rows_by_time() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let from = MONTH - 2 * 60_000;
    let to = MONTH + 3 * 60_000;
    let none = (false, false);
    insert_checks(
        &db,
        &[
            check("open", 1, from - 1, 1, "ok", "", None, none, 0, 0, None),
            check("read", 1, from, 1, "ok", "", None, none, 0, 1, None),
            check("open", 1, from, 1, "ok", "", None, none, 0, 0, None),
            check(
                "open",
                2,
                MONTH - 1,
                128,
                "fail",
                "http",
                Some(503),
                (false, true),
                2,
                0,
                None,
            ),
            check(
                "read",
                3,
                MONTH,
                1,
                "fail",
                "auth-required",
                None,
                none,
                0,
                1,
                None,
            ),
            check(
                "open",
                4,
                to - 1,
                1,
                "fail",
                "timeout",
                None,
                (true, false),
                0,
                0,
                None,
            ),
            check("read", 4, to, 128, "ok", "", None, none, 0, 0, None),
            check(
                "live",
                5,
                from - 3 * 60_000,
                128,
                "ok",
                "",
                None,
                none,
                0,
                0,
                Some(from + 60_000),
            ),
            check(
                "live",
                6,
                from - 3 * 60_000,
                128,
                "ok",
                "",
                None,
                none,
                0,
                0,
                Some(from - 1),
            ),
            check("live", 7, to - 1, 128, "ok", "", None, none, 0, 0, None),
            check("live", 8, to, 128, "ok", "", None, none, 0, 0, Some(to + 1)),
            check("nip11", 9, MONTH, 1, "ok", "", None, none, 0, 0, None),
        ],
    )
    .await;
    let got: Vec<_> = census
        .census_rows(t(from), t(to))
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.relay.0, r.host, r.at_ms, r.round, r.writer, r.check))
        .collect();
    let open = |status, reason, http_status, retry_after, cf_mitigated, host_sockets| {
        Check::Open(Open {
            status,
            reason,
            http_status,
            retry_after,
            cf_mitigated,
            host_sockets,
        })
    };
    let ok = CheckStatus::Ok;
    let fail = CheckStatus::Fail;
    let want = vec![
        (
            5,
            1_005,
            from - 3 * 60_000,
            0,
            Writer::Collect,
            Check::Live {
                last_at_ms: from + 60_000,
            },
        ),
        (
            1,
            1_001,
            from,
            9,
            Writer::Census,
            open(ok, None, None, false, false, 0),
        ),
        (
            1,
            1_001,
            from,
            9,
            Writer::Census,
            Check::Read(Read {
                status: ok,
                reason: None,
                auth_challenge: true,
            }),
        ),
        (
            2,
            1_002,
            MONTH - 1,
            0,
            Writer::Collect,
            open(fail, Some(CheckReason::Http), Some(503), false, true, 2),
        ),
        (
            3,
            1_003,
            MONTH,
            9,
            Writer::Census,
            Check::Read(Read {
                status: fail,
                reason: Some(CheckReason::AuthRequired),
                auth_challenge: true,
            }),
        ),
        (
            4,
            1_004,
            to - 1,
            9,
            Writer::Census,
            open(fail, Some(CheckReason::Timeout), None, true, false, 0),
        ),
        (
            7,
            1_007,
            to - 1,
            0,
            Writer::Collect,
            Check::Live { last_at_ms: to - 1 },
        ),
    ];
    assert_eq!(got, want);
}

// Property: the longest `live` row that overlaps a range is in its evidence: a row from the first to the last ms of
// its 5 min bucket, read from that last ms on, so 299,999 ms before `from`; the row of the same bucket that ends 1 ms
// earlier is out, and so is the row of the bucket before, which ends at its own last ms. A bound nearer to `from`
// than one bucket would lose the first row. Source of truth: the rows written here and
// docs/spec/census.md#health-evidence (`at` and `last_at` of a `live` row lie in one 5 min UTC bucket), by hand.
#[tokio::test]
async fn live_row_of_a_whole_bucket() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let bucket = MONTH - 300_000;
    let from = bucket + 299_999;
    let none = (false, false);
    let live = |relay, at: i64, last_at: i64| {
        check(
            "live",
            relay,
            at,
            128,
            "ok",
            "",
            None,
            none,
            0,
            0,
            Some(last_at),
        )
    };
    insert_checks(
        &db,
        &[
            live(1, bucket, from),
            live(2, bucket, from - 1),
            live(3, bucket - 300_000, bucket - 1),
        ],
    )
    .await;
    let got: Vec<_> = census
        .census_rows(t(from), t(from + 1))
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.relay.0, r.at_ms, r.check))
        .collect();
    assert_eq!(got, [(1, bucket, Check::Live { last_at_ms: from })]);
}

/// A small generator with no outside state: the same rows at each run.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

// Property: a row that is there twice counts once in every read that counts rows, replays them, or takes the newest few:
// the evidence and the rounds, the canary counts, the open time, the write probe, the checks of a publication (kind
// 30166), and the `limited` rounds that the pages judge again. Each read has something to count here. Source of truth:
// docs/spec/data.md#equal-rows; the same reads before the second copy, and hand counts of three of them.
#[tokio::test]
async fn a_row_that_is_there_twice_counts_once() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let now = MONTH + DAY;
    // 24 rounds of 5 min. In each one failed census check beside a socket that delivers, one that is
    // answered, and every third time a write and its read-back.
    let at = |n: &str| format!("fromUnixTimestamp64Milli({MONTH} + number * 300000 + {n})");
    for sql in [
        format!(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status) \
             SELECT number + 1, 1, {}, {}, 'ok', 'ok' FROM numbers(24)",
            at("0"),
            at("300000")
        ),
        format!(
            "INSERT INTO checks (type, host, relay_url_id, at, monitor, written_by, status, reason) \
             SELECT 'open', 1001, 1, {}, 1, 1, 'fail', 'timeout' FROM numbers(24)",
            at("1000")
        ),
        format!(
            "INSERT INTO checks (type, host, relay_url_id, at, monitor, written_by, status, last_at) \
             SELECT 'live', 1001, 1, {}, 1, 128, 'ok', {} FROM numbers(24)",
            at("0"),
            at("299000")
        ),
        format!(
            "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, written_by, status, ms) \
             SELECT arrayJoin(['open', 'read']), 1002, 2, {}, number + 1, 1, 1, 'ok', number * number FROM numbers(24)",
            at("2000")
        ),
        format!(
            "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, written_by, status, probe_event) \
             SELECT arrayJoin(['write', 'retained']), 1002, 2, {}, number + 1, 1, 1, 'ok', \
                    toFixedString(toString(number), 32) FROM numbers(24) WHERE number % 3 = 0",
            at("3000")
        ),
    ] {
        db.clickhouse().query(&sql).execute().await.unwrap();
    }
    let of = [1, 2].map(RelayId);
    let read = async || {
        let (from, to) = (t(MONTH), t(now));
        let canary = census.canary_counts(from, to).await.unwrap();
        let writes = census.writes_since(from).await.unwrap();
        let limited = limited_rounds(&census, &of.into(), now).await.unwrap();
        assert_eq!(canary.iter().map(|c| c.rows).sum::<u64>(), 24);
        assert_eq!((writes.ok, limited.rounds), (8, 24));
        let evidence = census.census_rows(from, to).await.unwrap();
        let rounds = census.rounds(from, to).await.unwrap();
        let open = census.open_p50_since(&[of], from).await.unwrap();
        let probe = census.probe_rows(from).await.unwrap();
        assert_eq!((evidence.len(), rounds.len(), probe.len()), (96, 24, 16));
        let of = [(RelayId(2), 1002)];
        let published = census.published_facts(&of, from, &[]).await.unwrap().checks;
        assert!(published.len() >= 48);
        format!("{evidence:?} {rounds:?} {open:?} {probe:?} {published:?}")
    };
    let once = read().await;
    // One round more often than the others, so that a median that counts it twice moves.
    for sql in [
        "INSERT INTO rounds SELECT * FROM rounds",
        "INSERT INTO checks SELECT * FROM checks WHERE type != 'open' OR ms IS NULL OR ms > 200",
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    assert_eq!(read().await, once);
}

// Property: over census and collect `read` rows of 8 days on 12 relays of 10 hosts, with `open` rows beside them,
// `canary_counts` of the last 7 days equals the test's own `GROUP BY` (relay, host, status, reason, auth_challenge) of
// the census `read` rows inside them; collect's rows and `open` rows never count. `rounds` gives the rounds whose
// slice overlaps its range, in round order, with each field as stored. Source of truth: the counts made here in Rust
// from the generated rows; the rounds written here, by hand.
#[tokio::test]
async fn canary_and_rounds() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let end = MONTH + 8 * DAY;
    let from = end - 7 * DAY;
    let statuses = ["ok", "fail", "unknown"];
    let reasons = ["", "timeout", "auth-required", "rate-limited"];
    let mut rng = Lcg(7);
    let mut rows = Vec::new();
    let mut want: BTreeMap<(u32, u32, &str, &str, u8), u64> = BTreeMap::new();
    for i in 0..2_000_u32 {
        // 12 relays on 10 hosts: relays 10 and 11 share the hosts of 0 and 1.
        let relay = u32::try_from(rng.next(12)).unwrap();
        let host = 1_000 + relay % 10;
        let at =
            MONTH + i64::try_from(rng.next(8 * 24 * 60)).unwrap() * 60_000 + i64::from(i % 1_000);
        let method = if rng.next(4) == 0 { 128 } else { 1 };
        let kind = if rng.next(5) == 0 { "open" } else { "read" };
        let status = statuses[usize::try_from(rng.next(3)).unwrap()];
        let reason = reasons[usize::try_from(rng.next(4)).unwrap()];
        let auth = u8::try_from(rng.next(2)).unwrap();
        rows.push(format!(
            "('{kind}', {host}, {relay}, fromUnixTimestamp64Milli(toInt64({at})), 3, 1, {method}, '{status}', \
             '{reason}', NULL, NULL, NULL, 0, {auth}, NULL)"
        ));
        if kind == "read" && method < 128 && (from..end).contains(&at) {
            *want.entry((relay, host, status, reason, auth)).or_default() += 1;
        }
    }
    insert_checks(&db, &rows).await;
    let got: Vec<_> = census.canary_counts(t(from), t(end)).await.unwrap();
    let word = |r: &str| -> Option<CheckReason> {
        (!r.is_empty())
            .then(|| serde_json::from_value(serde_json::Value::String(r.to_owned())).unwrap())
    };
    let status = |s: &str| -> CheckStatus {
        serde_json::from_value(serde_json::Value::String(s.to_owned())).unwrap()
    };
    let want: Vec<CanaryCount> = want
        .into_iter()
        .map(|((relay, host, s, r, auth), rows)| CanaryCount {
            relay: RelayId(relay),
            host,
            status: status(s),
            reason: word(r),
            auth_challenge: auth == 1,
            rows,
        })
        .collect();
    assert_eq!(got.len(), want.len());
    assert_eq!(
        got.iter().map(|c| c.rows).sum::<u64>(),
        want.iter().map(|c| c.rows).sum::<u64>()
    );
    let key = |c: &CanaryCount| {
        (
            c.relay,
            c.host,
            format!("{:?}", c.status),
            format!("{:?}", c.reason),
            c.auth_challenge,
            c.rows,
        )
    };
    let mut got_keys: Vec<_> = got.iter().map(key).collect();
    let mut want_keys: Vec<_> = want.iter().map(key).collect();
    got_keys.sort();
    want_keys.sort();
    assert_eq!(got_keys, want_keys);

    // Rounds of 5 min; the range [MONTH, MONTH + 10 min) overlaps rounds 2 (ends at MONTH + 1 ms), 3 and 4, not 1
    // (ends at MONTH) or 5 (starts at its end).
    let five = 5 * 60_000;
    let mut values = Vec::new();
    for (round, start) in [
        (1, MONTH - five),
        (2, MONTH - five + 1),
        (3, MONTH + 1),
        (4, MONTH + five),
        (5, MONTH + 2 * five),
    ] {
        let (canary, status, families, asn) = if round == 3 {
            ("fail", "unknown", "v4", "NULL")
        } else {
            ("ok", "ok", "v4v6", "64500")
        };
        values.push(format!(
            "({round}, 1, fromUnixTimestamp64Milli(toInt64({start})), fromUnixTimestamp64Milli(toInt64({})), \
             '{canary}', '{status}', 12, '{families}', 'u0', {asn})",
            start + five
        ));
    }
    db.clickhouse()
        .query(&format!(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage, \
             vantage_asn) VALUES {}",
            values.join(", ")
        ))
        .execute()
        .await
        .unwrap();
    let got: Vec<_> = census
        .rounds(t(MONTH), t(MONTH + 2 * five))
        .await
        .unwrap()
        .into_iter()
        .map(|r| {
            (
                r.round,
                r.started_ms,
                r.finished_ms,
                r.canary_ok,
                r.unknown,
                r.subjects,
                r.v4,
                r.v6,
                r.vantage,
                r.vantage_asn,
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (
                2,
                MONTH - five + 1,
                MONTH + 1,
                true,
                false,
                12,
                true,
                true,
                "u0".to_owned(),
                Some(64_500)
            ),
            (
                3,
                MONTH + 1,
                MONTH + five + 1,
                false,
                true,
                12,
                true,
                false,
                "u0".to_owned(),
                None
            ),
            (
                4,
                MONTH + five,
                MONTH + 2 * five,
                true,
                false,
                12,
                true,
                true,
                "u0".to_owned(),
                Some(64_500)
            ),
        ]
    );
}

// Property: the version of the document of a relay is the one that its newest `nip11` row with a document names, also
// after a failed check, and a relay with none has no version; a stored document has the size of its body only when
// older rules made its facts, of its newest row, and each body reads back whole. A list of more relays and documents than one statement takes gives the same answer.
// Source of truth: docs/spec/census.md#check-result (`docs`); the rows written here by hand.
#[tokio::test]
async fn documents() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    // (relay, type, method, status, at, document).
    let row = |(relay, kind, method, status, at, doc): (u32, &str, u8, &str, i64, u8)| {
        let doc = match doc {
            0 => "NULL, NULL, 0".to_owned(),
            n => format!("unhex(repeat('{n:02x}', 32)), unhex(repeat('f{n:x}', 32)), {n}"),
        };
        format!(
            "('{kind}', 1, {relay}, fromUnixTimestamp64Milli(toInt64({at})), {method}, '{status}', {doc})"
        )
    };
    let rows = [
        (1, "open", 1, "ok", MONTH - 2_000, 0),
        (1, "nip11", 1, "ok", MONTH - 1_000, 1),
        (1, "open", 1, "ok", MONTH + HOUR, 0),
        (1, "nip11", 1, "ok", MONTH + HOUR + 20_000, 2),
        (1, "open", 128, "ok", MONTH + 2 * HOUR, 0),
        (2, "open", 1, "fail", MONTH + HOUR, 0),
        (2, "nip11", 1, "ok", MONTH + HOUR, 3),
        (2, "nip11", 1, "fail", MONTH + 2 * HOUR, 0),
        (2, "open", 1, "ok", MONTH + 3 * HOUR, 0),
        (3, "open", 1, "ok", MONTH + HOUR, 0),
        (3, "nip11", 1, "skip", MONTH + 2 * HOUR, 0),
        (4, "nip11", 1, "fail", MONTH + HOUR, 0),
        (5, "nip11", 1, "ok", MONTH - 1, 1),
    ];
    let columns = "type, host, relay_url_id, at, written_by, status, doc, doc_norm, rule_version";
    let insert = |table: &str, rows: Vec<String>| {
        let sql = format!("INSERT INTO {table} VALUES {}", rows.join(", "));
        db.clickhouse().query(&sql).execute()
    };
    let checks = format!("checks ({columns})");
    insert(&checks, rows.map(row).into()).await.unwrap();
    let doc = |n: u8, first_at: i64, version: u8| {
        format!(
            "(unhex(repeat('{n:02x}', 32)), 'body {n}', fromUnixTimestamp64Milli(toInt64({first_at})), '', {version})"
        )
    };
    let docs = vec![doc(1, MONTH, 0), doc(2, MONTH, 0)];
    insert("docs", docs).await.unwrap();
    insert("docs", vec![doc(2, MONTH, 1)]).await.unwrap();

    let relays: Vec<(RelayId, u32)> = (1..=12_000).map(|r| (RelayId(r), 1)).collect();
    let version = |n: u8| DocVersion {
        doc: [n; 32],
        doc_norm: [0xF0 + n; 32],
        rule_version: n,
    };
    assert_eq!(
        store.doc_versions(&relays).await.unwrap(),
        [
            (RelayId(1), version(2)),
            (RelayId(2), version(3)),
            (RelayId(5), version(1))
        ]
    );
    assert_eq!(store.doc_versions(&[]).await.unwrap(), []);

    let mut keys: Vec<[u8; 32]> = (0..5_000u32)
        .map(|n| {
            let mut key = [0xEE; 32];
            key[..4].copy_from_slice(&n.to_be_bytes());
            key
        })
        .collect();
    keys.extend([[1; 32], [2; 32], [3; 32]]);
    let mut stored = store.stored_docs(&keys, 1).await.unwrap();
    stored.sort_by_key(|d| d.sha256);
    let of = |n: u8, rule_version, old_bytes| StoredDoc {
        sha256: [n; 32],
        first_at_ms: MONTH,
        rule_version,
        old_bytes,
    };
    assert_eq!(stored, [of(1, 0, Some(6)), of(2, 1, None)]);
    let mut bodies = store.doc_bodies(&keys).await.unwrap();
    bodies.sort();
    let of = |n: u8| ([n; 32], format!("body {n}"));
    assert_eq!(bodies, [of(1), of(2)]);
}

// Property: a stored URL that the URL rules do not give back unchanged (written by a hand, or under older rules)
// fails only its relay: `census_relays` gives the other relays and names that one by id in `refused`. A relay id
// below 0 cannot be a `RelayId` and is not read. Source of truth: the rows written here.
#[tokio::test]
async fn refused_url_fails_only_its_relay() {
    let db = TempDb::new().await;
    let census = db.store_as("census").await;
    let h = host(&db, "relay.example.com", "clearnet").await;
    let before = relay(
        &db,
        "wss://relay.example.com/a",
        Some(h),
        "clearnet",
        "active",
        "up",
        MONTH,
        None,
    )
    .await;
    let bad = relay(
        &db,
        "wss://relay.example.com//nostr/./v1/",
        Some(h),
        "clearnet",
        "active",
        "up",
        MONTH,
        None,
    )
    .await;
    let after = relay(
        &db,
        "wss://relay.example.com/b",
        Some(h),
        "clearnet",
        "dormant",
        "unknown",
        MONTH,
        None,
    )
    .await;
    db.postgres()
        .execute(
            "INSERT INTO relay_url (id, url, norm_version, host, network, state, state_at, discovered_at, \
               discovered_source) OVERRIDING SYSTEM VALUE \
             VALUES (-7, 'wss://relay.example.com/n', 1, $1, 'clearnet', 'active', now(), now(), 'operator')",
            &[&h],
        )
        .await
        .unwrap();
    let got = census.census_relays().await.unwrap();
    let ids: Vec<u32> = got.relays.iter().map(|r| r.id.0).collect();
    let id = |r: i32| u32::try_from(r).unwrap();
    assert_eq!(ids, [id(before), id(after)]);
    assert_eq!(got.refused, [RelayId(id(bad))]);
}

// Property: the last `open`, `nip11`, `http`, `dns` and `ssl` check of each subject since a time, by its own key (relay,
// host, host and port), its skips too, without an `unknown` check, a row of collect and an older one, and without an
// `open` or a `nip11` that the pause of the host skipped;
// and `Periodic::of` of a row says the same as the read. Of certificates and addresses only those stored come back, an
// address by its edition, over more keys than one statement takes. Source of truth: the rows written here.
#[tokio::test]
async fn periodic_checks_and_stored_content() {
    let db = TempDb::new().await;
    let store = db.store_as("census").await;
    let insert = |table: &'static str, rows: String| {
        let ch = db.clickhouse();
        async move {
            ch.query(&format!("INSERT INTO {table} VALUES {rows}"))
                .execute()
                .await
        }
    };
    let row = |kind: &str,
               host: u32,
               relay: u32,
               port: u16,
               at: i64,
               method: u8,
               status: &str,
               reason: &str| {
        format!(
            "('{kind}', {host}, {relay}, {port}, fromUnixTimestamp64Milli(toInt64({at})), {method}, '{status}', '{reason}')"
        )
    };
    let rows = [
        row("http", 1, 5, 0, MONTH, 1, "ok", ""),
        row("http", 1, 5, 0, MONTH + 9, 1, "skip", "dependency"),
        row("http", 1, 5, 0, MONTH + 10, 1, "skip", "monitor"),
        row("http", 1, 6, 0, MONTH - 1, 1, "ok", ""),
        row("dns", 1, 0, 0, MONTH + 1, 1, "fail", "dns"),
        row("dns", 1, 0, 0, MONTH + 2, 1, "unknown", "monitor"),
        row("dns", 2, 0, 0, MONTH + 2, 128, "ok", ""),
        row("ssl", 1, 0, 443, MONTH + 3, 1, "fail", "tls"),
        row("ssl", 1, 0, 8443, MONTH + 4, 1, "ok", ""),
        row("ssl", 1, 0, 8443, MONTH + 5, 1, "skip", "monitor"),
        row("ssl", 1, 0, 80, MONTH + 5, 1, "skip", "not-applicable"),
        row("open", 1, 5, 0, MONTH + 6, 1, "fail", "timeout"),
        row("open", 1, 5, 0, MONTH + 7, 1, "skip", "monitor"),
        row("open", 1, 5, 0, MONTH + 8, 128, "ok", ""),
        row("nip11", 1, 5, 0, MONTH + 6, 1, "skip", "not-applicable"),
        row("nip11", 1, 5, 0, MONTH + 7, 1, "skip", "monitor"),
        row("nip11", 1, 6, 0, MONTH + 7, 1, "skip", "monitor"),
    ];
    insert(
        "checks (type, host, relay_url_id, port, at, written_by, status, reason)",
        rows.join(", "),
    )
    .await
    .unwrap();
    assert_eq!(
        store.periodic_checks(t(MONTH)).await.unwrap(),
        [
            (Periodic::Open(5), MONTH + 6),
            (Periodic::Nip11(5), MONTH + 6),
            (Periodic::Http(5), MONTH + 10),
            (Periodic::Dns(1), MONTH + 1),
            (Periodic::Ssl(1, 80), MONTH + 5),
            (Periodic::Ssl(1, 443), MONTH + 3),
            (Periodic::Ssl(1, 8443), MONTH + 4),
        ]
    );
    let made = |kind, status, reason| {
        let mut row = CheckRow::new(kind, 1, 5, MONTH, status);
        (row.reason, row.port) = (reason, 443);
        Periodic::of(&row)
    };
    let monitor = Some(CheckReason::Monitor);
    for (kind, want) in [
        (CheckKind::Http, Periodic::Http(5)),
        (CheckKind::Dns, Periodic::Dns(1)),
        (CheckKind::Ssl, Periodic::Ssl(1, 443)),
    ] {
        assert_eq!(made(kind, CheckStatus::Ok, None), Some(want));
        assert_eq!(
            made(kind, CheckStatus::Fail, Some(CheckReason::Tls)),
            Some(want)
        );
        assert_eq!(
            made(kind, CheckStatus::Skip, Some(CheckReason::NotApplicable)),
            Some(want)
        );
        // Of these three an `ssl` alone goes to the relay, so this installation can hold it back.
        let held = (kind != CheckKind::Ssl).then_some(want);
        assert_eq!(made(kind, CheckStatus::Skip, monitor), held);
        assert_eq!(made(kind, CheckStatus::Unknown, monitor), None);
    }
    for (kind, want) in [
        (CheckKind::Open, Periodic::Open(5)),
        (CheckKind::Nip11, Periodic::Nip11(5)),
    ] {
        let failed = Some(CheckReason::Timeout);
        assert_eq!(made(kind, CheckStatus::Fail, failed), Some(want));
        assert_eq!(made(kind, CheckStatus::Skip, monitor), None);
        assert_eq!(made(kind, CheckStatus::Unknown, monitor), None);
    }
    assert_eq!(made(CheckKind::Read, CheckStatus::Ok, None), None);

    insert(
        "certs (fingerprint, der)",
        format!("(unhex('{}'), 'x')", "07".repeat(32)),
    )
    .await
    .unwrap();
    insert(
        "ip_info (ip, edition)",
        "('::ffff:192.0.2.1', 'A 2027-01-20'), ('2001:db8::1', 'A 2027-02-20')".to_owned(),
    )
    .await
    .unwrap();
    let mut keys: Vec<[u8; 32]> = (0..3_000u32)
        .map(|n| {
            let mut key = [0xEE; 32];
            key[..4].copy_from_slice(&n.to_be_bytes());
            key
        })
        .collect();
    keys.push([7; 32]);
    assert_eq!(store.stored_certs(&keys).await.unwrap(), [[7; 32]]);
    let ips: Vec<Ipv6Addr> = ["::ffff:192.0.2.1", "::ffff:192.0.2.2", "2001:db8::1"]
        .map(|ip| ip.parse().unwrap())
        .to_vec();
    let first = store.stored_ip_info("A 2027-01-20", &ips).await.unwrap();
    assert_eq!(first, [ips[0]]);
    let second = store.stored_ip_info("A 2027-02-20", &ips).await.unwrap();
    assert_eq!(second, [ips[2]]);
    assert_eq!(
        store.stored_ip_info("B", &ips).await.unwrap(),
        Vec::<Ipv6Addr>::new()
    );
}
