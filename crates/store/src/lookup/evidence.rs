//! The `checks` rows of one relay as the relay documents read them (docs/spec/api.md#res-relay): the facts of each
//! relay (the latest census check that ran, the medians of 24 h, the tested NIPs, the times of both writers that the
//! health word reads), and the rounds of the relay judged by `core::relay_state`, the rule the census runs, from the
//! rows of both writers and the `rounds` slices. The rounds give `open_success`, `limited` and the run of refusals with
//! its words; the rows give the refused answers of `refused` and the run of failed connections of the pace of a `down`
//! relay. No rule of a round is here: each outcome is the one `relay_state::judge` gives.

use std::collections::HashSet;
use std::net::Ipv6Addr;
use std::time::Duration;

use bigbrotr_core::doc::{
    CheckItem, CheckStatus, CheckType, LimitedAnswer, LimitedRounds, OpenCheck, OpenSuccess,
    Phases, ReadCheck, RefusedAnswer,
};
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::relay_state::{
    self, Attempt, CheckReason, LIMITED_503_MS, Open, Outcome, Read, Relay, Round, Slice, Writer,
};
use bigbrotr_core::{Class, RelayId};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde::Deserialize;

use super::relay::system_time;
use super::{LookupError, Reads};
use crate::census_reads::{self, word};
use crate::writer::COLLECT_METHOD;
use crate::{Error, Store, ch_error};

pub(super) const HOUR_MS: i64 = 3_600_000;
pub(super) const DAY_MS: i64 = 24 * HOUR_MS;
/// The window of `open_success` and of `refused` (docs/spec/api.md#res-relay).
pub(super) const WEEK_MS: i64 = 7 * DAY_MS;
/// The window of the AUTH challenge that puts 42 in `tested_nips` (start value, docs/spec/census.md#checks).
const TESTED_42_MS: i64 = 30 * DAY_MS;
/// The checks that the relay list reads (docs/spec/api.md#res-relays): those of the longest window of its items. The
/// evidence of a health word is never older, but on a host with more than 14,400 `active` relays.
const LIST_MS: i64 = TESTED_42_MS;
/// A `live` row starts at most one bucket before a slice that it overlaps (docs/spec/census.md#health-evidence).
const LIVE_BUCKET_MS: i64 = 300_000;

/// One `checks` row: the columns of `open`, `read` and `live` (docs/spec/census.md#check-result), the enums as
/// their words.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
pub(super) struct Line {
    pub(super) kind: String,
    pub(super) at_ms: i64,
    pub(super) round: u32,
    pub(super) monitor: u16,
    pub(super) method: u8,
    pub(super) status: String,
    pub(super) reason: String,
    pub(super) reason_text: String,
    pub(super) http_status: Option<u16>,
    pub(super) ms: Option<u32>,
    pub(super) dns_ms: Option<u32>,
    pub(super) tcp_ms: Option<u32>,
    pub(super) tls_ms: Option<u32>,
    pub(super) upgrade_ms: Option<u32>,
    pub(super) family: Option<String>,
    /// IPv6, an IPv4 address mapped.
    pub(super) ip: Option<[u8; 16]>,
    pub(super) tcp_v4: String,
    pub(super) tcp_v6: String,
    pub(super) cdn: String,
    pub(super) host_sockets: u16,
    pub(super) retry_after: Option<String>,
    pub(super) server: Option<String>,
    pub(super) cf_mitigated: Option<String>,
    pub(super) via: Option<String>,
    pub(super) auth_challenge: u8,
    pub(super) events: Option<u32>,
    /// `live`: the last message of the bucket; `at` for every other row.
    pub(super) last_at_ms: i64,
}

/// The columns of `Line`, as every read of `checks` of this module names them.
pub(super) const LINE: &str = "toString(type) AS kind, toUnixTimestamp64Milli(at) AS at_ms, round, monitor, method, \
     toString(status) AS status, toString(reason) AS reason, CAST(reason_text AS String) AS reason_text, http_status, ms, \
     dns_ms, tcp_ms, tls_ms, upgrade_ms, toString(family) AS family, ip, toString(tcp_v4) AS tcp_v4, \
     toString(tcp_v6) AS tcp_v6, CAST(cdn AS String) AS cdn, host_sockets, CAST(retry_after AS Nullable(String)) AS retry_after, \
     CAST(server AS Nullable(String)) AS server, CAST(cf_mitigated AS Nullable(String)) AS cf_mitigated, \
     CAST(via AS Nullable(String)) AS via, auth_challenge, events, \
     toUnixTimestamp64Milli(coalesce(last_at, at)) AS last_at_ms";

const AT: &str = "read the checks of a relay";

impl Line {
    fn census(&self) -> bool {
        self.method < COLLECT_METHOD
    }

    fn writer(&self) -> Writer {
        if self.census() {
            Writer::Census
        } else {
            Writer::Collect
        }
    }

    fn status(&self) -> Result<CheckStatus, Error> {
        word(&self.status, AT)
    }

    fn reason(&self) -> Result<Option<CheckReason>, Error> {
        census_reads::reason(&self.reason, AT)
    }

    /// The reason of a row that is not `ok`, as the documents name it; absent after an `ok`.
    fn reason_word(&self) -> Option<String> {
        (!self.reason.is_empty()).then(|| self.reason.clone())
    }

    fn reason_text(&self) -> Option<String> {
        (!self.reason_text.is_empty()).then(|| self.reason_text.clone())
    }

    /// An answer of the `refused` class (docs/spec/census.md#refused): HTTP 429 or 403 on the upgrade, 503 with a
    /// `Retry-After` header, or a `read` that failed with `rate-limited`.
    fn refused(&self) -> bool {
        match (
            self.kind.as_str(),
            self.status.as_str(),
            self.reason.as_str(),
        ) {
            ("open", "fail", "http") => self
                .http_status
                .and_then(|s| Refusal::from_upgrade(s, self.retry_after.is_some()))
                .is_some(),
            ("read", "fail", "rate-limited") => true,
            _ => false,
        }
    }

    /// The `latest.open` of the document.
    pub(super) fn open_check(&self) -> Result<OpenCheck, Error> {
        Ok(OpenCheck {
            at_ms: self.at_ms,
            status: self.status()?,
            reason: self.reason_word(),
            reason_text: self.reason_text(),
            ms: self.ms.map(u64::from),
            family: self.family.clone(),
            ip: self.ip.map(ip_text),
            cdn: (!self.cdn.is_empty()).then(|| self.cdn.clone()),
            phases_ms: self.phases(),
            tcp_v4: (!self.tcp_v4.is_empty()).then(|| self.tcp_v4.clone()),
            tcp_v6: (!self.tcp_v6.is_empty()).then(|| self.tcp_v6.clone()),
        })
    }

    /// The `latest.read` of the document.
    pub(super) fn read_check(&self) -> Result<ReadCheck, Error> {
        Ok(ReadCheck {
            at_ms: self.at_ms,
            status: self.status()?,
            reason: self.reason_word(),
            reason_text: self.reason_text(),
            ms: self.ms.map(u64::from),
            events: self.events,
        })
    }

    /// The item of the checks page: the fields of its check type, null on a row of another type.
    pub(super) fn item(&self) -> Result<CheckItem, Error> {
        let kind: CheckType = word(&self.kind, AT)?;
        let open = kind == CheckType::Open;
        Ok(CheckItem {
            kind,
            round: self.round,
            status: self.status()?,
            reason: self.reason_word(),
            reason_text: self.reason_text(),
            ms: self.ms.map(u64::from),
            family: self.family.clone().filter(|_| open),
            ip: self.ip.filter(|_| open).map(ip_text),
            cdn: (open && !self.cdn.is_empty()).then(|| self.cdn.clone()),
            phases_ms: open.then(|| self.phases()),
            events: self.events.filter(|_| kind == CheckType::Read),
            probe_event: None,
            probe_slot: None,
            probe_age_s: None,
            software: None,
            version: None,
            declared_nips: None,
            limitation: None,
            retention: None,
            conformance_errors: None,
            rule_version: None,
            http_status: None,
            server: None,
            a: None,
            aaaa: None,
            verify: None,
            not_after_ms: None,
            issuer: None,
            asn: None,
            as_org: None,
            prefix: None,
            edge: None,
            country: None,
            at_ms: self.at_ms,
        })
    }

    /// A phase not reached is null, never 0.
    fn phases(&self) -> Phases {
        Phases {
            dns: self.dns_ms.map(u64::from),
            tcp: self.tcp_ms.map(u64::from),
            tls: self.tls_ms.map(u64::from),
            upgrade: self.upgrade_ms.map(u64::from),
        }
    }
}

/// An address as the documents write it: an IPv4 address in its own form.
fn ip_text(bytes: [u8; 16]) -> String {
    let v6 = Ipv6Addr::from(bytes);
    v6.to_ipv4_mapped()
        .map_or_else(|| v6.to_string(), |v4| v4.to_string())
}

/// The `open`, `read` and `live` rows of both writers of the relay `relay` on `host` from `from_ms` to `to_ms`, in
/// `at` order, the `open` of a connection before its `read`; a `live` row also when it starts in the bucket before.
pub(super) async fn lines(
    reads: &Reads<'_>,
    (relay, host): (u32, u32),
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<Line>, Error> {
    reads
        .query(&format!(
            "SELECT {LINE} FROM checks \
             WHERE type IN ('open', 'read', 'live') AND host = ? AND relay = ? \
               AND at >= fromUnixTimestamp64Milli(?) AND at <= fromUnixTimestamp64Milli(?) \
             ORDER BY at, type, method"
        ))
        .bind(host)
        .bind(relay)
        .bind(from_ms.saturating_sub(LIVE_BUCKET_MS))
        .bind(to_ms)
        .fetch_all()
        .await
        .map_err(ch_error(AT))
}

/// The newest census `open` and `read` of the relay that ran (`ok`, `fail` or `unknown`; a `skip` did not run).
pub(super) async fn latest(
    reads: &Reads<'_>,
    (relay, host): (u32, u32),
) -> Result<(Option<Line>, Option<Line>), Error> {
    let rows: Vec<Line> = reads
        .query(&format!(
            "SELECT {LINE} FROM checks \
             WHERE type IN ('open', 'read') AND host = ? AND relay = ? AND method < ? AND status != 'skip' \
             ORDER BY at DESC LIMIT 1 BY type"
        ))
        .bind(host)
        .bind(relay)
        .bind(COLLECT_METHOD)
        .fetch_all()
        .await
        .map_err(ch_error(AT))?;
    let of = |kind: &str| rows.iter().find(|l| l.kind == kind).cloned();
    Ok((of("open"), of("read")))
}

/// The rows of `checks` that `facts` reads.
pub(super) enum Rows<'r> {
    /// Every `open`, `read` and `live` row of one relay (id, host).
    Relay(u32, u32),
    /// The `open` and `read` rows of every relay in `LIST_MS`. The `live` rows are the most of the table, and few words
    /// hang on them (`relay::live_from`).
    List,
    /// The `live` rows of these relays (id, host) with a message at or after this time.
    Live(&'r [(u32, u32)], i64),
}

impl Rows<'_> {
    /// The condition on the rows, on the key of `checks` (type, host, relay, at).
    fn sql(&self, now_ms: i64) -> String {
        match self {
            Rows::Relay(relay, host) => {
                format!("type IN ('open', 'read', 'live') AND host = {host} AND relay = {relay}")
            }
            Rows::List => format!(
                "type IN ('open', 'read') AND relay != 0 AND at >= fromUnixTimestamp64Milli({})",
                now_ms - LIST_MS
            ),
            Rows::Live(relays, from_ms) => {
                let keys: Vec<String> = relays
                    .iter()
                    .map(|(relay, host)| format!("({host},{relay})"))
                    .collect();
                format!(
                    "type = 'live' AND (host, relay) IN ({}) AND at >= fromUnixTimestamp64Milli({})",
                    keys.join(","),
                    from_ms - LIVE_BUCKET_MS
                )
            }
        }
    }
}

/// What the rows of both writers say of one relay, from one read of `checks` (`facts`): of the rows that it read.
#[derive(Clone, Debug, Default, clickhouse::Row, Deserialize)]
pub(super) struct Facts {
    pub(super) relay: u32,
    /// The latest census check that ran: its time, and the status and reason of its row (of the `read` when both
    /// rows of a check ran).
    pub(super) last_ms: Option<i64>,
    pub(super) last: (String, String),
    /// What the health read rule reads (`relay::health`; docs/spec/api.md#conventions, Relay words). The newest
    /// evidence of the census: its `open` or `read` that is `ok` or `fail`.
    pub(super) checked_ms: Option<i64>,
    /// The newest evidence of collect, only of rows in the slice of a round stored `ok`: the `last_at` of a `live` row;
    /// and an `open` that failed or a `read` (a successful `open` with no `read` proves no answer).
    pub(super) live_ms: Option<i64>,
    pub(super) collect_ms: Option<i64>,
    /// The newest census `open` that the pause of its host skipped (reason `monitor`), and the newest `open` or `read`
    /// of collect in any round.
    pub(super) paused_ms: Option<i64>,
    pub(super) contact_ms: Option<i64>,
    /// The `ok` census `open` and `read` checks of 24 h, and the median `ms` of each (nearest rank).
    pub(super) opens: u64,
    pub(super) open_p50: u32,
    pub(super) reads: u64,
    pub(super) read_p50: u32,
    /// An `AUTH` challenge in a `read` row of either writer in 30 days.
    pub(super) auth: u8,
    /// The newest census `open` that ran (`ok` or `fail`): its time, its address (`None`: it reached none) and the
    /// provider of the address (`""`: none).
    pub(super) open_ms: Option<i64>,
    pub(super) address: (Option<[u8; 16]>, String),
}

impl Facts {
    pub(super) fn last_check_reason(&self) -> Option<String> {
        matches!(self.last.0.as_str(), "fail" | "unknown")
            .then(|| self.last.1.clone())
            .filter(|r| !r.is_empty())
    }

    pub(super) fn open_p50_ms(&self) -> Option<u64> {
        (self.opens > 0).then(|| u64::from(self.open_p50))
    }

    pub(super) fn read_p50_ms(&self) -> Option<u64> {
        (self.reads > 0).then(|| u64::from(self.read_p50))
    }
}

/// The NIPs that this installation saw work at v0.3 (docs/spec/census.md#checks): 42 for an `AUTH` challenge in a
/// `read` row of either writer in 30 days, 77 for the class `nip77` of the probe.
pub(super) fn tested_nips(facts: Option<&Facts>, class: Option<Class>) -> Vec<u16> {
    let mut out = Vec::new();
    if facts.is_some_and(|f| f.auth == 1) {
        out.push(42);
    }
    if class == Some(Class::Nip77) {
        out.push(77);
    }
    out
}

/// The `Facts` of every relay with a row in `rows`, at `now_ms`, from one read of `checks`, each row beside the newest
/// round stored `ok` that started at or before it: the row lies in that round when the round ended after it. The
/// medians are of the nearest rank (`quantileExactLow`), so a median is a measured `ms`.
pub(super) async fn facts(
    reads: &Reads<'_>,
    rows: &Rows<'_>,
    now_ms: i64,
) -> Result<Vec<Facts>, Error> {
    let day = format!("at >= fromUnixTimestamp64Milli({})", now_ms - DAY_MS);
    // `argMax` of a tuple: `argMax(ip, at)` alone skips a NULL `ip` and would give an older address
    let open = "census AND type = 'open' AND status IN ('ok', 'fail')";
    let ok_open =
        format!("census AND type = 'open' AND status = 'ok' AND ms IS NOT NULL AND {day}");
    let ok_read =
        format!("census AND type = 'read' AND status = 'ok' AND ms IS NOT NULL AND {day}");
    reads
        .query(&format!(
            "SELECT relay, \
               toUnixTimestamp64Milli(maxIfOrNull(at, census AND status != 'skip')) AS last_ms, \
               argMaxIf(tuple(toString(status), toString(reason)), tuple(at, toInt8(type)), \
                        census AND status != 'skip') AS last, \
               toUnixTimestamp64Milli(maxIfOrNull(at, census AND status IN ('ok', 'fail'))) AS checked_ms, \
               toUnixTimestamp64Milli(maxIfOrNull(seen, type = 'live' AND in_round)) AS live_ms, \
               toUnixTimestamp64Milli(maxIfOrNull(at, NOT census AND in_round AND ((type = 'open' AND status = 'fail') \
                                                 OR (type = 'read' AND status IN ('ok', 'fail'))))) AS collect_ms, \
               toUnixTimestamp64Milli(maxIfOrNull(at, census AND type = 'open' AND status = 'skip' \
                                                 AND reason = 'monitor')) AS paused_ms, \
               toUnixTimestamp64Milli(maxIfOrNull(at, NOT census AND type IN ('open', 'read'))) AS contact_ms, \
               countIf({ok_open}) AS opens, quantileExactLowIf(0.5)(assumeNotNull(ms), {ok_open}) AS open_p50, \
               countIf({ok_read}) AS reads, quantileExactLowIf(0.5)(assumeNotNull(ms), {ok_read}) AS read_p50, \
               maxIf(auth_challenge, type = 'read' AND at >= fromUnixTimestamp64Milli({month})) AS auth, \
               toUnixTimestamp64Milli(maxIfOrNull(at, {open})) AS open_ms, \
               argMaxIf(tuple(ip, CAST(cdn AS String)), at, {open}) AS address \
             FROM (SELECT c.*, c.seen < r.finished AS in_round \
                   FROM (SELECT relay, type, at, status, reason, ms, auth_challenge, ip, cdn, 1 AS one, \
                                coalesce(last_at, at) AS seen, \
                                method < {COLLECT_METHOD} AND type != 'live' AS census \
                         FROM checks WHERE {rows}) AS c \
                   ASOF LEFT JOIN (SELECT started, finished, 1 AS one FROM rounds WHERE status = 'ok') AS r \
                     ON c.one = r.one AND c.seen >= r.started) \
             GROUP BY relay ORDER BY relay",
            month = now_ms - TESTED_42_MS,
            rows = rows.sql(now_ms),
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the census facts of the relays"))
}

/// The `limited` rounds of 24 h of a set of relays, and the relays that had them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LimitedCount {
    pub rounds: u64,
    pub relays: u64,
}

/// The relays whose rounds `limited_rounds` judges at once.
const JUDGED_AT_ONCE: usize = 8;

/// The `limited` rounds in the 24 h before `now_ms` of the relays `of`: for each relay the count that its document has
/// (`judge`). Only the relays with a failed connection in the 24 h, and with a socket that delivered in them or a 503
/// while a socket to the host was open, are judged: no other relay has such a round.
pub async fn limited_rounds(
    store: &Store,
    of: &HashSet<RelayId>,
    now_ms: i64,
) -> Result<LimitedCount, LookupError> {
    let reads = Reads::of(store.into()).await?;
    let day = now_ms - DAY_MS;
    let relays: Vec<(u32, u32)> = reads
        .query(
            "SELECT relay, host FROM checks \
             WHERE type IN ('open', 'read', 'live') AND at >= fromUnixTimestamp64Milli(?) \
             GROUP BY relay, host \
             HAVING countIf(type != 'live' AND status = 'fail') > 0 \
                AND countIf(type = 'live' OR (type = 'open' AND http_status = 503 AND host_sockets > 0)) > 0 \
             ORDER BY relay",
        )
        .bind(day - LIVE_BUCKET_MS)
        .fetch_all()
        .await
        .map_err(ch_error("read the relays with a failed connection"))?;
    // From the last answered round that the 503 rule reads on.
    let from = day - LIMITED_503_MS;
    let rounds = store.rounds(system_time(from), system_time(now_ms)).await?;
    let (reads, rounds) = (&reads, &rounds);
    stream::iter(
        relays
            .into_iter()
            .filter(|(relay, _)| of.contains(&RelayId(*relay))),
    )
    .map(|key| async move {
        let lines = lines(reads, key, from, now_ms).await?;
        Ok(judge(rounds, &lines, now_ms)?.limited.count)
    })
    .buffer_unordered(JUDGED_AT_ONCE)
    .try_fold(LimitedCount::default(), |sum, n| async move {
        Ok(LimitedCount {
            rounds: sum.rounds + n,
            relays: sum.relays + u64::from(n > 0),
        })
    })
    .await
}

/// One connection to the relay: its `open` row, the `read` row of its writer that follows it, and the attempt that
/// `core::relay_state` judges.
struct Connection<'a> {
    open: &'a Line,
    read: Option<&'a Line>,
    attempt: Attempt,
}

/// The connections of `lines`: each `open` row with the first `read` row of its writer at or after it and before the
/// next `open` of that writer.
fn connections(lines: &[Line]) -> Result<Vec<Connection<'_>>, Error> {
    let mut out: Vec<Connection<'_>> = Vec::new();
    for l in lines {
        match l.kind.as_str() {
            "open" => out.push(Connection {
                open: l,
                read: None,
                attempt: Attempt {
                    at_ms: l.at_ms,
                    writer: l.writer(),
                    open: Open {
                        status: l.status()?,
                        reason: l.reason()?,
                        http_status: l.http_status,
                        retry_after: l.retry_after.is_some(),
                        cf_mitigated: l.cf_mitigated.is_some(),
                        host_sockets: l.host_sockets,
                    },
                    read: None,
                },
            }),
            "read" => {
                let last = out
                    .iter_mut()
                    .rev()
                    .find(|c| c.attempt.writer == l.writer());
                if let Some(c) = last.filter(|c| c.read.is_none()) {
                    c.read = Some(l);
                    c.attempt.read = Some(Read {
                        status: l.status()?,
                        reason: l.reason()?,
                        auth_challenge: l.auth_challenge == 1,
                    });
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The rounds of the relay, judged.
pub(super) struct Judged {
    /// The census rounds of 7 days.
    pub(super) open_success: OpenSuccess,
    /// The `limited` rounds of 24 h, of both writers.
    pub(super) limited: LimitedRounds,
    /// The relay after the last slice: its run of refusals with the facts of its words.
    pub(super) relay: Relay,
}

/// Judges the slices of `rounds` in order, with the rows of `lines`, from an `active` relay with no answered round
/// yet: each outcome is the one `relay_state::judge` gives, with the rows of both writers. The caller reads the rows
/// from `LIMITED_503_MS` before the windows on, so the last answered round that the 503 rule reads in the windows is
/// among them, and from the start of the run of refusals. A census round is a round of a census connection: the
/// rounds that the census rows of the slice make alone (no `live` row, no row of collect) say which rounds of the
/// slice are the census's, so a slice that only a `live` row or collect answered has none.
pub(super) fn judge(
    rounds: &[census_reads::Round],
    lines: &[Line],
    now_ms: i64,
) -> Result<Judged, LookupError> {
    let conns = connections(lines)?;
    // both in `at` order: the rows of a slice are one range of each
    let live: Vec<(i64, i64)> = lines
        .iter()
        .filter(|l| l.kind == "live")
        .map(|l| (l.at_ms, l.last_at_ms))
        .collect();
    let mut relay = Relay {
        last_answered_ms: None,
        ..Relay::validated(rounds.first().map_or(now_ms, |r| r.started_ms))
    };
    let mut success = OpenSuccess {
        last: "7d".to_owned(),
        attempted: 0,
        ok: 0,
        limited: 0,
        refused: 0,
        unknown: 0,
    };
    let mut limited = LimitedRounds {
        last: "24h".to_owned(),
        count: 0,
        answer: None,
    };
    for r in rounds {
        let lo = conns.partition_point(|c| c.attempt.at_ms < r.started_ms);
        let hi = conns.partition_point(|c| c.attempt.at_ms < r.finished_ms);
        let inside = conns.get(lo..hi).unwrap_or_default();
        let first_live = live.partition_point(|(at, _)| *at < r.started_ms - LIVE_BUCKET_MS);
        let slice = Slice {
            round: r.round,
            from_ms: r.started_ms,
            to_ms: r.finished_ms,
            unknown: r.unknown,
            live: live
                .iter()
                .skip(first_live)
                .take_while(|(at, _)| *at < r.finished_ms)
                .filter(|(_, last_at)| *last_at >= r.started_ms)
                .copied()
                .collect(),
            attempts: inside.iter().map(|c| c.attempt).collect(),
        };
        let census = Slice {
            live: Vec::new(),
            attempts: inside
                .iter()
                .filter(|c| c.attempt.writer == Writer::Census)
                .map(|c| c.attempt)
                .collect(),
            ..slice.clone()
        };
        let census_at: Vec<i64> = relay_state::judge(&relay, &census)
            .1
            .iter()
            .map(|x| x.at_ms)
            .collect();
        let (next, judged, _) = relay_state::judge(&relay, &slice);
        relay = next;
        for round in &judged {
            let week = round.at_ms >= now_ms - WEEK_MS && round.at_ms <= now_ms;
            if week && census_at.contains(&round.at_ms) {
                count(&mut success, round.outcome);
            }
            if round.outcome == Outcome::Limited && round.at_ms >= now_ms - DAY_MS {
                limited.count += 1;
                limited.answer = Some(answer(inside, round)?);
            }
        }
    }
    Ok(Judged {
        open_success: success,
        limited,
        relay,
    })
}

fn count(s: &mut OpenSuccess, outcome: Outcome) {
    s.attempted += 1;
    match outcome {
        Outcome::Answered => s.ok += 1,
        Outcome::Limited => s.limited += 1,
        Outcome::Refused => s.refused += 1,
        Outcome::Unknown => s.unknown += 1,
        Outcome::Failed => {}
    }
}

/// What the new connection of the `limited` round `round` got, as its rows keep it: the failed `open`, else the
/// `read` that failed or was refused.
fn answer(inside: &[Connection<'_>], round: &Round) -> Result<LimitedAnswer, LookupError> {
    let c = inside
        .iter()
        .rev()
        .find(|c| c.attempt.at_ms == round.at_ms)
        .ok_or_else(|| {
            bad(format!(
                "no connection at {} for a limited round",
                round.at_ms
            ))
        })?;
    let (row, http) = match c.read {
        Some(read) if c.open.status == "ok" => (read, false),
        _ => (c.open, true),
    };
    let reason = row
        .reason()?
        .ok_or_else(|| bad(format!("a limited round at {} with no reason", round.at_ms)))?;
    let http_status = row
        .http_status
        .filter(|_| http && reason == CheckReason::Http);
    Ok(LimitedAnswer {
        reason,
        http_status,
        retry_after: row.retry_after.clone().filter(|_| http_status.is_some()),
    })
}

fn bad(detail: String) -> LookupError {
    LookupError::Row {
        view: "checks",
        detail,
    }
}

/// The refused answers of 7 days, of both writers (docs/spec/api.md#res-relay, `refused`): their count, and the
/// time and the kept headers of the newest.
pub(super) fn refused(lines: &[Line], now_ms: i64) -> (u64, Option<i64>, Option<RefusedAnswer>) {
    let mut n = 0u64;
    let mut newest: Option<&Line> = None;
    for l in lines
        .iter()
        .filter(|l| l.at_ms >= now_ms - WEEK_MS && l.at_ms <= now_ms && l.refused())
    {
        n += 1;
        newest = Some(l);
    }
    let answer = newest.map(|l| RefusedAnswer {
        http_status: l.http_status,
        retry_after: l.retry_after.clone(),
        server: l.server.clone(),
        cf_mitigated: l.cf_mitigated.clone(),
        via: l.via.clone(),
    });
    (n, newest.map(|l| l.at_ms), answer)
}

/// The run of failed connections of both writers that ends at the newest failed one, with no answered connection
/// between them (docs/spec/api.md#res-relay, `pace` of a `down` relay): its failures, and the time from its first to
/// its last. A connection is answered or failed as `relay_state::judge` judges it alone, on a fresh connection with
/// no socket that answers: a refused or unknown one neither counts nor ends the run.
pub(super) fn failed_run(lines: &[Line]) -> Result<Option<(u32, Duration)>, Error> {
    let mut run: Option<(u32, i64, i64)> = None;
    let mut last = None;
    for c in connections(lines)? {
        let alone = Slice {
            round: 0,
            from_ms: c.attempt.at_ms,
            to_ms: c.attempt.at_ms.saturating_add(1),
            unknown: false,
            live: Vec::new(),
            // judged as a fresh connection of the census: three of collect make one round
            attempts: vec![Attempt {
                writer: Writer::Census,
                ..c.attempt
            }],
        };
        let fresh = Relay {
            last_answered_ms: None,
            ..Relay::validated(c.attempt.at_ms)
        };
        match relay_state::judge(&fresh, &alone)
            .1
            .first()
            .map(|r| r.outcome)
        {
            Some(Outcome::Answered) => run = None,
            Some(Outcome::Failed) => {
                let at = c.attempt.at_ms;
                run = Some(run.map_or((1, at, at), |(n, first, _)| (n + 1, first, at)));
                last = run;
            }
            _ => {}
        }
    }
    Ok(last.map(|(n, first, at)| {
        (
            n,
            Duration::from_millis(u64::try_from(at - first).unwrap_or(0)),
        )
    }))
}
