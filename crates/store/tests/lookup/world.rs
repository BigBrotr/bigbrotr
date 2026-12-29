//! The registry, the status rows, the state log, the census and collect rows, the rounds and the sessions of the
//! relay documents, written as SQL rows by the admin user of a test database: the tests state their expected answers
//! from these values and the rules of the spec, never from the lookup.

use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_store::lookup::{Collect, Relays};
use bigbrotr_store::testkit::TempDb;

/// 2026-12-10 00:00 UTC: the instant of the lookups.
pub(crate) const NOW: i64 = 1_796_860_800_000;
pub(crate) const MIN: i64 = 60_000;
pub(crate) const HOUR: i64 = 60 * MIN;
pub(crate) const DAY: i64 = 24 * HOUR;
/// The slice of one census round (docs/spec/census.md#canary).
pub(crate) const SLICE: i64 = 5 * MIN;

pub(crate) fn url(u: &str) -> RelayUrl {
    canonical(u).unwrap()
}

/// Collect runs and reads every `active` relay.
pub(crate) fn discovered() -> Collect {
    Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// A PostgreSQL string literal.
fn pq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn opt<T: ToString>(v: Option<T>) -> String {
    v.map_or("NULL".to_owned(), |v| v.to_string())
}

fn opt_text(v: Option<&str>) -> String {
    v.map_or("NULL".to_owned(), quote)
}

fn ts(ms: i64) -> String {
    format!("to_timestamp({ms}::float8 / 1000)")
}

fn ch_ms(ms: i64) -> String {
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
        .execute()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// One relay of the registry; its host is the host name of its URL, with the id `host`.
#[derive(Clone, Debug)]
pub(crate) struct R {
    pub(crate) id: u32,
    pub(crate) url: String,
    pub(crate) host: u32,
    pub(crate) state: &'static str,
    pub(crate) health: &'static str,
    /// Until when the evidence of the relay keeps the word (`health_until`).
    pub(crate) until: Option<i64>,
    pub(crate) alias_of: Option<u32>,
}

impl R {
    pub(crate) fn active(id: u32, url: &str, host: u32, health: &'static str) -> R {
        R {
            id,
            url: url.to_owned(),
            host,
            state: "active",
            health,
            until: Some(NOW + DAY),
            alias_of: None,
        }
    }

    pub(crate) fn until(mut self, until: Option<i64>) -> R {
        self.until = until;
        self
    }

    pub(crate) fn state(mut self, state: &'static str) -> R {
        self.state = state;
        if state != "active" {
            self.health = "unknown";
        }
        self
    }

    pub(crate) fn alias_of(mut self, target: u32) -> R {
        self.alias_of = Some(target);
        self.state("alias")
    }

    pub(crate) fn host_name(&self) -> String {
        let rest = self.url.split_once("://").unwrap().1;
        match rest.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap().to_owned(),
            None => rest.split(['/', ':']).next().unwrap().to_owned(),
        }
    }

    pub(crate) fn network(&self) -> &'static str {
        if self.host_name().ends_with(".onion") {
            "tor"
        } else {
            "clearnet"
        }
    }
}

/// Writes `relays` into PostgreSQL (hosts, relays) and their copies into ClickHouse (`hosts`, `relays`, and a
/// `relay_canon` row per alias, then the dictionary reloaded: the relay map), beside a census that runs at `NOW`.
pub(crate) async fn registry(db: &TempDb, relays: &[R]) {
    let mut hosts: Vec<(u32, String, &str)> = relays
        .iter()
        .map(|r| (r.host, r.host_name(), r.network()))
        .collect();
    hosts.sort();
    hosts.dedup_by_key(|h| h.0);
    let rows: Vec<String> = hosts
        .iter()
        .map(|(id, name, net)| format!("({id}, {}, '{net}')", quote(name)))
        .collect();
    ch(
        db,
        &format!(
            "INSERT INTO hosts (id, name, network) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
    // one batch: the hosts, then the targets of the aliases before the aliases, which reference them
    let pg_rows: Vec<String> = hosts
        .iter()
        .map(|(id, name, net)| format!("({id}, {}, '{net}')", pq(name)))
        .collect();
    let mut sql = format!(
        "INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE VALUES {};",
        pg_rows.join(", ")
    );
    let mut ordered: Vec<&R> = relays.iter().filter(|r| r.alias_of.is_none()).collect();
    ordered.extend(relays.iter().filter(|r| r.alias_of.is_some()));
    for r in ordered {
        sql.push_str(&format!(
            "INSERT INTO relay (id, url, norm_version, host, network, state, health, health_until, state_at, alias_of, \
               discovered_at, discovered_source, secret_path) OVERRIDING SYSTEM VALUE \
             VALUES ({}, {}, 1, {}, '{}', '{}', '{}', {}, {}, {}, {}, 'seed', {});",
            r.id,
            pq(&r.url),
            r.host,
            r.network(),
            r.state,
            r.health,
            r.until.map_or("NULL".to_owned(), ts),
            ts(NOW - 30 * DAY),
            opt(r.alias_of),
            ts(NOW - 40 * DAY - i64::from(r.id)),
            url(&r.url).secret_path(),
        ));
    }
    pg(db, &sql).await;
    let rows: Vec<String> = relays
        .iter()
        .map(|r| {
            format!(
                "({}, {}, '{}', {}, 1, {}, {}, 'seed')",
                r.id,
                quote(&r.url),
                r.network(),
                r.host,
                u8::from(url(&r.url).secret_path()),
                ch_ms(NOW - 40 * DAY - i64::from(r.id))
            )
        })
        .collect();
    ch(
        db,
        &format!(
            "INSERT INTO relays (id, url, network, host, norm_version, secret_path, discovered_at, \
             discovered_source) VALUES {}",
            rows.join(", ")
        ),
    )
    .await;
    let canon: Vec<String> = relays
        .iter()
        .filter_map(|r| {
            r.alias_of
                .map(|t| format!("({}, {t}, 1, {}, 'operator')", r.id, ch_ms(NOW - DAY)))
        })
        .collect();
    if !canon.is_empty() {
        ch(
            db,
            &format!("INSERT INTO relay_canon VALUES {}", canon.join(", ")),
        )
        .await;
    }
    ch(db, &format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name())).await;
    role(db, "census", NOW, "running").await;
}

/// The status row of `role`, in place of the one it has.
pub(crate) async fn role(db: &TempDb, role: &str, at: i64, state: &str) {
    pg(
        db,
        &format!(
            "DELETE FROM role_status WHERE role = '{role}'; \
             INSERT INTO role_status (role, at, state, since, fields) \
             VALUES ('{role}', {}, '{state}', {}, '{{}}')",
            ts(at),
            ts(NOW - DAY)
        ),
    )
    .await;
}

/// One status row of collect.
#[derive(Clone, Debug, Default)]
pub(crate) struct Status {
    pub(crate) socket: &'static str,
    pub(crate) class: Option<&'static str>,
    pub(crate) at: i64,
    pub(crate) refused_until: Option<i64>,
    pub(crate) refused_since: Option<i64>,
    pub(crate) seen_on_no_other: Option<f32>,
}

pub(crate) async fn status(db: &TempDb, relay: u32, s: &Status) {
    pg(
        db,
        &format!(
            "INSERT INTO relay_status (relay, at, socket, class, refused_until, refused_since, seen_on_no_other, \
             attempts) \
             VALUES ({relay}, {}, '{}', {}, {}, {}, {}, 0)",
            ts(s.at),
            s.socket,
            s.class.map_or("NULL".to_owned(), pq),
            s.refused_until.map_or("NULL".to_owned(), ts),
            s.refused_since.map_or("NULL".to_owned(), ts),
            opt(s.seen_on_no_other),
        ),
    )
    .await;
}

/// A row of `relay_state_log`.
pub(crate) async fn log(
    db: &TempDb,
    relay: u32,
    at: i64,
    (from, to): (Option<&str>, &str),
    health: Option<&str>,
    reason: &str,
) {
    pg(
        db,
        &format!(
            "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, reason) \
             VALUES ({relay}, {}, {}, '{to}', {}, {})",
            ts(at),
            from.map_or("NULL".to_owned(), pq),
            health.map_or("NULL".to_owned(), pq),
            pq(reason)
        ),
    )
    .await;
}

/// The log row of a round of the `active` relay `relay` with this outcome, after which its health is `health`.
pub(crate) async fn round_log(db: &TempDb, relay: u32, at: i64, health: &str, outcome: &str) {
    pg(
        db,
        &format!(
            "INSERT INTO relay_state_log (relay, at, from_state, to_state, health, round_outcome, reason) \
             VALUES ({relay}, {}, 'active', 'active', '{health}', '{outcome}', 'round')",
            ts(at)
        ),
    )
    .await;
}

pub(crate) async fn candidates(db: &TempDb, urls: &[&str]) {
    let rows: Vec<String> = urls
        .iter()
        .map(|u| {
            format!(
                "({}, 'clearnet', {}, 'event', {}, 'waiting')",
                pq(u),
                ts(NOW - DAY),
                ts(NOW - DAY)
            )
        })
        .collect();
    pg(
        db,
        &format!(
            "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, status) \
             VALUES {}",
            rows.join(", ")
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
    pub(crate) monitor: u16,
    pub(crate) method: u8,
    pub(crate) status: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) reason_text: &'static str,
    pub(crate) http: Option<u16>,
    pub(crate) ms: Option<u32>,
    pub(crate) phases: [Option<u32>; 4],
    pub(crate) family: Option<&'static str>,
    pub(crate) ip: Option<&'static str>,
    pub(crate) cdn: &'static str,
    pub(crate) host_sockets: u16,
    pub(crate) retry_after: Option<&'static str>,
    pub(crate) cf_mitigated: Option<&'static str>,
    pub(crate) server: Option<&'static str>,
    pub(crate) auth: u8,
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
            monitor: 1,
            method: 1,
            status,
            reason: "",
            reason_text: "",
            http: None,
            ms: None,
            phases: [None; 4],
            family: None,
            ip: None,
            cdn: "",
            host_sockets: 0,
            retry_after: None,
            cf_mitigated: None,
            server: None,
            auth: 0,
            events: None,
            last_at: None,
        }
    }

    /// A row of collect (`collect-v1`, round 0).
    pub(crate) fn collect(
        kind: &'static str,
        relay: u32,
        host: u32,
        at: i64,
        status: &'static str,
    ) -> Chk {
        Chk {
            round: 0,
            method: 128,
            ..Chk::census(kind, relay, host, at, status)
        }
    }

    /// A `live` row of collect: its socket got answers from `at` to `last_at`.
    pub(crate) fn live(relay: u32, host: u32, at: i64, last_at: i64) -> Chk {
        Chk {
            last_at: Some(last_at),
            events: Some(3),
            ..Chk::collect("live", relay, host, at, "ok")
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
        let [dns, tcp, tls, upgrade] = self.phases;
        format!(
            "('{}', {}, {}, {}, {}, {}, {}, '{}', '{}', {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, \
             {}, {})",
            self.kind,
            self.host,
            self.relay,
            ch_ms(self.at),
            self.round,
            self.monitor,
            self.method,
            self.status,
            self.reason,
            quote(self.reason_text),
            opt(self.http),
            opt(self.ms),
            opt(dns),
            opt(tcp),
            opt(tls),
            opt(upgrade),
            opt_text(self.family),
            self.ip
                .map_or("NULL".to_owned(), |ip| format!("toIPv6('{ip}')")),
            quote(self.cdn),
            self.host_sockets,
            opt_text(self.retry_after),
            opt_text(self.cf_mitigated),
            opt_text(self.server),
            self.auth,
            opt(self.events),
            self.last_at.map_or("NULL".to_owned(), ch_ms),
        )
    }
}

pub(crate) async fn checks(db: &TempDb, rows: &[Chk]) {
    for chunk in rows.chunks(500) {
        let values: Vec<String> = chunk.iter().map(Chk::value).collect();
        ch(
            db,
            &format!(
                "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, reason_text, \
                   http_status, ms, dns_ms, tcp_ms, tls_ms, upgrade_ms, family, ip, cdn, host_sockets, retry_after, \
                   cf_mitigated, server, auth_challenge, events, last_at) VALUES {}",
                values.join(", ")
            ),
        )
        .await;
    }
}

/// The census rounds of every 5-min slice of `[from, to)`, numbered `at / SLICE`, with the families `v4v6`, the
/// geohash `u0` and the AS 24940; a slice that holds one of `unknown` has status `unknown`.
pub(crate) async fn rounds(db: &TempDb, from: i64, to: i64, unknown: &[i64]) {
    let first = from - from.rem_euclid(SLICE);
    let n = (to - first + SLICE - 1) / SLICE;
    let unknown: Vec<String> = unknown
        .iter()
        .map(|t| (t - t.rem_euclid(SLICE)).to_string())
        .collect();
    ch(
        db,
        &format!(
            "INSERT INTO rounds (round, monitor, started, finished, canary, status, subjects, families, vantage, \
               vantage_asn) \
             SELECT toUInt32(intDiv(t, {SLICE})), 1, fromUnixTimestamp64Milli(t), \
                    fromUnixTimestamp64Milli(t + {SLICE}), 'ok', if(has([{}], t), 'unknown', 'ok'), 1, 'v4v6', 'u0', \
                    24940 \
             FROM (SELECT toInt64({first} + number * {SLICE}) AS t FROM numbers({n}))",
            unknown.join(", ")
        ),
    )
    .await;
}

/// One session of collect: the row written at its start, then, when it ended, its final row.
#[derive(Clone, Debug)]
pub(crate) struct Ses {
    pub(crate) id: u64,
    pub(crate) relay: u32,
    pub(crate) method: &'static str,
    pub(crate) access: &'static str,
    pub(crate) started: i64,
    /// `None` while open.
    pub(crate) ended: Option<i64>,
    pub(crate) status: &'static str,
    pub(crate) found: u64,
    pub(crate) missing: u64,
    pub(crate) remote_ids: u64,
    pub(crate) rejected: u32,
}

impl Ses {
    pub(crate) fn closed(
        id: u64,
        relay: u32,
        method: &'static str,
        started: i64,
        ended: i64,
        found: u64,
    ) -> Ses {
        Ses {
            id,
            relay,
            method,
            access: "anon",
            started,
            ended: Some(ended),
            status: "ok",
            found,
            missing: 0,
            remote_ids: 0,
            rejected: 0,
        }
    }

    pub(crate) fn open(id: u64, relay: u32, method: &'static str, started: i64) -> Ses {
        Ses {
            ended: None,
            status: "open",
            ..Ses::closed(id, relay, method, started, 0, 0)
        }
    }
}

pub(crate) async fn sessions(db: &TempDb, all: &[Ses]) {
    for s in all {
        let row = |ended: i64, status: &str, found: u64, rejected: u32| {
            format!(
                "({}, {}, '{}', '{}', '{{}}', 100, 200, {}, {}, {found}, {}, {}, map('kind', {rejected}), '{status}')",
                s.id,
                s.relay,
                s.access,
                s.method,
                ch_ms(s.started),
                ch_ms(ended),
                s.missing,
                s.remote_ids
            )
        };
        let mut rows = vec![row(0, "open", 0, 0)];
        if let Some(ended) = s.ended {
            rows.push(row(ended, s.status, s.found, s.rejected));
        }
        ch(
            db,
            &format!(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, \
                 missing, remote_ids, rejected, status) VALUES {}",
                rows.join(", ")
            ),
        )
        .await;
    }
}

pub(crate) fn n(len: usize) -> u64 {
    u64::try_from(len).unwrap()
}

/// Nine relays over the states, the health words and two networks, whose newest `open` ran at `at`: 1, 2 and 3 on
/// addresses in Germany, 4 and 5 in the United States, 6 and 7 on one address in the CDN ranges, 8 on Tor, and 9
/// reached no address. The address of 1 was in France until the edition of the database changed; the newest lookup is
/// 40 days old, older than every check that the list shows. An address in the CDN ranges has the country of its edge.
pub(crate) async fn placed(db: &TempDb, at: i64) {
    let relays = [
        R::active(1, "wss://p1.example", 1, "up"),
        R::active(2, "wss://p2.example", 2, "up"),
        R::active(3, "wss://p3.example", 3, "unknown"),
        R::active(4, "wss://p4.example", 4, "down"),
        R::active(5, "wss://p5.example", 5, "up").state("dormant"),
        R::active(6, "wss://p6.example", 6, "up"),
        R::active(7, "wss://p7.example", 7, "up"),
        R::active(
            8,
            "ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion",
            8,
            "up",
        ),
        R::active(9, "wss://p9.example", 9, "up").state("blocked"),
    ];
    registry(db, &relays).await;
    let ips = [
        "::ffff:192.0.2.1",
        "::ffff:192.0.2.2",
        "::ffff:192.0.2.3",
        "::ffff:198.51.100.4",
        "::ffff:198.51.100.5",
        "::ffff:203.0.113.9",
        "::ffff:203.0.113.9",
    ];
    let mut rows: Vec<Chk> = (1u32..)
        .zip(ips)
        .map(|(n, ip)| Chk {
            ip: Some(ip),
            cdn: if n > 5 { "cloudflare" } else { "" },
            family: Some("v4"),
            ..Chk::census("open", n, n, at, "ok").ms(100)
        })
        .collect();
    rows.push(Chk::census("open", 8, 8, at, "ok").ms(900));
    rows.push(Chk::census("open", 9, 9, at, "fail").reason("dns"));
    checks(db, &rows).await;
    let lookups = [
        ("192.0.2.1", 90, "2026-10", "FR", ""),
        ("192.0.2.1", 40, "2026-11", "DE", ""),
        ("192.0.2.2", 40, "2026-11", "DE", ""),
        ("192.0.2.3", 40, "2026-11", "DE", ""),
        ("198.51.100.4", 40, "2026-11", "US", ""),
        ("198.51.100.5", 40, "2026-11", "US", ""),
        ("203.0.113.9", 40, "2026-11", "US", "cloudflare"),
    ];
    for (ip, days, edition, country, cdn) in lookups {
        let place = format!(
            "INSERT INTO ip_info (ip, edition, country, cdn) VALUES (toIPv6('{ip}'), '{edition}', '{country}', '{cdn}')"
        );
        ch(db, &place).await;
        let check = format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, ip, ip_edition) \
             VALUES ('geo', 1, 0, {}, 1, 1, 1, 'ok', toIPv6('{ip}'), '{edition}')",
            ch_ms(at - days * DAY)
        );
        ch(db, &check).await;
    }
}

/// The body `body` of `docs`, and the `nip11` checks of `relay` that fetched it at `at`; gives its SHA-256.
pub(crate) async fn fetched(db: &TempDb, relay: u32, body: &[u8], at: &[i64]) -> String {
    // a body of 1 MiB is a statement of 2 MiB
    let engine = db.clickhouse().clone();
    let engine = engine.with_setting("max_query_size", "8388608");
    let hex = hex::encode(body);
    let sha256 = format!("SELECT lower(hex(SHA256(unhex('{hex}'))))");
    let sha256: String = engine.query_raw(&sha256).fetch_one().await.unwrap();
    let doc = format!(
        "INSERT INTO docs (sha256, body, first_at) VALUES (unhex('{sha256}'), unhex('{hex}'), {})",
        ch_ms(at[0])
    );
    engine.query_raw(&doc).execute().await.unwrap();
    for at in at {
        let check = format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, doc) \
             SELECT 'nip11', host, id, {}, 1, 1, 1, 'ok', unhex('{sha256}') FROM relays WHERE id = {relay}",
            ch_ms(*at)
        );
        ch(db, &check).await;
    }
    sha256
}
