//! A record written as SQL rows by the admin user of a test database: the tests state their expected answers from
//! these values and the rules of docs/spec/data.md, never from a view.

use bigbrotr_core::EventId;
use bigbrotr_core::doc::{EventRelay, EventRelaysDoc, PresenceWord};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::time::Time;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::Store;
use bigbrotr_store::lookup::{self, EventRelayFilter, LookupError};
use bigbrotr_store::testkit::TempDb;

/// 2026-12-01 00:00 UTC, ms: the sessions start around it.
pub(crate) const S0: i64 = 1_796_083_200_000;
pub(crate) const HOUR: i64 = 3_600_000;
pub(crate) const DAY: i64 = 24 * HOUR;
/// The time of the caller of a lookup, 30 days after `S0`: the default instant of a presence before collect gave a W.
pub(crate) const NOW_MS: i64 = S0 + 30 * DAY;
/// The insert day of the bodies: 2026-11-28.
pub(crate) const INS: u16 = 20_785;

/// `ms` as the instant that the caller of a page of sightings gives.
pub(crate) fn instant(ms: i64) -> Option<Time> {
    Some(Time::At(u64::try_from(ms).unwrap()))
}

pub(crate) fn day(ms: i64) -> u16 {
    u16::try_from(ms.div_euclid(DAY)).unwrap()
}

/// One body row.
#[derive(Clone, Debug)]
pub(crate) struct Ev {
    pub(crate) id: String,
    pub(crate) pubkey: String,
    pub(crate) kind: u16,
    pub(crate) created_at: u64,
    pub(crate) level: &'static str,
    pub(crate) ins: u16,
    pub(crate) tags: Vec<Vec<String>>,
    pub(crate) content: String,
}

impl Ev {
    pub(crate) fn new(id: &str, pubkey: &str, kind: u16, created_at: u64) -> Ev {
        Ev {
            id: id.to_owned(),
            pubkey: pubkey.to_owned(),
            kind,
            created_at,
            level: "full",
            ins: INS,
            tags: Vec::new(),
            content: "text".to_owned(),
        }
    }
}

/// One sighting row; `method` is the stored value (`live_auth` for live after AUTH).
#[derive(Clone, Debug)]
pub(crate) struct Sg {
    pub(crate) id: String,
    pub(crate) created_at: u64,
    pub(crate) kind: u16,
    pub(crate) relay: u32,
    pub(crate) method: &'static str,
    pub(crate) src: u16,
    pub(crate) first_seen: i64,
    pub(crate) ins: u16,
}

impl Sg {
    pub(crate) fn of(e: &Ev, relay: u32, method: &'static str, first_seen: i64) -> Sg {
        Sg {
            id: e.id.clone(),
            created_at: e.created_at,
            kind: e.kind,
            relay,
            method,
            src: 0,
            first_seen,
            ins: day(first_seen),
        }
    }
}

/// One session, with its filter as parts.
#[derive(Clone, Debug)]
pub(crate) struct Ss {
    pub(crate) id: u64,
    pub(crate) relay: u32,
    pub(crate) access: &'static str,
    pub(crate) method: &'static str,
    pub(crate) since: u64,
    pub(crate) until: Option<u64>,
    pub(crate) skipped: Vec<(u16, u16)>,
    /// `Some`: the filter lists the kept kinds, every other kind skipped.
    pub(crate) kept: Option<Vec<(u16, u16)>>,
    pub(crate) saturated: Vec<u64>,
    pub(crate) t_from: u64,
    pub(crate) t_to: u64,
    pub(crate) started: i64,
    pub(crate) ended: i64,
    pub(crate) status: &'static str,
    pub(crate) missing: u64,
    pub(crate) unserved: Vec<String>,
}

impl Ss {
    /// A closed `ok` session that asked and covered `[t_from, t_to)`.
    pub(crate) fn ok(
        id: u64,
        relay: u32,
        method: &'static str,
        t_from: u64,
        t_to: u64,
        ended: i64,
    ) -> Ss {
        Ss {
            id,
            relay,
            access: "anon",
            method,
            since: t_from,
            until: Some(t_to - 1),
            skipped: Vec::new(),
            kept: None,
            saturated: Vec::new(),
            t_from,
            t_to,
            started: ended - HOUR,
            ended,
            status: "ok",
            missing: 0,
            unserved: Vec::new(),
        }
    }

    fn filter(&self) -> String {
        let runs = |r: &[(u16, u16)]| {
            let r: Vec<String> = r.iter().map(|(a, b)| format!("[{a},{b}]")).collect();
            format!("[{}]", r.join(","))
        };
        let mut parts = vec![format!("\"since\":{}", self.since)];
        if let Some(u) = self.until {
            parts.push(format!("\"until\":{u}"));
        }
        match &self.kept {
            Some(k) => parts.push(format!("\"kept\":{}", runs(k))),
            None => parts.push(format!("\"skipped\":{}", runs(&self.skipped))),
        }
        let sat: Vec<String> = self
            .saturated
            .iter()
            .map(|s| format!("{{\"second\":{s},\"kinds\":[]}}"))
            .collect();
        parts.push(format!("\"saturated\":[{}]", sat.join(",")));
        format!("{{{}}}", parts.join(","))
    }
}

/// One `gone` row of `transitions`, or a `back`.
#[derive(Clone, Debug)]
pub(crate) struct Mv {
    pub(crate) id: String,
    pub(crate) created_at: u64,
    pub(crate) relay: u32,
    pub(crate) at: i64,
    pub(crate) ended: i64,
    pub(crate) state: &'static str,
    pub(crate) session: u64,
}

/// One `retention` row: a horizon.
#[derive(Clone, Debug)]
pub(crate) struct Hz {
    pub(crate) relay: u32,
    pub(crate) at: i64,
    pub(crate) ended: i64,
    pub(crate) session: u64,
    pub(crate) access: &'static str,
    pub(crate) t_from: u64,
    pub(crate) t_min: u64,
    pub(crate) skipped: Vec<(u16, u16)>,
}

/// A record: the registry, bodies, sightings, sessions, removals, connection rows of collect, prune actions and collect
/// starts.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rec {
    pub(crate) relays: Vec<(u32, String)>,
    pub(crate) events: Vec<Ev>,
    /// The ids of `events` that `id_index` does not hold.
    pub(crate) unindexed: Vec<String>,
    pub(crate) sightings: Vec<Sg>,
    pub(crate) sessions: Vec<Ss>,
    pub(crate) moves: Vec<Mv>,
    pub(crate) horizons: Vec<Hz>,
    /// (relay, at): a connection row of collect in `checks`.
    pub(crate) checks: Vec<(u32, i64)>,
    /// (id, at, months): a `prune_log` row of the form `months`, still running.
    pub(crate) prunes: Vec<(u64, i64, Vec<u32>)>,
    /// (at, provenance): a `config_log` row.
    pub(crate) config: Vec<(i64, &'static str)>,
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn tags(t: &[Vec<String>]) -> String {
    let rows: Vec<String> = t
        .iter()
        .map(|r| {
            format!(
                "[{}]",
                r.iter().map(|v| quote(v)).collect::<Vec<_>>().join(", ")
            )
        })
        .collect();
    format!("[{}]", rows.join(", "))
}

fn ms(t: i64) -> String {
    format!("fromUnixTimestamp64Milli({t})")
}

impl Rec {
    fn statements(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.relays.is_empty() {
            let rows: Vec<String> = self
                .relays
                .iter()
                .map(|(id, url)| {
                    format!(
                        "({id}, {}, 'clearnet', {id}, {}, 'test')",
                        quote(url),
                        ms(0)
                    )
                })
                .collect();
            out.push(format!(
                "INSERT INTO relays (id, url, network, host, discovered_at, discovered_source) VALUES {}",
                rows.join(", ")
            ));
        }
        if !self.events.is_empty() {
            let rows: Vec<String> = self
                .events
                .iter()
                .map(|e| {
                    let sig = if e.level == "meta" {
                        "repeat('\\0', 64)".to_owned()
                    } else {
                        format!("unhex(repeat('{}', 2))", e.id)
                    };
                    let (tags_sql, content) = match e.level {
                        "meta" => (
                            tags(&Level::Meta.tags(Kind(e.kind), &e.tags)),
                            String::new(),
                        ),
                        "lean" => (tags(&e.tags), String::new()),
                        _ => (tags(&e.tags), e.content.clone()),
                    };
                    format!(
                        "({}, unhex('{}'), {}, unhex('{}'), {sig}, {tags_sql}, {}, {}, '{}', {})",
                        e.kind,
                        e.pubkey,
                        e.created_at,
                        e.id,
                        quote(&content),
                        e.content.len(),
                        e.level,
                        e.ins
                    )
                })
                .collect();
            out.push(format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) VALUES {}",
                rows.join(", ")
            ));
            let skip: Vec<String> = self
                .unindexed
                .iter()
                .map(|i| format!("unhex('{i}')"))
                .collect();
            let not = if skip.is_empty() {
                String::new()
            } else {
                format!(" WHERE id NOT IN ({})", skip.join(", "))
            };
            out.push(format!(
                "INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events{not}"
            ));
            out.push(format!(
                "INSERT INTO by_author SELECT substring(pubkey, 1, 8), created_at, kind, substring(id, 1, 8) FROM events{not}"
            ));
            out.push(
                "INSERT INTO tags SELECT t[1], t[2], created_at, kind, substring(pubkey, 1, 4), substring(id, 1, 4) \
                 FROM events ARRAY JOIN tags AS t WHERE length(t[1]) = 1 AND length(t) > 1"
                    .to_owned(),
            );
        }
        if !self.sightings.is_empty() {
            let rows: Vec<String> = self
                .sightings
                .iter()
                .map(|s| {
                    format!(
                        "({}, unhex('{}'), {}, '{}', {}, {}, {}, {})",
                        s.created_at,
                        s.id,
                        s.relay,
                        s.method,
                        s.src,
                        ms(s.first_seen),
                        s.ins,
                        s.kind
                    )
                })
                .collect();
            out.push(format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) VALUES {}",
                rows.join(", ")
            ));
        }
        let mut rows = Vec::new();
        for s in &self.sessions {
            // the row written at open, then the final row, which replaces it in the merge
            let unserved: Vec<String> =
                s.unserved.iter().map(|u| format!("unhex('{u}')")).collect();
            let row = |ended: i64, status: &str| {
                format!(
                    "({}, {}, '{}', '{}', {}, {}, {}, {}, {}, '{status}', {}, [{}])",
                    s.id,
                    s.relay,
                    s.access,
                    s.method,
                    quote(&s.filter()),
                    s.t_from,
                    s.t_to,
                    ms(s.started),
                    ms(ended),
                    s.missing,
                    unserved.join(", ")
                )
            };
            rows.push(row(0, "open"));
            if s.status != "open" {
                rows.push(row(s.ended, s.status));
            }
        }
        if !rows.is_empty() {
            out.push(format!(
                "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status, \
                 missing, unserved) VALUES {}",
                rows.join(", ")
            ));
        }
        if !self.moves.is_empty() {
            let row = |m: &Mv| {
                let (id, at, ended) = (&m.id, ms(m.at), ms(m.ended));
                format!(
                    "({}, unhex('{id}'), {}, {at}, {ended}, '{}', {})",
                    m.created_at, m.relay, m.state, m.session
                )
            };
            let rows: Vec<String> = self.moves.iter().map(row).collect();
            out.push(format!(
                "INSERT INTO transitions (created_at, id, relay, at, ended, state, session) VALUES {}",
                rows.join(", ")
            ));
        }
        if !self.horizons.is_empty() {
            let row = |h: &Hz| {
                let (at, ended) = (ms(h.at), ms(h.ended));
                let runs: Vec<String> = h
                    .skipped
                    .iter()
                    .map(|(a, b)| format!("({a}, {b})"))
                    .collect();
                format!(
                    "({}, {at}, {ended}, {}, '{}', {}, {}, 1, [{}])",
                    h.relay,
                    h.session,
                    h.access,
                    h.t_from,
                    h.t_min,
                    runs.join(", ")
                )
            };
            let rows: Vec<String> = self.horizons.iter().map(row).collect();
            out.push(format!(
                "INSERT INTO retention (relay, at, ended, session, access, t_from, t_min, n, skipped) VALUES {}",
                rows.join(", ")
            ));
        }
        if !self.checks.is_empty() {
            let rows: Vec<String> = self
                .checks
                .iter()
                .map(|(relay, at)| {
                    format!("('open', {relay}, {relay}, {}, 0, 1, 128, 'fail')", ms(*at))
                })
                .collect();
            out.push(format!(
                "INSERT INTO checks (type, host, relay, at, round, monitor, method, status) VALUES {}",
                rows.join(", ")
            ));
        }
        for (id, at, months) in &self.prunes {
            let months: Vec<String> = months.iter().map(u32::to_string).collect();
            out.push(format!(
                "INSERT INTO prune_log VALUES ({id}, {}, 'months', '[{}]', ['sightings', 'events'], 'running', 2, 2, \
                 now64(3))",
                ms(*at),
                months.join(",")
            ));
        }
        for (at, provenance) in &self.config {
            out.push(format!(
                "INSERT INTO config_log (at, config_hash, provenance, levels) VALUES ({}, unhex(repeat('00', 32)), \
                 '{provenance}', '{{}}')",
                ms(*at)
            ));
        }
        out
    }

    /// Writes the record into `db`.
    pub(crate) async fn write(&self, db: &TempDb) {
        for sql in self.statements() {
            db.clickhouse()
                .query_raw(&sql)
                .execute()
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
    }
}

/// The user `canon_loader` of docs/spec/security.md#secrets, which the dictionary `canon` logs in as: an installation
/// defines it in `deploy/clickhouse/users.d`; the shared test engine has none, so a test makes it by SQL, with the
/// same host limit and the one grant, on the map table of its own database. No alias: each relay is its own.
pub(crate) async fn database() -> TempDb {
    let db = TempDb::new().await;
    for sql in [
        "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
        format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        format!("SYSTEM RELOAD DICTIONARY {}.canon", db.name()),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
    db
}

/// A 64-hex id or key from a number: distinct numbers give distinct values, and distinct first 8 bytes.
pub(crate) fn hex_of(tag: u8, n: u64) -> String {
    format!(
        "{:016x}{tag:02x}{}",
        n.wrapping_mul(0x9e37_79b9_7f4a_7c15),
        "ab".repeat(23)
    )
}

pub(crate) fn n64(n: usize) -> u64 {
    u64::try_from(n).unwrap()
}

/// The filter of the relays with these words.
pub(crate) fn words(words: &[PresenceWord]) -> EventRelayFilter {
    EventRelayFilter::Words(words.to_vec())
}

/// The page of the relays of the event `id`, found by its id.
pub(crate) async fn event_relays(
    store: &Store,
    id: &EventId,
    at: Option<Time>,
    now_ms: i64,
    filter: &EventRelayFilter,
    limit: usize,
    after: Option<&str>,
) -> Result<EventRelaysDoc, LookupError> {
    let head = lookup::event_head(store, &Input::Event(*id), None, now_ms).await?;
    lookup::event_relays(store, &head, at, now_ms, filter, limit, after).await
}

/// The one item of the relay of `url`, whatever its word; `None` when the page has none.
pub(crate) async fn on_relay(
    store: &Store,
    id: &EventId,
    url: &str,
    at_ms: Option<i64>,
    now_ms: i64,
) -> Option<EventRelay> {
    let filter = EventRelayFilter::Relay(canonical(url).unwrap());
    let page = event_relays(
        store,
        id,
        at_ms.and_then(instant),
        now_ms,
        &filter,
        10,
        None,
    )
    .await
    .unwrap();
    assert!(page.items.len() <= 1 && page.next.is_none(), "{page:?}");
    page.items.into_iter().next()
}
