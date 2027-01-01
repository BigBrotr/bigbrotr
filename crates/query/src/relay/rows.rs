//! The statements of one relay and of all. The tables are made new with the next record, so each is short, and what they say is
//! decided in Rust.

use std::collections::HashMap;

use bigbrotr_pages::things::Standing;
use bigbrotr_store::lookup::LiveReading;
use clickhouse::Row;
use serde::Deserialize;

use super::OfChecks;
use super::standing::{NOT_CHECKED, of_state};
use crate::ReadError;
use crate::reader::Reader;

/// So many documents of a relay are compared, the newest.
const DOCUMENTS: usize = 100;
/// The readings that did not get to their end, the newest: what a month that is not whole says.
const CUT_SHORT: usize = 500;
/// 2020-11-01. What says to be older than the protocol is dated wrong.
pub(super) const NOSTR: u64 = 1_604_188_800;

/// The checks of a relay in the last 30 days. What `relay_checks` has of its address is shown nowhere.
#[derive(Clone, Debug, Row, Deserialize)]
pub(crate) struct LastCheck {
    pub(crate) relay: u32,
    pub(crate) at_ms: i64,
    /// What the newest one got, by `core::relay_check::Answer`, and why.
    pub(crate) answer: String,
    pub(crate) detail: String,
    /// One of them got no answer before a proof of a pubkey (NIP-42).
    pub(crate) auth_asked: bool,
    /// Of each connection of the last two days that opened.
    pub(crate) opened_ms: Vec<u32>,
}

#[derive(Row, Deserialize)]
struct Stood {
    relay: u32,
    /// State, since, until.
    stood: (String, i64, i64),
}

#[derive(Row, Deserialize)]
struct Days {
    relay: u32,
    days: Vec<(u16, bool)>,
}

/// One check: a connection, and its first answer.
#[derive(Debug, Row, Deserialize)]
pub(super) struct Checked {
    pub(super) at_ms: i64,
    /// One of `TYPES`.
    pub(super) purpose: String,
    /// `core::relay_check::Answer`.
    pub(super) got: String,
    /// `detail`, which says more of it.
    pub(super) word: String,
    /// Of the name, the connection, TLS and the upgrade.
    pub(super) steps: (Option<u32>, Option<u32>, Option<u32>, Option<u32>),
    pub(super) answer_ms: Option<u32>,
    pub(super) total: u64,
}

/// What the readings of a relay add up to.
#[derive(Debug, Row, Deserialize)]
pub(super) struct Readings {
    pub(super) readings: u64,
    /// Those in which it listed ids (NIP-77).
    pub(super) compared: u64,
    pub(super) ids_listed: u64,
    pub(super) ids_not_given: u64,
    pub(super) not_valid: Vec<(String, u64)>,
    /// `LiveReading::NEWEST`.
    pub(super) live: (i64, bool, bool),
    /// When the newest that it refused ended; 0: none.
    pub(super) refused_ms: i64,
}

/// A reading that did not get to its end: when it ended, the time that it did not get to, and why.
pub(super) type CutShort = (i64, u64, u64, String);

const DAY_MS: i64 = 86_400_000;

fn time(ms: i64) -> String {
    format!("fromUnixTimestamp64Milli(toInt64({ms}))")
}

fn only(of: Option<u32>) -> String {
    of.map_or(String::new(), |relay| {
        format!(" AND relay_url_id = {relay}")
    })
}

impl Reader<'_> {
    /// The newest check of the relay `of`, or of every one, and what the others of 30 days add.
    pub(crate) async fn last_checks(
        self,
        of: Option<u32>,
        now_ms: i64,
    ) -> Result<HashMap<u32, LastCheck>, ReadError> {
        // an alias that is the name of a column would stand in its place in the other aggregates
        let sql = format!(
            "SELECT c.relay_url_id AS relay, toUnixTimestamp64Milli(max(c.at)) AS at_ms, \
                    argMax(toString(c.answer), c.at) AS answer, argMax(toString(c.detail), c.at) AS detail, \
                    max(c.answer = 'auth_required') AS auth_asked, \
                    groupArrayIf(toUInt32(ifNull(c.dns_ms, 0) + ifNull(c.tcp_ms, 0) + ifNull(c.tls_ms, 0) + assumeNotNull(c.upgrade_ms)), \
                                 c.upgrade_ms IS NOT NULL AND c.answer != 'error' AND c.at >= {}) AS opened_ms \
             FROM bigbrotr.relay_checks AS c WHERE c.at >= {}{} GROUP BY relay",
            time(now_ms - 2 * DAY_MS),
            time(now_ms - 30 * DAY_MS),
            only(of)
        );
        let rows: Vec<LastCheck> = self.rows("newest checks", &sql).await?;
        Ok(rows.into_iter().map(|row| (row.relay, row)).collect())
    }

    /// How each relay stood at `at_ms`. A check says it until the next one, and for some days at most.
    pub(crate) async fn stood(self, at_ms: i64) -> Result<HashMap<u32, Standing>, ReadError> {
        let sql = format!(
            "SELECT relay_url_id AS relay, \
                    argMax((toString(state), toUnixTimestamp64Milli(since), toUnixTimestamp64Milli(until)), (at, opened_for)) AS stood \
             FROM bigbrotr.relay_checks WHERE at < {} AND at >= {} GROUP BY relay",
            time(at_ms),
            time(at_ms - 30 * DAY_MS)
        );
        let rows: Vec<Stood> = self.rows("how the relays stood", &sql).await?;
        let stood = |row: Stood| {
            let (state, since_ms, until_ms) = row.stood;
            let holds = until_ms > at_ms;
            (
                row.relay,
                if holds {
                    of_state(&state, since_ms)
                } else {
                    NOT_CHECKED
                },
            )
        };
        Ok(rows.into_iter().map(stood).collect())
    }

    /// The days from `first` on that have a check of the relay `of`, or of each one, and whether it answered then.
    pub(crate) async fn days(
        self,
        of: Option<u32>,
        first: u16,
    ) -> Result<HashMap<u32, Vec<(u16, bool)>>, ReadError> {
        let sql = format!(
            "SELECT relay_url_id AS relay, groupArray((number, answered)) AS days FROM (\
               SELECT relay_url_id, toUInt16(toDate(at, 'UTC')) AS number, max(answer NOT IN ('silent', 'error')) AS answered \
               FROM bigbrotr.relay_checks WHERE at >= {}{} GROUP BY relay_url_id, number) GROUP BY relay_url_id",
            time(i64::from(first) * DAY_MS),
            only(of)
        );
        let rows: Vec<Days> = self.rows("days of the relays", &sql).await?;
        Ok(rows.into_iter().map(|of| (of.relay, of.days)).collect())
    }

    /// The checks of a relay that a reader came for, the newest first, without the `before` ones.
    pub(super) async fn checks(
        self,
        relay: u32,
        of: &OfChecks,
        (before, limit): (usize, usize),
    ) -> Result<Vec<Checked>, ReadError> {
        let instant = |sign: &str, ms: Option<u64>| {
            ms.map(|ms| format!(" AND at {sign} fromUnixTimestamp64Milli(toInt64({ms}))"))
        };
        let only = [
            of.opened_for
                .map(|opened_for| format!(" AND opened_for = '{opened_for}'")),
            instant(">=", of.since),
            instant("<=", of.until),
        ];
        let only: String = only.into_iter().flatten().collect();
        let sql = format!(
            "SELECT toUnixTimestamp64Milli(at) AS at_ms, toString(opened_for) AS purpose, toString(answer) AS got, \
                    toString(detail) AS word, (dns_ms, tcp_ms, tls_ms, upgrade_ms) AS steps, answer_ms, \
                    count() OVER () AS total \
             FROM bigbrotr.relay_checks FINAL WHERE relay_url_id = {relay}{only} \
             ORDER BY at DESC, opened_for LIMIT {limit} OFFSET {before}"
        );
        self.rows("checks of a relay", &sql).await
    }

    /// The newest of the documents that a relay had, each with the time from which on it had it.
    pub(super) async fn documents(self, relay: u32) -> Result<Vec<(u64, String)>, ReadError> {
        let sql = format!(
            "SELECT toUInt64(toUnixTimestamp(at)), value FROM bigbrotr.relay_facts FINAL \
             WHERE relay_url_id = {relay} AND name = 'document' ORDER BY at DESC LIMIT {DOCUMENTS}"
        );
        self.rows("documents of a relay", &sql).await
    }

    pub(super) async fn readings(self, urls: &[u32]) -> Result<Option<Readings>, ReadError> {
        let sql = format!(
            "SELECT count() AS readings, countIf(listed IS NOT NULL) AS compared, sum(toUInt64(ifNull(listed, 0))) AS ids_listed, \
                    sum(toUInt64(r.ids_not_given)) AS ids_not_given, \
                    arrayZip(mapKeys(sumMap(CAST(events_rejected, 'Map(String, UInt64)')) AS faults), mapValues(faults)) AS not_valid, \
                    {} AS live, \
                    toUnixTimestamp64Milli(maxIf(ended_at, outcome = 'refused')) AS refused_ms \
             FROM bigbrotr.readings AS r FINAL WHERE relay_url_id IN {urls:?}",
            LiveReading::NEWEST
        );
        let all: Vec<Readings> = self.rows("readings of a relay", &sql).await?;
        Ok(all.into_iter().find(|all| all.readings > 0))
    }

    pub(super) async fn cut_short(self, urls: &[u32]) -> Result<Vec<CutShort>, ReadError> {
        let sql = format!(
            "SELECT toUnixTimestamp64Milli(ended_at) AS ended_ms, created_from, read_back_to, toString(reason) \
             FROM bigbrotr.readings FINAL WHERE relay_url_id IN {urls:?} AND looks_at = 'past' AND outcome IN ('interrupted', 'refused') \
             ORDER BY ended_ms DESC LIMIT {CUT_SHORT}"
        );
        self.rows("readings cut short", &sql).await
    }

    /// `created_at` of the oldest event of a relay, but for those that say to be older than Nostr.
    pub(super) async fn first_event(self, urls: &[u32]) -> Result<Option<u64>, ReadError> {
        let sql = format!(
            "SELECT created_at FROM bigbrotr.copy_changes WHERE relay_url_id IN {urls:?} AND created_at >= {NOSTR} \
             ORDER BY created_at LIMIT 1"
        );
        let found: Vec<u64> = self.rows("first event of a relay", &sql).await?;
        Ok(found.into_iter().next())
    }
}
