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

/// 2026-12-01 00:00 UTC, ms: the readings start around it.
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
    pub(crate) insert_day: u16,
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
            insert_day: INS,
            tags: Vec::new(),
            content: "text".to_owned(),
        }
    }
}

/// One change of an event at a relay; `method` with `_auth` for one that was seen after a login.
#[derive(Clone, Debug)]
pub(crate) struct Sg {
    pub(crate) id: String,
    pub(crate) created_at: u64,
    pub(crate) kind: u16,
    pub(crate) relay: u32,
    pub(crate) seq: u16,
    pub(crate) method: &'static str,
    pub(crate) import_id: u16,
    pub(crate) noticed_at: i64,
    pub(crate) insert_day: u16,
}

impl Sg {
    /// `e` appeared at `relay`.
    pub(crate) fn of(e: &Ev, relay: u32, method: &'static str, noticed_at: i64) -> Sg {
        Sg {
            id: e.id.clone(),
            created_at: e.created_at,
            kind: e.kind,
            relay,
            seq: 0,
            method,
            import_id: 0,
            noticed_at,
            insert_day: day(noticed_at),
        }
    }

    /// The same as the change `seq` of its relay: an odd one says that the event vanished.
    pub(crate) fn seq(self, seq: u16) -> Sg {
        Sg { seq, ..self }
    }
}

/// One reading.
#[derive(Clone, Debug)]
pub(crate) struct Rd {
    pub(crate) relay: u32,
    pub(crate) looks_at: &'static str,
    pub(crate) with_login: bool,
    /// The ids that the relay listed; `None`: it gave no list.
    pub(crate) listed: Option<u32>,
    /// The runs of the kinds that were asked.
    pub(crate) kinds: Vec<(u16, u16)>,
    pub(crate) t_from: u64,
    pub(crate) t_to: u64,
    pub(crate) reached: u64,
    pub(crate) started: i64,
    pub(crate) ended: i64,
    pub(crate) outcome: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) received: u64,
    pub(crate) compared: u64,
    pub(crate) rejected: u32,
    pub(crate) unserved: u32,
}

impl Rd {
    /// One of an hour that asked every kind of `[t_from, t_to)` and got through.
    pub(crate) fn ok(relay: u32, t_from: u64, t_to: u64, ended: i64) -> Rd {
        Rd {
            relay,
            looks_at: "past",
            with_login: false,
            listed: None,
            kinds: vec![(0, u16::MAX)],
            t_from,
            t_to,
            reached: t_from,
            started: ended - HOUR,
            ended,
            outcome: "complete",
            reason: "",
            received: 0,
            compared: 0,
            rejected: 0,
            unserved: 0,
        }
    }

    /// One of live.
    pub(crate) fn live(relay: u32, started: i64, ended: i64) -> Rd {
        Rd {
            looks_at: "live",
            started,
            ..Rd::ok(relay, 0, 0, ended)
        }
    }

    /// The same that ended at `reached` for `reason`.
    pub(crate) fn cut(self, reached: u64, outcome: &'static str, reason: &'static str) -> Rd {
        Rd {
            reached,
            outcome,
            reason,
            ..self
        }
    }

    pub(crate) fn received(self, received: u64) -> Rd {
        Rd { received, ..self }
    }
}

/// Writes `all`.
pub(crate) async fn readings(db: &TempDb, all: &[Rd]) {
    let sql = insert_readings(all);
    db.clickhouse().query_raw(&sql).execute().await.unwrap();
}

fn insert_readings(all: &[Rd]) -> String {
    let row = |r: &Rd| {
        let kinds: Vec<String> = r.kinds.iter().map(|k| format!("{k:?}")).collect();
        let rejected = match r.rejected {
            0 => "map()".to_owned(),
            n => format!("map('kind', {n})"),
        };
        format!(
            "({}, {}, '{}', {}, [{}], {}, {}, {}, {}, '{}', '{}', {}, {}, {rejected}, {}, {}, {})",
            r.relay,
            ms(r.started),
            r.looks_at,
            r.with_login,
            kinds.join(", "),
            r.t_from,
            r.t_to,
            r.reached,
            ms(r.ended),
            r.outcome,
            r.reason,
            r.received,
            r.compared,
            r.unserved,
            r.listed.map_or("NULL".to_owned(), |n| n.to_string()),
            day(r.ended)
        )
    };
    let rows: Vec<String> = all.iter().map(row).collect();
    format!(
        "INSERT INTO readings (relay_url_id, started_at, looks_at, with_login, kinds, created_from, created_to, read_back_to, ended_at, outcome, \
         reason, events_received, copies_compared, events_rejected, ids_not_given, listed, insert_day) VALUES {}",
        rows.join(", ")
    )
}

/// A record: the registry, bodies, changes, readings, prune actions and collect starts.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rec {
    pub(crate) relays: Vec<(u32, String)>,
    pub(crate) events: Vec<Ev>,
    /// The ids of `events` that `id_index` does not hold.
    pub(crate) unindexed: Vec<String>,
    pub(crate) sightings: Vec<Sg>,
    pub(crate) readings: Vec<Rd>,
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
                "INSERT INTO relay_urls (id, url, network, host, discovered_at, discovered_source) VALUES {}",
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
                        e.insert_day
                    )
                })
                .collect();
            out.push(format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) VALUES {}",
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
                    let (method, with_login) = match s.method.strip_suffix("_auth") {
                        Some(method) => (method, true),
                        None => (s.method, false),
                    };
                    format!(
                        "({}, unhex('{}'), {}, {}, '{method}', {with_login}, {}, {}, {}, {})",
                        s.created_at,
                        s.id,
                        s.relay,
                        s.seq,
                        s.import_id,
                        ms(s.noticed_at),
                        s.insert_day,
                        s.kind
                    )
                })
                .collect();
            out.push(format!(
                "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, with_login, import_id, noticed_at, \
                 insert_day, kind) VALUES {}",
                rows.join(", ")
            ));
        }
        if !self.readings.is_empty() {
            out.push(insert_readings(&self.readings));
        }
        for (id, at, months) in &self.prunes {
            let months: Vec<String> = months.iter().map(u32::to_string).collect();
            out.push(format!(
                "INSERT INTO prune_log VALUES ({id}, {}, 'months', '[{}]', ['copy_changes', 'events'], 'running', 2, 2, \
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

/// The user `canon_loader` of docs/spec/security.md#secrets, which the dictionary `relay_of_url_now` logs in as: an installation
/// defines it in `deploy/clickhouse/users.d`; the shared test engine has none, so a test makes it by SQL, with the
/// same host limit and the one grant, on the map table of its own database. No alias: each relay is its own.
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
