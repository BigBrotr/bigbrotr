//! What this installation says to others: which relays stand, what is known of some of them, and the events that it signed
//! with their sends (`own_events`). It reads the record of today alone; the rules are in `bigbrotr_core::nip66`.

use std::collections::{BTreeMap, HashMap};
use std::time::SystemTime;

use bigbrotr_core::nip66::{Checks, Own};
use bigbrotr_core::relay_check::State;
use bigbrotr_core::relay_fact::FactName;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{RelayId, unix_ms};
use serde::Deserialize;
use serde_json::Value;

use crate::pg::Again;
use crate::pg::rows::own_events::{self, OwnEvent, Publication, Send, Try};
use crate::pg::rows::relay_standing::state_of;
use crate::pg::rows::{Json, get};
use crate::{Error, Store, ch_error, pg_error};

const DAY_MS: i64 = 86_400_000;
/// A word about a relay holds no longer than this, so an older row says nothing of the first day of a span.
const LONGEST_MS: i64 = 2 * DAY_MS;

/// A relay that answered once, as its last check left it. Times in Unix milliseconds.
#[derive(Clone, Debug)]
pub struct Stands {
    pub relay: RelayId,
    pub url: RelayUrl,
    pub state: State,
    pub until_ms: i64,
    pub answered_ms: i64,
    pub next_ms: i64,
    /// It is known to be a relay of its own. One that was never compared with the others of its host is not.
    pub is_its_own: bool,
    pub known_since_ms: i64,
}

/// What is known of a relay beside how it stands.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub checks: Checks,
    /// Each with the Unix seconds at which it was last seen so.
    pub facts: BTreeMap<FactName, (Value, i64)>,
    pub own: Own,
}

impl Store {
    /// Every relay that ever answered and that no person excluded.
    pub async fn relays_that_stand(&self) -> Result<Vec<Stands>, Error> {
        let at = "read how the relays stand";
        self.postgres_run(Again::Always, |pg| async move {
            let sql = "SELECT u.id, u.url, s.state, s.until, s.answered_at, s.next_at, \
                         u.counts_as IS NOT DISTINCT FROM 'relay', u.discovered_at \
                       FROM relay_standing s JOIN relay_url u ON u.id = s.relay_url_id \
                       WHERE s.answered_at IS NOT NULL AND u.state <> 'excluded'";
            let rows = pg.query(sql, &[]).await.map_err(pg_error(at))?;
            let mut out = Vec::with_capacity(rows.len());
            for r in &rows {
                let time = |n| Ok::<_, Error>(unix_ms(get::<SystemTime>(r, n, at)?));
                let Ok(url) = canonical(get(r, 1, at)?) else {
                    continue;
                };
                out.push(Stands {
                    relay: relay(get(r, 0, at)?),
                    url,
                    state: state_of(get(r, 2, at)?),
                    until_ms: time(3)?,
                    answered_ms: time(4)?,
                    next_ms: time(5)?,
                    is_its_own: get(r, 6, at)?,
                    known_since_ms: time(7)?,
                });
            }
            Ok(out)
        })
        .await
    }

    /// What is known of `relays` at `now_ms`; one of which nothing is known is not there.
    pub async fn seen_of(
        &self,
        relays: &[RelayId],
        now_ms: i64,
    ) -> Result<HashMap<RelayId, Seen>, Error> {
        let mut out: HashMap<RelayId, Seen> = HashMap::new();
        if relays.is_empty() {
            return Ok(out);
        }
        let (facts, checks, shares, events) = tokio::try_join!(
            self.facts_of(relays),
            self.new_connections_of(relays, now_ms),
            self.shares_online_of(relays, now_ms),
            self.events_found_of(relays),
        )?;
        for (relay, name, fact) in facts {
            out.entry(relay).or_default().facts.insert(name, fact);
        }
        for (relay, checks) in checks {
            out.entry(relay).or_default().checks = checks;
        }
        for (relay, looked, online) in shares {
            let own = &mut out.entry(relay).or_default().own;
            (own.looked, own.online) = (Some(looked), Some(online));
        }
        for (relay, events) in events {
            out.entry(relay).or_default().own.events = Some(events);
        }
        Ok(out)
    }

    async fn facts_of(
        &self,
        relays: &[RelayId],
    ) -> Result<Vec<(RelayId, FactName, (Value, i64))>, Error> {
        let at = "read the facts of some relays";
        let ids: Vec<i32> = relays
            .iter()
            .filter_map(|r| i32::try_from(r.0).ok())
            .collect();
        let ids = &ids;
        self.postgres_run(Again::Always, |pg| async move {
            let sql = "SELECT relay_url_id, name, value, seen_at FROM relay_fact WHERE relay_url_id = ANY($1)";
            let rows = pg.query(sql, &[ids]).await.map_err(pg_error(at))?;
            let mut out = Vec::with_capacity(rows.len());
            for r in &rows {
                if let Some(name) = FactName::of_word(get(r, 1, at)?) {
                    let seen_s = unix_ms(get(r, 3, at)?).div_euclid(1_000);
                    let fact = (get::<Json>(r, 2, at)?.0, seen_s);
                    out.push((relay(get(r, 0, at)?), name, fact));
                }
            }
            Ok(out)
        })
        .await
    }

    /// The checks of 24 hours that a relay answered. What live and the reading of the past saw is not in it: they connect
    /// when it suits them, and often to a relay that is busy with us.
    async fn new_connections_of(
        &self,
        relays: &[RelayId],
        now_ms: i64,
    ) -> Result<Vec<(RelayId, Checks)>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            relay: u32,
            opened_s: i64,
            open_ms: Option<u32>,
            read_ms: Option<u32>,
        }
        let sql = format!(
            "SELECT relay_url_id AS relay, toInt64(toUnixTimestamp(max(at))) AS opened_s, \
               toNullable(quantileExactLow(0.5)(toUInt32(ifNull(tcp_ms, 0) + ifNull(tls_ms, 0) + assumeNotNull(upgrade_ms)))) AS open_ms, \
               quantileExactLow(0.5)(answer_ms) AS read_ms \
             FROM relay_checks FINAL \
             WHERE relay_url_id IN ({}) AND opened_for = 'check' AND answer IN ('online', 'auth_required') \
               AND upgrade_ms IS NOT NULL AND at > fromUnixTimestamp64Milli(?) AND at <= fromUnixTimestamp64Milli(?) \
             GROUP BY relay_url_id",
            list(relays)
        );
        let read = self
            .clickhouse()
            .query(&sql)
            .bind(now_ms - DAY_MS)
            .bind(now_ms);
        let rows: Vec<R> = read
            .fetch_all()
            .await
            .map_err(ch_error("read the last checks of some relays"))?;
        let of = |r: R| {
            let checks = Checks {
                opened_s: Some(r.opened_s),
                open_ms: r.open_ms,
                read_ms: r.read_ms,
            };
            (RelayId(r.relay), checks)
        };
        Ok(rows.into_iter().map(of).collect())
    }

    /// Of the last 30 days, in thousandths: how much of them was looked at, and how much of that the relay was online. A
    /// row holds up to the next one, and no longer than its `until`.
    async fn shares_online_of(
        &self,
        relays: &[RelayId],
        now_ms: i64,
    ) -> Result<Vec<(RelayId, u32, u32)>, Error> {
        let (span, from) = (30 * DAY_MS, now_ms - 30 * DAY_MS);
        let sql = format!(
            "SELECT relay_url_id, toUInt32(intDiv(1000 * sum(looked), {span})), \
               toUInt32(intDiv(1000 * sumIf(looked, state IN ('online', 'auth_required')), sum(looked))) \
             FROM (SELECT relay_url_id, state, greatest(ends - greatest(toUnixTimestamp64Milli(at), {from}), 0) AS looked \
                   FROM (SELECT relay_url_id, state, at, \
                           least(toUnixTimestamp64Milli(until), \
                             leadInFrame(toUnixTimestamp64Milli(at), 1, toInt64({now_ms})) OVER \
                               (PARTITION BY relay_url_id ORDER BY at, opened_for \
                                ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING)) AS ends \
                         FROM relay_checks \
                         WHERE relay_url_id IN ({}) AND at > fromUnixTimestamp64Milli(?) AND at <= fromUnixTimestamp64Milli(?)) \
                   WHERE state != 'not_checked') \
             GROUP BY relay_url_id HAVING sum(looked) > 0",
            list(relays)
        );
        let read = self
            .clickhouse()
            .query(&sql)
            .bind(from - LONGEST_MS)
            .bind(now_ms);
        let rows: Vec<(u32, u32, u32)> = read
            .fetch_all()
            .await
            .map_err(ch_error("read how long some relays were online"))?;
        let of = |(relay, looked, online)| (RelayId(relay), looked, online);
        Ok(rows.into_iter().map(of).collect())
    }

    /// The different events that each was ever found to have, by the last count of a night.
    async fn events_found_of(&self, relays: &[RelayId]) -> Result<Vec<(RelayId, u64)>, Error> {
        let sql = format!(
            "SELECT relay_id, toUInt64(sum(events)) FROM relay_others_month \
             WHERE relay_id IN ({}) AND number IN (SELECT number FROM counted_now) \
             GROUP BY relay_id HAVING sum(events) > 0",
            list(relays)
        );
        let rows: Vec<(u32, u64)> = self
            .clickhouse()
            .query(&sql)
            .fetch_all()
            .await
            .map_err(ch_error("read how many events some relays have"))?;
        Ok(rows.into_iter().map(|(r, n)| (RelayId(r), n)).collect())
    }

    /// `own_events::put`: `e` takes its address, with its sends to `relays`.
    pub async fn put_own_event(&self, e: &OwnEvent, relays: &[String]) -> Result<bool, Error> {
        self.postgres_run(Again::Always, |pg| own_events::put(pg, e, relays))
            .await
    }

    /// `own_events::read`.
    pub async fn own_event(
        &self,
        pubkey: &[u8; 32],
        addr: &str,
    ) -> Result<Option<OwnEvent>, Error> {
        self.postgres_run(Again::Always, |pg| own_events::read(pg, pubkey, addr))
            .await
    }

    /// `own_events::times`, by address.
    pub async fn own_event_times(
        &self,
        pubkey: &[u8; 32],
        kind: i32,
    ) -> Result<HashMap<String, i64>, Error> {
        let times = self.postgres_run(Again::Always, |pg| own_events::times(pg, pubkey, kind));
        Ok(times.await?.into_iter().collect())
    }

    /// `own_events::expire`, and what the ended views of the ranking had to say, once it is said.
    pub async fn forget_own_events(
        &self,
        kind: i32,
        before_s: i64,
        now: SystemTime,
    ) -> Result<(), Error> {
        self.postgres_run(Again::Always, |pg| async move {
            own_events::expire(pg, kind, before_s).await?;
            own_events::forget_ended(pg, Publication::Nip85, now).await?;
            Ok(())
        })
        .await
    }

    /// `own_events::route`: the events of `publication` go to `relays` and to no other one.
    pub async fn route_own_events(
        &self,
        publication: Publication,
        relays: &[String],
    ) -> Result<(u64, u64), Error> {
        self.postgres_run(Again::Always, |pg| {
            own_events::route(pg, publication, relays)
        })
        .await
    }

    /// `own_events::due`.
    pub async fn due_sends(
        &self,
        now: SystemTime,
        relay_url: &str,
        publication: Publication,
        limit: i64,
    ) -> Result<Vec<Send>, Error> {
        self.postgres_run(Again::Always, |pg| {
            own_events::due(pg, now, relay_url, publication, limit)
        })
        .await
    }

    /// `own_events::keep_keys`.
    pub async fn keep_own_keys(
        &self,
        publication: Publication,
        pubkeys: &[[u8; 32]],
    ) -> Result<u64, Error> {
        self.postgres_run(Again::Always, |pg| {
            own_events::keep_keys(pg, publication, pubkeys)
        })
        .await
    }

    /// `own_events::tried`.
    pub async fn tried_send(
        &self,
        id: &[u8; 32],
        relay_url: &str,
        answer: &str,
        outcome: Try,
    ) -> Result<bool, Error> {
        self.postgres_run(Again::Unless, |pg| {
            own_events::tried(pg, id, relay_url, answer, outcome)
        })
        .await
    }
}

fn relay(id: i32) -> RelayId {
    RelayId(u32::try_from(id).unwrap_or(0))
}

/// For an `IN`.
fn list(relays: &[RelayId]) -> String {
    let ids: Vec<String> = relays.iter().map(|r| r.0.to_string()).collect();
    ids.join(", ")
}
