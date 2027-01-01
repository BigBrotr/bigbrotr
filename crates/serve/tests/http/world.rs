//! The registry, the status rows, the state log, the census and collect rows, the rounds and the sessions of the
//! relay documents, written as SQL rows by the admin user of a test database: the tests state their expected answers
//! from these values and the rules of the spec, never from the lookup.

use bigbrotr_core::url::{RelayUrl, canonical};

use bigbrotr_store::testkit::TempDb;

/// 2026-12-10 00:00 UTC: the instant of the lookups.
pub(crate) const NOW: i64 = 1_796_860_800_000;
pub(crate) const MIN: i64 = 60_000;
pub(crate) const HOUR: i64 = 60 * MIN;
pub(crate) const DAY: i64 = 24 * HOUR;
pub(crate) fn url(u: &str) -> RelayUrl {
    canonical(u).unwrap()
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
/// `relay_of_url` row per alias, then the dictionary reloaded: the relay map), beside a census that runs at `NOW`.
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
            "INSERT INTO relay_url (id, url, norm_version, host, network, state, health, health_until, state_at, alias_of, \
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
            "INSERT INTO relay_urls (id, url, network, host, norm_version, secret_path, discovered_at, \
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
            &format!("INSERT INTO relay_of_url VALUES {}", canon.join(", ")),
        )
        .await;
    }
    ch(
        db,
        &format!("SYSTEM RELOAD DICTIONARY {}.relay_of_url_now", db.name()),
    )
    .await;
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
