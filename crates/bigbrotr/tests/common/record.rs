//! The registry, the census rows and a part of the record for the tests of `event` and `relay`, written as SQL rows
//! by the admin user of a test database: the tests state their expected answers from these values and the rules of the
//! spec, never from a lookup. `tests/read.rs` and the tests of `src/relay/` use it (`#[path]`).
#![allow(dead_code, clippy::unwrap_used, clippy::panic)]

use bigbrotr_store::testkit::TempDb;

pub(crate) const MIN: i64 = 60_000;
pub(crate) const HOUR: i64 = 60 * MIN;
pub(crate) const DAY: i64 = 24 * HOUR;
/// The slice of one census round (docs/spec/census.md#canary).
pub(crate) const SLICE: i64 = 5 * MIN;

/// The wall clock in Unix ms: the commands read at it.
pub(crate) fn now_ms() -> i64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    i64::try_from(since.as_millis()).unwrap()
}

/// A test database whose dictionary `relay_of_url_now` loads: the user `canon_loader` of docs/spec/security.md#secrets, which the
/// dictionary logs in as, made by SQL with its one grant on the map table of this database (an installation defines
/// it in `deploy/clickhouse/users.d`).
pub(crate) async fn database() -> TempDb {
    let db = TempDb::new().await;
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", db.name()),
        format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    db
}

/// A ClickHouse string literal.
pub(crate) fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// A PostgreSQL string literal.
fn pq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn opt<T: ToString>(v: Option<T>) -> String {
    v.map_or("NULL".to_owned(), |v| v.to_string())
}

fn ts(ms: i64) -> String {
    format!("to_timestamp({ms}::float8 / 1000)")
}

pub(crate) fn ch_ms(ms: i64) -> String {
    format!("fromUnixTimestamp64Milli(toInt64({ms}))")
}

pub(crate) async fn pg(db: &TempDb, sql: &str) {
    db.postgres()
        .batch_execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

pub(crate) async fn ch(db: &TempDb, sql: &str) {
    db.clickhouse()
        .query_raw(sql)
        // the queue of asynchronous inserts keeps a row for up to 200 ms, and a fixture has hundreds of inserts
        .with_setting("async_insert", "0")
        .execute()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// The day job has closed the insert day `day` for every table that the query core reads.
#[allow(dead_code)]
pub(crate) async fn closed(db: &TempDb, day: u64) {
    ch(
        db,
        &format!(
            "INSERT INTO derived_state (tbl, done_insert_day, epoch, map_version, kept_months, state, updated) \
             SELECT arrayJoin(['active_authors', 'arrival_spread', 'author_cohort', 'author_counts', 'author_dist', 'author_kind', \
               'author_relay', 'author_volume_month', 'cited_day', 'coverage_month', 'coverage_span', 'current', \
               'delay_first', 'deletion', 'deletion_compliance', 'deletion_log', 'holder_month', 'id_checks', 'kind_day', 'list_span', \
               'no_holder_left', 'overlap', 'relay_census_day', 'relay_day', 'relay_declared', 'relay_kind_month', 'relay_list', 'relay_reach', 'relay_span', \
               'replication', 'replication_month', 'seen_day', 'seen_only_here', 'selective_absence', \
               'selective_absence_author', 'write_relay_span', 'zap_month', 'zap_signer_month']), {day}, 1, max(version), [], 'ok', now64(3) \
             FROM relay_of_url"
        ),
    )
    .await;
}

/// One relay of the registry, on the host `host`, whose name is the host of its URL.
#[derive(Clone, Debug)]
pub(crate) struct R {
    pub(crate) id: u32,
    pub(crate) url: String,
    pub(crate) host: u32,
    pub(crate) state: &'static str,
    pub(crate) health: &'static str,
}

impl R {
    pub(crate) fn active(id: u32, url: &str, host: u32, health: &'static str) -> R {
        R {
            id,
            url: url.to_owned(),
            host,
            state: "active",
            health,
        }
    }

    fn host_name(&self) -> String {
        let rest = self.url.split_once("://").unwrap().1;
        rest.split(['/', ':']).next().unwrap().to_owned()
    }
}

/// Writes `relays` into PostgreSQL (hosts, relays, discovered 40 days before `now`) and their copies into ClickHouse
/// (`hosts`, `relays`), then reloads the relay map.
pub(crate) async fn registry(db: &TempDb, relays: &[R], now: i64) {
    let mut hosts: Vec<(u32, String)> = relays.iter().map(|r| (r.host, r.host_name())).collect();
    hosts.sort();
    hosts.dedup_by_key(|h| h.0);
    let rows: Vec<String> = hosts
        .iter()
        .map(|(id, name)| format!("({id}, {}, 'clearnet')", quote(name)))
        .collect();
    ch(
        db,
        &format!(
            "INSERT INTO hosts (id, name, network) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
    let rows: Vec<String> = hosts
        .iter()
        .map(|(id, name)| format!("({id}, {}, 'clearnet')", pq(name)))
        .collect();
    let mut sql = format!(
        "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES {};",
        rows.join(", ")
    );
    for r in relays {
        sql.push_str(&format!(
            "INSERT INTO relay_url (id, url, norm_version, host, network, state, health, health_until, state_at, discovered_at, \
               discovered_source) OVERRIDING SYSTEM VALUE \
             VALUES ({}, {}, 1, {}, 'clearnet', '{}', '{}', {}, {}, {}, 'seed');",
            r.id,
            pq(&r.url),
            r.host,
            r.state,
            r.health,
            ts(now + DAY),
            ts(now - 30 * DAY),
            ts(now - 40 * DAY),
        ));
    }
    pg(db, &sql).await;
    let rows: Vec<String> = relays
        .iter()
        .map(|r| {
            format!(
                "({}, {}, 'clearnet', {}, 1, 0, {}, 'seed')",
                r.id,
                quote(&r.url),
                r.host,
                ch_ms(now - 40 * DAY)
            )
        })
        .collect();
    ch(
        db,
        &format!(
            "INSERT INTO relay_urls (id, url, network, host, norm_version, secret_path, discovered_at, \
             discovered_source) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
    ch(
        db,
        &format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    )
    .await;
}

/// The status row of collect of `relay`, written at `at`, with its run of refusals.
pub(crate) async fn status(
    db: &TempDb,
    relay: u32,
    (socket, at): (&str, i64),
    refused_since: Option<i64>,
    refused_until: Option<i64>,
) {
    pg(
        db,
        &format!(
            "INSERT INTO relay_status (relay_url_id, at, socket, refused_until, refused_since, attempts) \
             VALUES ({relay}, {}, '{socket}', {}, {}, 0)",
            ts(at),
            refused_until.map_or("NULL".to_owned(), ts),
            refused_since.map_or("NULL".to_owned(), ts),
        ),
    )
    .await;
}

/// One `checks` row; the builders set what a test needs, the rest is as the writer of `kind` leaves it.
#[derive(Clone, Debug)]
pub(crate) struct Chk {
    pub(crate) kind: &'static str,
    pub(crate) host: u32,
    pub(crate) relay: u32,
    pub(crate) at: i64,
    pub(crate) round: u32,
    pub(crate) method: u8,
    pub(crate) status: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) http: Option<u16>,
    pub(crate) ms: Option<u32>,
    pub(crate) host_sockets: u16,
    /// The address of an `open`, IPv4 or IPv6.
    pub(crate) ip: Option<&'static str>,
    /// The provider of the CDN range of `ip`, or empty.
    pub(crate) cdn: &'static str,
    pub(crate) retry_after: Option<&'static str>,
    pub(crate) cf_mitigated: Option<&'static str>,
    pub(crate) server: Option<&'static str>,
    pub(crate) events: Option<u32>,
    pub(crate) last_at: Option<i64>,
}

impl Chk {
    /// A census row (`census-v1`) of round `at / SLICE`.
    pub(crate) fn census(
        kind: &'static str,
        relay: u32,
        host: u32,
        at: i64,
        status: &'static str,
    ) -> Chk {
        Chk {
            kind,
            host,
            relay,
            at,
            round: u32::try_from(at / SLICE).unwrap(),
            method: 1,
            status,
            reason: "",
            http: None,
            ms: None,
            host_sockets: 0,
            ip: None,
            cdn: "",
            retry_after: None,
            cf_mitigated: None,
            server: None,
            events: None,
            last_at: None,
        }
    }

    /// A `live` row of collect (`collect-v1`, round 0): its socket got answers from `at` to `last_at`.
    pub(crate) fn live(relay: u32, host: u32, at: i64, last_at: i64) -> Chk {
        Chk {
            round: 0,
            method: 128,
            last_at: Some(last_at),
            events: Some(3),
            ..Chk::census("live", relay, host, at, "ok")
        }
    }

    pub(crate) fn reason(mut self, reason: &'static str) -> Chk {
        self.reason = reason;
        self
    }

    pub(crate) fn http(mut self, status: u16) -> Chk {
        self.reason = "http";
        self.http = Some(status);
        self
    }

    pub(crate) fn ms(mut self, ms: u32) -> Chk {
        self.ms = Some(ms);
        self
    }

    fn value(&self) -> String {
        let text = |v: Option<&str>| v.map_or("NULL".to_owned(), quote);
        format!(
            "('{}', {}, {}, {}, {}, 1, {}, '{}', '{}', {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
            self.kind,
            self.host,
            self.relay,
            ch_ms(self.at),
            self.round,
            self.method,
            self.status,
            self.reason,
            opt(self.http),
            opt(self.ms),
            self.host_sockets,
            self.ip
                .map_or("NULL".to_owned(), |ip| format!("toIPv6('{ip}')")),
            quote(self.cdn),
            text(self.retry_after),
            text(self.cf_mitigated),
            text(self.server),
            opt(self.events),
            self.last_at.map_or("NULL".to_owned(), ch_ms),
        )
    }
}

/// An answered check of the census at `at`: `open` and `read` ok.
pub(crate) fn answered(relay: u32, host: u32, at: i64) -> [Chk; 2] {
    [
        Chk::census("open", relay, host, at, "ok").ms(100),
        Chk {
            events: Some(1),
            ..Chk::census("read", relay, host, at, "ok").ms(150)
        },
    ]
}

/// A refused `open` of the census at `at`: HTTP `http` on the upgrade, then the `read` that it skips.
pub(crate) fn refused_round(relay: u32, host: u32, at: i64, http: u16) -> [Chk; 2] {
    [
        Chk::census("open", relay, host, at, "fail").http(http),
        Chk::census("read", relay, host, at, "skip").reason("dependency"),
    ]
}

pub(crate) async fn checks(db: &TempDb, rows: &[Chk]) {
    for chunk in rows.chunks(500) {
        let values: Vec<String> = chunk.iter().map(Chk::value).collect();
        ch(
            db,
            &format!(
                "INSERT INTO checks (type, host, relay_url_id, at, round, monitor, written_by, status, reason, http_status, ms, \
                   host_sockets, ip, cdn, retry_after, cf_mitigated, server, events, last_at) VALUES {}",
                values.join(", ")
            ),
        )
        .await;
    }
}

/// The census rounds of every 5-min slice of `[from, to)`, numbered `at / SLICE`, all `ok`.
pub(crate) async fn rounds(db: &TempDb, from: i64, to: i64) {
    let first = from - from.rem_euclid(SLICE);
    let n = (to - first + SLICE - 1) / SLICE;
    ch(
        db,
        &format!(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage, \
               vantage_asn) \
             SELECT toUInt32(intDiv(t, {SLICE})), 1, fromUnixTimestamp64Milli(t), \
                    fromUnixTimestamp64Milli(t + {SLICE}), 'ok', 'ok', 1, 'v4v6', 'u0', 24940 \
             FROM (SELECT toInt64({first} + number * {SLICE}) AS t FROM numbers({n}))"
        ),
    )
    .await;
}

/// A 64-hex id or key from a number: distinct numbers give distinct values, and distinct first 8 bytes.
pub(crate) fn hex_of(tag: u8, n: u64) -> String {
    format!(
        "{:016x}{tag:02x}{}",
        n.wrapping_mul(0x9e37_79b9_7f4a_7c15),
        "ab".repeat(23)
    )
}

/// One `full` event: its body row, its rows in `ids`, `by_author` and `by_time`, inserted on the day of `created_at`.
#[derive(Clone, Debug)]
pub(crate) struct Ev {
    pub(crate) id: String,
    pub(crate) pubkey: String,
    pub(crate) kind: u16,
    pub(crate) created_at: u64,
    pub(crate) tags: Vec<Vec<String>>,
    pub(crate) content: String,
}

impl Ev {
    pub(crate) fn insert_day(&self) -> u64 {
        self.created_at / 86_400
    }
}

pub(crate) async fn event(db: &TempDb, e: &Ev) {
    let tags: Vec<String> = e
        .tags
        .iter()
        .map(|t| {
            format!(
                "[{}]",
                t.iter().map(|v| quote(v)).collect::<Vec<_>>().join(", ")
            )
        })
        .collect();
    ch(
        db,
        &format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES \
             ({}, unhex('{}'), {}, unhex('{}'), unhex(repeat('{}', 2)), [{}], {}, {}, 'full', {})",
            e.kind,
            e.pubkey,
            e.created_at,
            e.id,
            e.id,
            tags.join(", "),
            quote(&e.content),
            e.content.len(),
            e.insert_day()
        ),
    )
    .await;
    let only = format!("WHERE id = unhex('{}')", e.id);
    ch(
        db,
        &format!(
            "INSERT INTO ids SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events \
             {only}"
        ),
    )
    .await;
    ch(
        db,
        &format!(
            "INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events \
             {only}"
        ),
    )
    .await;
    ch(
        db,
        &format!(
            "INSERT INTO by_time SELECT kind, created_at, substring(id, 1, 8), substring(pubkey, 1, 4) FROM events \
             {only}"
        ),
    )
    .await;
    // the rows of docs/spec/data.md#locators: one of each tag with a one-letter name and a value
    ch(
        db,
        &format!(
            "INSERT INTO tags SELECT t[1], t[2], created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4) \
             FROM events ARRAY JOIN tags AS t {only} AND length(t) >= 2 AND match(t[1], '^[a-zA-Z]$')"
        ),
    )
    .await;
}

/// `e` came here in the batch that ended at `batch`, in ms.
pub(crate) async fn came(db: &TempDb, e: &Ev, batch: i64) {
    ch(
        db,
        &format!(
            "INSERT INTO by_arrival SELECT {batch}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
             FROM events WHERE id = unhex('{}')",
            e.id
        ),
    )
    .await;
    pg(
        db,
        &format!(
            "INSERT INTO batch VALUES ({batch}, 'live', {}, {}, 0, 0)",
            ts(batch),
            batch.div_euclid(DAY)
        ),
    )
    .await;
}

/// `e` appeared on `relay` at `noticed`, live.
pub(crate) async fn change(db: &TempDb, e: &Ev, relay: u32, noticed: i64) {
    ch(
        db,
        &format!(
            "INSERT INTO copy_changes (created_at, id, relay_url_id, method, first, kind) VALUES \
             ({}, unhex('{}'), {relay}, 'live', ({}, {}, ''), {})",
            e.created_at,
            e.id,
            noticed.div_euclid(DAY),
            ch_ms(noticed),
            e.kind
        ),
    )
    .await;
}

/// A reading by `req` of every kind of `relay`, for the seconds `[t_from, t_to)`, which ended at `ended` after an hour:
/// it read them all and got 12 events, or the relay refused with the word `refused` and it read none.
pub(crate) async fn reading(
    db: &TempDb,
    relay: u32,
    (t_from, t_to): (u64, u64),
    ended: i64,
    refused: Option<&str>,
) {
    let (reached, outcome, received) = match refused {
        None => (t_from, "complete", 12),
        Some(_) => (t_to, "refused", 0),
    };
    ch(
        db,
        &format!(
            "INSERT INTO readings (relay_url_id, started_at, looks_at, with_auth, kinds, created_from, created_to, read_back_to, ended_at, outcome, \
               reason, events_received, insert_day) \
             VALUES ({relay}, {}, 'past', false, [(0, 65535)], {t_from}, {t_to}, {reached}, {}, '{outcome}', '{}', \
               {received}, {})",
            ch_ms(ended - HOUR),
            ch_ms(ended),
            refused.unwrap_or_default(),
            ended.div_euclid(DAY)
        ),
    )
    .await;
}

/// `YYYY-MM-DD` of the UTC day of `ms` (the civil calendar from days, H. Hinnant, "chrono-Compatible Low-Level Date
/// Algorithms", `civil_from_days`).
pub(crate) fn date(ms: i64) -> String {
    let z = ms.div_euclid(DAY) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `HH:MM:SS` of `ms` in UTC.
pub(crate) fn time(ms: i64) -> String {
    let s = ms.div_euclid(1000).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}
