//! The `checks` rows of one relay as the relay documents read them (docs/spec/api.md#res-relay): the facts of each
//! relay (the latest census check that ran, the medians of 24 h, the tested NIPs, the newest address), and the rounds
//! of the relay judged by `core::relay_state`, the rule the census runs, from the rows of both writers and the `rounds`
//! slices. The rounds give `open_success`, `limited` and the run of refusals with its words; the rows give the refused
//! answers of `refused` and the run of failed connections of the pace of a `down` relay. No rule of a round is here:
//! each outcome is the one `relay_state::judge` gives.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{
    Asks, CheckStatus, Limitation, Limited, LimitedAnswer, OpenSuccess, ProbeRead, ProbeWrite,
    RefusedAnswer, RefusedBy, RelayAccess, RelayWrites, RetentionEntry,
};
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::relay_state::{
    self, Attempt, CheckReason, Failing, LIMITED_503_MS, Open, Outcome, Read, Relay, Round, Slice,
    Writer,
};
use serde::Deserialize;

use super::relay::system_time;
use super::{LookupError, Reads};
use crate::census_reads::{self, word};
use crate::reading;
use crate::writer::COLLECT_METHOD;
use crate::{Error, Store, ch_error};

pub(super) const HOUR_MS: i64 = 3_600_000;
pub(super) const DAY_MS: i64 = 24 * HOUR_MS;
/// The window of `open_success` and of `refused` (docs/spec/api.md#res-relay).
pub(super) const WEEK_MS: i64 = 7 * DAY_MS;
/// The window of the newest check of each type and of the AUTH challenge that puts 42 in `tested_nips` (start value,
/// docs/spec/census.md#checks).
const MONTH_MS: i64 = 30 * DAY_MS;
/// A `live` row starts at most one bucket before a slice that it overlaps (docs/spec/census.md#health-evidence).
const LIVE_BUCKET_MS: i64 = 300_000;

/// One `checks` row as the rule of a round reads it: the columns of `open`, `read` and `live`
/// (docs/spec/census.md#check-result), the enums as their words.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
pub(super) struct Line {
    relay_url_id: u32,
    kind: String,
    at_ms: i64,
    written_by: u8,
    status: String,
    reason: String,
    http_status: Option<u16>,
    host_sockets: u16,
    retry_after: Option<String>,
    server: Option<String>,
    cf_mitigated: Option<String>,
    via: Option<String>,
    auth_challenge: u8,
    /// `live`: the last message of the bucket; `at` for every other row.
    last_at_ms: i64,
}

pub(super) const AT: &str = "read the checks of a relay";

impl Line {
    fn census(&self) -> bool {
        self.written_by < COLLECT_METHOD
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

    /// An answer of the `refused` class (docs/spec/census.md#refused): a refused upgrade
    /// (`Refusal::from_upgrade`), or a `read` that failed with `rate-limited` or `blocked`.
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
            ("read", "fail", "rate-limited" | "blocked") => true,
            _ => false,
        }
    }
}

/// The `open`, `read` and `live` rows of both writers of the relays `of`, each with its host, from `from_ms` to `to_ms`:
/// the read of them, `Line` by `Line`, relay after relay, each in `at` order, the `open` of a connection before its `read`; a `live` row also when it starts
/// in the bucket before.
pub(super) fn lines(
    reads: &Reads<'_>,
    of: &[(u32, u32)],
    from_ms: i64,
    to_ms: i64,
) -> reading::Read {
    reads
        .query(
            "SELECT DISTINCT relay_url_id, toString(type) AS kind, toUnixTimestamp64Milli(at) AS at_ms, written_by, toString(status) AS status, \
               toString(reason) AS reason, http_status, host_sockets, \
               CAST(retry_after AS Nullable(String)) AS retry_after, CAST(server AS Nullable(String)) AS server, \
               CAST(cf_mitigated AS Nullable(String)) AS cf_mitigated, CAST(via AS Nullable(String)) AS via, \
               auth_challenge, toUnixTimestamp64Milli(coalesce(last_at, at)) AS last_at_ms \
             FROM checks \
             WHERE type IN ('open', 'read', 'live') AND (relay_url_id, host) IN ? \
               AND at >= fromUnixTimestamp64Milli(?) AND at <= fromUnixTimestamp64Milli(?) \
             ORDER BY relay_url_id, at, type, written_by",
        )
        .bind(of)
        .bind(from_ms.saturating_sub(LIVE_BUCKET_MS))
        .bind(to_ms)
}

/// Whether the socket of collect delivered in each of `rounds` since the last census check of `lines`, that of the check
/// included (docs/spec/census.md#cadence).
pub(super) fn delivers(rounds: &[census_reads::Round], lines: &[Line]) -> bool {
    let made = |l: &&Line| l.kind == "open" && l.census() && l.status != "skip";
    let Some(last) = lines.iter().rev().find(made) else {
        return false;
    };
    let live = |r: &census_reads::Round| {
        let mut rows = lines.iter().filter(|l| l.kind == "live");
        rows.any(|l| l.at_ms < r.finished_ms && l.last_at_ms >= r.started_ms)
    };
    let mut since = rounds
        .iter()
        .filter(|r| r.finished_ms > last.at_ms)
        .peekable();
    since.peek().is_some() && since.all(live)
}

/// So many read-backs of the write probe are looked at, the newest ones: a probe is made once a day.
const READ_BACKS: usize = 40;

/// What the checks of both writers say of one relay (`facts`).
#[derive(Clone, Debug, Default, clickhouse::Row, Deserialize)]
pub(super) struct Facts {
    pub(super) relay_url_id: u32,
    /// The latest census `open` and `read` that ran: its time, and the status, the reason and the HTTP status of its row
    /// (of the `read` when both rows of a check ran).
    pub(super) last_ms: Option<i64>,
    pub(super) last: (String, String, Option<u16>),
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
    /// The census checks of 24 h that the relay answered or failed, in the order of time, each with whether it failed;
    /// empty when none failed. A refused one is not among them.
    pub(super) tried: Vec<(i64, bool)>,
    /// The newest `write` of the probe that ran in 30 days: its time (0: none), its status and its reason.
    write: (i64, String, String),
    /// The reads of the events of the probe in 30 days that say whether the relay gave the event, `stored` and
    /// `retained`, the newest first: the event, the time, whether it did.
    stored: Vec<([u8; 32], i64, bool)>,
    retained: Vec<([u8; 32], i64, bool)>,
    /// The newest `nip11` that ran: its status (`""`: none) and its document.
    nip11: (String, Option<[u8; 32]>),
    /// `docs.facts` of that document; empty with none, and for one that the census has not read by its rules yet.
    document: String,
}

impl Facts {
    /// What the newest NIP-11 document of the relay states; `None` with no document.
    pub(super) fn stated(&self) -> Result<Option<Stated>, LookupError> {
        Ok(match self.nip11.1 {
            Some(_) => Some(Stated::read(&self.document)?),
            None => None,
        })
    }

    /// What the relay did with the event of the write probe.
    pub(super) fn writes(&self) -> Result<Option<RelayWrites>, Error> {
        let at = "read the write probe of the relays";
        let (at_ms, status, reason) = &self.write;
        if *at_ms == 0 {
            return Ok(None);
        }
        let write = ProbeWrite {
            at_ms: *at_ms,
            status: word(status, at)?,
            reason: census_reads::reason(reason, at)?,
        };
        let reads = |of: &[([u8; 32], i64, bool)]| -> Vec<ProbeRead> {
            let read = |&(event, at_ms, found)| ProbeRead {
                event,
                at_ms,
                found,
            };
            of.iter().map(read).collect()
        };
        Ok(RelayWrites::new(
            Some(write),
            &reads(&self.stored),
            &reads(&self.retained),
        ))
    }

    /// What the newest answers of the relay asked for; `None` when the newest check gave no event and no such word: a
    /// relay that does not answer is not open.
    fn seen(&self) -> Option<Vec<Asks>> {
        let (status, reason, http) = &self.last;
        let write = &self.write.2;
        let auth = reason == "auth-required" || *http == Some(401);
        let payment =
            [reason, write].iter().any(|r| *r == "payment-required") || *http == Some(402);
        let asks = [(auth, Asks::Auth), (payment, Asks::Payment)];
        let asks: Vec<Asks> = asks.iter().filter(|(is, _)| *is).map(|(_, a)| *a).collect();
        (status == "ok" || !asks.is_empty()).then_some(asks)
    }
    pub(super) fn last_check_reason(&self) -> Option<String> {
        matches!(self.last.0.as_str(), "fail" | "unknown")
            .then(|| self.last.1.clone())
            .filter(|r| !r.is_empty())
    }

    pub(super) fn failing(&self) -> Option<Failing> {
        Failing::of(&self.tried)
    }

    pub(super) fn open_p50_ms(&self) -> Option<u64> {
        (self.opens > 0).then(|| u64::from(self.open_p50))
    }

    pub(super) fn read_p50_ms(&self) -> Option<u64> {
        (self.reads > 0).then(|| u64::from(self.read_p50))
    }
}

/// What the relay asks before it serves (docs/spec/api.md#relay-facts): what `stated`, its document, says, and what its
/// answers asked. `refuses_anonymous`: collect saw it refuse an anonymous read.
pub(super) fn access(
    facts: Option<&Facts>,
    stated: Option<&Stated>,
    refuses_anonymous: bool,
) -> Option<RelayAccess> {
    let mut seen = facts.and_then(Facts::seen);
    if refuses_anonymous {
        let seen = seen.get_or_insert_default();
        if !seen.contains(&Asks::Auth) {
            seen.insert(0, Asks::Auth);
        }
    }
    RelayAccess::new(stated.map(Stated::asks), seen)
}

/// The NIPs that this installation saw work (docs/spec/census.md#checks): 11 for a newest `nip11` check that is `ok`, 42
/// for an `AUTH` challenge in a `read` row of either writer in 30 days or a write taken after AUTH, 77 for a reading of
/// collect that compared ids in 30 days (`compares`).
pub(super) fn tested_nips(facts: Option<&Facts>, compares: bool) -> Vec<u16> {
    let mut out = Vec::new();
    if facts.is_some_and(|f| f.nip11.0 == "ok") {
        out.push(11);
    }
    if facts.is_some_and(|f| f.auth == 1 || f.write.2 == "after-auth") {
        out.push(42);
    }
    if compares {
        out.push(77);
    }
    out
}

/// The relays that listed their ids by NIP-77 in `MONTH_MS` before `now_ms`: `of`, or every one.
pub(super) async fn comparing(
    reads: &Reads<'_>,
    of: Option<u32>,
    now_ms: i64,
) -> Result<HashSet<u32>, Error> {
    let of = of.map_or(String::new(), |relay| {
        format!(" AND relay_url_id = {relay}")
    });
    let from_ms = now_ms - MONTH_MS;
    let relays: Vec<u32> = reads
        .query(&format!(
            "SELECT DISTINCT relay_url_id FROM readings WHERE listed IS NOT NULL \
             AND started_at >= fromUnixTimestamp64Milli({from_ms}){of}"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the relays that compare ids"))?;
    Ok(relays.into_iter().collect())
}

/// The `Facts` of the relay `of`, or of every relay, at `now_ms`, from the days of `check_day` in `MONTH_MS`: the document
/// of a relay and the list say the same. The medians are of the nearest rank (`quantileExactLow`), so a median is a
/// measured `ms`. Of `docs` only the newest documents of these relays are read, and not every one ever stored.
pub(super) async fn facts(
    reads: &Reads<'_>,
    of: Option<u32>,
    now_ms: i64,
) -> Result<Vec<Facts>, Error> {
    let of = of.map_or(String::new(), |relay| {
        format!(" AND relay_url_id = {relay}")
    });
    let days = |from_ms: i64| {
        format!(
            "FROM check_day WHERE day >= toDate(fromUnixTimestamp64Milli({from_ms}), 'UTC'){of}"
        )
    };
    let month_ms = now_ms - MONTH_MS;
    let month = format!("fromUnixTimestamp64Milli({month_ms})");
    let day = format!("fromUnixTimestamp64Milli({})", now_ms - DAY_MS);
    let ok = |kind: &str| format!("type = '{kind}' AND status = 'ok' AND ms IS NOT NULL");
    let (ok_open, ok_read) = (ok("open"), ok("read"));
    let failed = "status = 'fail' AND NOT refused AND NOT answers";
    let tried = format!("type = 'read' AND status = 'ok' OR answers OR {failed}");
    let read_back = |kind: &str| {
        format!(
            "arraySlice(arrayMap(r -> (r.event, toUnixTimestamp64Milli(r.at), r.found), \
               arrayReverseSort(r -> r.at, arrayFilter(r -> r.type = '{kind}' AND r.at >= {month}, f.backs))), \
             1, {READ_BACKS}) AS {kind}"
        )
    };
    let (stored, retained) = (read_back("stored"), read_back("retained"));
    let newest = format!("maxIf(nip11, nip11.at >= {month})");
    reads
        .query(&format!(
            "SELECT f.relay_url_id AS relay_url_id, \
               if(f.l.status = '', NULL, toUnixTimestamp64Milli(f.l.at)) AS last_ms, \
               (f.l.status, f.l.reason, nullIf(f.l.http_status, 0)) AS last, \
               t.opens AS opens, t.open_p50 AS open_p50, t.reads AS reads, t.read_p50 AS read_p50, \
               toUInt8(f.asked >= {month}) AS auth, \
               if(toUnixTimestamp64Milli(f.a.at) = 0, NULL, toUnixTimestamp64Milli(f.a.at)) AS open_ms, \
               (if(f.a.ip = toIPv6('::'), NULL, f.a.ip), f.a.cdn) AS address, \
               t.tried AS tried, \
               (toUnixTimestamp64Milli(f.w.at), f.w.status, f.w.reason) AS write, \
               {stored}, {retained}, \
               (f.n.status, nullIf(f.n.doc, toFixedString('', 32))) AS nip11, \
               d.facts AS document \
             FROM (SELECT relay_url_id, maxIf(last, last.at >= {month}) AS l, maxIf(address, address.at >= {month}) AS a, \
                     max(challenged) AS asked, maxIf(write, write.at >= {month}) AS w, {newest} AS n, \
                     groupUniqArrayArray(read_backs) AS backs {month_days} GROUP BY relay_url_id) AS f \
             LEFT JOIN (SELECT relay_url_id, countIf({ok_open}) AS opens, countIf({ok_read}) AS reads, \
                          quantileExactLowIf(0.5)(assumeNotNull(ms), {ok_open}) AS open_p50, \
                          quantileExactLowIf(0.5)(assumeNotNull(ms), {ok_read}) AS read_p50, \
                          if(countIf({failed}) = 0, [], \
                             arraySort(groupArrayIf(tuple(toUnixTimestamp64Milli(at), {failed}), {tried}))) AS tried \
                        FROM (SELECT relay_url_id, r.at AS at, r.type AS type, r.status AS status, r.reason AS reason, r.ms AS ms, \
                                r.http_status AS http_status, r.waits AS waits, {refused} AS refused, \
                                type = 'read' AND (r.challenged OR reason IN ({answers})) AS answers \
                              FROM (SELECT relay_url_id, arrayJoin(groupUniqArrayArray(runs)) AS r {last_days} GROUP BY relay_url_id) \
                              WHERE r.at >= {day}) \
                        GROUP BY relay_url_id) AS t ON t.relay_url_id = f.relay_url_id \
             LEFT JOIN (SELECT sha256, facts FROM docs FINAL WHERE facts != '' \
                          AND sha256 IN (SELECT {newest}.doc {month_days} GROUP BY relay_url_id)) AS d ON d.sha256 = f.n.doc \
             ORDER BY f.relay_url_id",
            month_days = days(month_ms),
            last_days = days(now_ms - DAY_MS),
            refused = refused_sql(),
            answers = CheckReason::ANSWERS
                .map(|r| serde_json::to_string(&r).unwrap_or_default().replace('"', "'"))
                .join(", "),
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the census facts of the relays"))
}

/// What a relay states in its NIP-11 document, as the census extracted it (`docs.facts`,
/// docs/spec/census.md#check-result).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Stated {
    pub(super) software: Option<String>,
    pub(super) version: Option<String>,
    pub(super) declared_nips: Option<Vec<u16>>,
    pub(super) limitation: Option<Limitation>,
    pub(super) retention: Option<Vec<RetentionEntry>>,
}

impl Stated {
    /// The fields of `facts`; none for the empty text, a document that no rule was read on. A text of another shape is
    /// a problem, never a document that states nothing.
    pub(super) fn read(facts: &str) -> Result<Stated, LookupError> {
        if facts.is_empty() {
            return Ok(Stated::default());
        }
        // serde reads an array into a struct too, by position
        let fields = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(facts);
        let stated = fields.and_then(|f| Stated::deserialize(serde_json::Value::Object(f)));
        stated.map_err(|e| LookupError::Row {
            view: "docs",
            detail: format!("the facts of a document: {e}"),
        })
    }

    fn asks(&self) -> Vec<Asks> {
        let states = |of: fn(&Limitation) -> Option<bool>| {
            self.limitation.as_ref().and_then(of) == Some(true)
        };
        let asks = [
            (states(|l| l.auth_required), Asks::Auth),
            (states(|l| l.payment_required), Asks::Payment),
        ];
        asks.iter().filter(|(is, _)| *is).map(|(_, a)| *a).collect()
    }
}

/// An address, and the country where the census placed it.
#[derive(clickhouse::Row, Deserialize)]
struct Placed {
    address: [u8; 16],
    country: String,
}

/// The country of each address that the census placed outside the CDN ranges, by its newest `geo` row that ran, of any
/// age: an address is looked up when it is new and when the edition of the database changes, not in every round
/// (docs/spec/census.md#checks).
pub(super) async fn countries(reads: &Reads<'_>) -> Result<HashMap<[u8; 16], String>, Error> {
    let rows: Vec<Placed> = reads
        .query(&format!(
            "SELECT g.address AS address, p.country AS country \
             FROM (SELECT assumeNotNull(ip) AS address, CAST(argMax(ifNull(ip_edition, ''), at) AS String) AS edition \
                   FROM checks WHERE type = 'geo' AND relay_url_id = 0 AND written_by < {COLLECT_METHOD} AND status != 'skip' \
                     AND ip IS NOT NULL GROUP BY address) AS g \
             INNER JOIN (SELECT ip, CAST(edition AS String) AS edition, toStringCutToZero(country) AS country \
                         FROM ip_info FINAL WHERE cdn = '') AS p \
               ON g.address = p.ip AND g.edition = p.edition \
             WHERE p.country != ''"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the countries of the addresses"))?;
    Ok(rows.into_iter().map(|r| (r.address, r.country)).collect())
}

/// `Line::refused` in SQL, from the same rule; `waits`: the answer had a `retry-after`.
fn refused_sql() -> String {
    let with = |waits| {
        let no = (100..600).filter(|s| Refusal::from_upgrade(*s, waits).is_some());
        let no: Vec<String> = no.map(|s| s.to_string()).collect();
        format!("waits = {waits} AND http_status IN ({})", no.join(", "))
    };
    format!(
        "(type = 'open' AND reason = 'http' AND ifNull({} OR {}, 0) OR type = 'read' AND reason IN ('rate-limited', 'blocked'))",
        with(false),
        with(true)
    )
}

/// The `limited` rounds of 24 h of a set of relays, and the relays that had them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LimitedCount {
    pub rounds: u64,
    pub relays: u64,
}

/// The relays whose rows one read of `limited_rounds` sorts (start value): about 900 rows each, so that the read stays
/// far below the least memory of a query.
const JUDGED_IN_ONE_READ: usize = 500;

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
            "SELECT relay_url_id, host FROM checks \
             WHERE type IN ('open', 'read', 'live') AND at >= fromUnixTimestamp64Milli(?) \
             GROUP BY relay_url_id, host \
             HAVING countIf(type != 'live' AND status = 'fail') > 0 \
                AND countIf(type = 'live' OR (type = 'open' AND http_status = 503 AND host_sockets > 0)) > 0 \
             ORDER BY relay_url_id",
        )
        .bind(day - LIVE_BUCKET_MS)
        .fetch_all()
        .await
        .map_err(ch_error("read the relays with a failed connection"))?;
    // From the last answered round that the 503 rule reads on.
    let from = day - LIMITED_503_MS;
    let rounds = store.rounds(system_time(from), system_time(now_ms)).await?;
    let keys: Vec<(u32, u32)> = relays
        .into_iter()
        .filter(|(relay, _)| of.contains(&RelayId(*relay)))
        .collect();
    let mut count = LimitedCount::default();
    let mut add = |lines: &[Line]| {
        let n = judge(&rounds, lines, now_ms)?.limited.count;
        count.rounds += n;
        count.relays += u64::from(n > 0);
        Ok::<_, LookupError>(())
    };
    for keys in keys.chunks(JUDGED_IN_ONE_READ) {
        let mut rows = lines(&reads, keys, from, now_ms).stream::<Line>();
        // Those of one relay, which come one after the other.
        let mut own: Vec<Line> = Vec::new();
        while let Some(row) = rows.next().await.map_err(ch_error(AT))? {
            if own
                .last()
                .is_some_and(|last| last.relay_url_id != row.relay_url_id)
            {
                add(&own)?;
                own.clear();
            }
            own.push(row);
        }
        add(&own)?;
    }
    Ok(count)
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
    /// Those of 24 h that are `limited`.
    pub(super) limited: Limited,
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
    let mut limited = Limited {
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
            // One set of rounds for both, so the limited ones of a day are among those of the week.
            if !census_at.contains(&round.at_ms)
                || !(now_ms - WEEK_MS..=now_ms).contains(&round.at_ms)
            {
                continue;
            }
            count(&mut success, round.outcome);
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
    let retry_after = row.retry_after.clone().filter(|_| http_status.is_some());
    LimitedAnswer::new(reason, http_status, retry_after).map_err(|e| bad(e.to_string()))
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
        blocked: l.reason == "blocked",
        http_status: l.http_status,
        retry_after: l.retry_after.clone(),
        server: l.server.clone(),
        cf_mitigated: l.cf_mitigated.clone(),
        via: l.via.clone(),
    });
    (n, newest.map(|l| l.at_ms), answer)
}

/// What the relay said no to in the checks of 7 days, by word; `readings` has those of collect that ended so.
pub(super) fn refused_by(lines: &[Line], readings: RefusedBy, now_ms: i64) -> RefusedBy {
    let mut by = readings;
    let is_of_week = |l: &&Line| l.at_ms >= now_ms - WEEK_MS && l.at_ms <= now_ms;
    for l in lines
        .iter()
        .filter(is_of_week)
        .filter(|l| l.status == "fail")
    {
        let status = l.http_status.filter(|_| l.refused());
        let n = match (l.kind.as_str(), l.reason.as_str(), status) {
            ("open", _, Some(401)) => &mut by.login,
            ("open", _, Some(402)) => &mut by.payment,
            ("open", _, Some(403 | 451)) => &mut by.blocked,
            ("open", _, Some(_)) | ("read", "rate-limited", _) => &mut by.rate,
            ("read", "auth-required" | "restricted", _) => &mut by.login,
            ("read", "payment-required", _) => &mut by.payment,
            ("read", "blocked", _) => &mut by.blocked,
            _ => continue,
        };
        *n += 1;
    }
    by
}

/// The newest `read` that the relay answered: when, and whether it asked for a login in the place of an event.
pub(super) fn last_read(lines: &[Line]) -> Option<(i64, bool)> {
    let asks = |l: &Line| match (l.status.as_str(), l.reason.as_str()) {
        ("ok", _) => Some((l.at_ms, false)),
        ("fail", "auth-required" | "restricted") => Some((l.at_ms, true)),
        _ => None,
    };
    let reads = lines.iter().filter(|l| l.kind == "read");
    reads.filter_map(asks).max()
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
