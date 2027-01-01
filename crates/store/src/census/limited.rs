//! The `limited` rounds of the relays, from the `checks` rows of both writers and the `rounds` slices: each outcome is the
//! one `relay_state::judge` gives. No rule of a round is here.

use std::collections::HashSet;

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::relay_state::{
    self, Attempt, CheckReason, LIMITED_503_MS, Open, Outcome, Read, Relay, Slice, Writer,
};
use serde::Deserialize;

use crate::census_reads::{self, word};
use crate::lookup::LookupError;
use crate::reading::{self, Reading};
use crate::writer::COLLECT_METHOD;
use crate::{Error, Store, ch_error};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
/// A `live` row starts at most one bucket before a slice that it overlaps (docs/spec/census.md#health-evidence).
const LIVE_BUCKET_MS: i64 = 300_000;

/// One `checks` row as the rule of a round reads it: the columns of `open`, `read` and `live`
/// (docs/spec/census.md#check-result), the enums as their words.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
struct Line {
    relay_url_id: u32,
    kind: String,
    at_ms: i64,
    written_by: u8,
    status: String,
    reason: String,
    http_status: Option<u16>,
    host_sockets: u16,
    retry_after: Option<String>,
    cf_mitigated: Option<String>,
    auth_challenge: u8,
    /// `live`: the last message of the bucket; `at` for every other row.
    last_at_ms: i64,
}

const AT: &str = "read the checks of a relay";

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
}

/// The `open`, `read` and `live` rows of both writers of the relays `of`, each with its host, from `from_ms` to `to_ms`:
/// the read of them, `Line` by `Line`, relay after relay, each in `at` order, the `open` of a connection before its `read`; a `live` row also when it starts
/// in the bucket before.
fn lines(reads: &Reading, of: &[(u32, u32)], from_ms: i64, to_ms: i64) -> reading::Read {
    reads
        .query(
            "SELECT DISTINCT relay_url_id, toString(type) AS kind, toUnixTimestamp64Milli(at) AS at_ms, written_by, toString(status) AS status, \
               toString(reason) AS reason, http_status, host_sockets, \
               CAST(retry_after AS Nullable(String)) AS retry_after, \
               CAST(cf_mitigated AS Nullable(String)) AS cf_mitigated, \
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

/// The `limited` rounds of 24 h of a set of relays, and the relays that had them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LimitedCount {
    pub rounds: u64,
    pub relays: u64,
}

/// The relays whose rows one read of `limited_rounds` sorts (start value): about 900 rows each, so that the read stays
/// far below the least memory of a query.
const JUDGED_IN_ONE_READ: usize = 500;

/// The `limited` rounds in the 24 h before `now_ms` of the relays `of`: the rule is `judge`. Only the relays with a failed connection in the 24 h, and with a socket that delivered in them or a 503
/// while a socket to the host was open, are judged: no other relay has such a round.
pub async fn limited_rounds(
    store: &Store,
    of: &HashSet<RelayId>,
    now_ms: i64,
) -> Result<LimitedCount, LookupError> {
    let reads = store.reading();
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
    let rounds = store
        .rounds(
            crate::lookup::system_time(from),
            crate::lookup::system_time(now_ms),
        )
        .await?;
    let keys: Vec<(u32, u32)> = relays
        .into_iter()
        .filter(|(relay, _)| of.contains(&RelayId(*relay)))
        .collect();
    let mut count = LimitedCount::default();
    let mut add = |lines: &[Line]| {
        let n = judge(&rounds, lines, now_ms)?;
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

/// The connections of `lines`, as `core::relay_state` judges them: each `open` row with the first `read` row of its writer
/// at or after it and before the next `open` of that writer.
fn connections(lines: &[Line]) -> Result<Vec<Attempt>, Error> {
    let mut out: Vec<Attempt> = Vec::new();
    for l in lines {
        match l.kind.as_str() {
            "open" => out.push(Attempt {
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
            }),
            "read" => {
                let last = out.iter_mut().rev().find(|a| a.writer == l.writer());
                if let Some(attempt) = last.filter(|a| a.read.is_none()) {
                    attempt.read = Some(Read {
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

/// The `limited` rounds of the last 24 h: the slices of `rounds` in order, with the rows of `lines`, from an `active` relay with no answered round
/// yet: each outcome is the one `relay_state::judge` gives, with the rows of both writers. The caller reads the rows
/// from `LIMITED_503_MS` before the 24 h on, so the last answered round that the 503 rule reads is among them. A census round is a round of a census connection: the
/// rounds that the census rows of the slice make alone (no `live` row, no row of collect) say which rounds of the
/// slice are the census's, so a slice that only a `live` row or collect answered has none.
fn judge(rounds: &[census_reads::Round], lines: &[Line], now_ms: i64) -> Result<u64, Error> {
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
    let mut limited = 0;
    for r in rounds {
        let lo = conns.partition_point(|c| c.at_ms < r.started_ms);
        let hi = conns.partition_point(|c| c.at_ms < r.finished_ms);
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
            attempts: inside.to_vec(),
        };
        let census = Slice {
            live: Vec::new(),
            attempts: inside
                .iter()
                .filter(|c| c.writer == Writer::Census)
                .copied()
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
        let is_one = |x: &&relay_state::Round| {
            x.outcome == Outcome::Limited
                && (now_ms - DAY_MS..=now_ms).contains(&x.at_ms)
                && census_at.contains(&x.at_ms)
        };
        limited += crate::count(judged.iter().filter(is_one).count());
    }
    Ok(limited)
}
