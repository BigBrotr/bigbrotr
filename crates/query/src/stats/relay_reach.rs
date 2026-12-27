//! `stats relay-reach`: how long each relay could be reached from this installation in the last days of the census, and
//! how fast it answered, from `relay_reach`. The two stay apart: no number holds both.

use std::collections::HashMap;

use bigbrotr_core::doc::{
    Cost, MIN_CHECKS, Missing, MissingWord, Network, Question, REACH_DAYS, Reach, RelayReach,
    RelayReachDoc, RelayReachDocFields, RelayReachFormat, RelayReachMeaning, RelayReachParams,
    StatsPage, share,
};
use bigbrotr_core::url::RelayUrl;
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range};
use super::frame::{Frame, Origin, Reads, Start, Tables, bad, canonical};
use super::months::broken;
use super::place::{ADDRESSES, Place, of_relays, place_of, urls};
use crate::cost::costed;
use crate::doors::USE_SQL;
use crate::error::date;
use crate::{Budget, Query, ReadError, Rest};

const TABLE: &str = "relay_reach";
pub(super) const TABLES: Tables = Tables {
    needed: &[TABLE],
    daily: &[],
    monthly: &[],
    by_run: None,
    origin: Origin::Census,
};
const VIEW: &str = "bb.relay_reach";

/// The longest window, a year.
pub const MAX_REACH_DAYS: u16 = 366;

#[derive(Clone, Debug)]
pub struct RelayReachAsk {
    /// The window: this many ended days.
    pub days: u64,
    /// The share of a relay with fewer checks in the window is null.
    pub min_checks: u64,
    /// The relays of this network; `None`: of every one.
    pub network: Option<Network>,
    pub relay: Option<RelayUrl>,
    /// A day: refused, as the table keeps one state of each day.
    pub as_of: Option<u16>,
}

impl Default for RelayReachAsk {
    fn default() -> RelayReachAsk {
        RelayReachAsk {
            days: REACH_DAYS,
            min_checks: MIN_CHECKS,
            network: None,
            relay: None,
            as_of: None,
        }
    }
}

/// The ended days of a question.
#[derive(Clone, Copy)]
struct Days {
    last: u16,
    count: u64,
}

impl Days {
    fn first(self) -> u16 {
        let before = u16::try_from(self.count.saturating_sub(1)).unwrap_or(u16::MAX);
        self.last.saturating_sub(before)
    }
}

/// The time of one relay in the window.
#[derive(Row, Deserialize)]
struct Time {
    id: u32,
    url: String,
    network: String,
    reachable_s: u64,
    unreachable_s: u64,
    unknown_s: u64,
    refused_s: u64,
    checks: u64,
    /// The share as a number of the same order; 0 for none.
    rank: u64,
}

/// The medians of the times of one relay in the window, and how many times each is of.
#[derive(Clone, Copy, Default, Row, Deserialize)]
struct Latency {
    id: u32,
    open_p50_ms: Option<u32>,
    open_values: u64,
    read_p50_ms: Option<u32>,
    read_values: u64,
}

impl Time {
    /// The item of the window. `None` for a network that no relay of the census has.
    fn item(self, latency: Latency, days: Days, min_checks: u64) -> Option<RelayReach> {
        let all = [Network::Clearnet, Network::Tor, Network::I2p, Network::Loki];
        let network = all.into_iter().find(|n| n.as_str() == self.network)?;
        let mut reach = RelayReach {
            relay: self.url,
            network,
            as_of: date(days.last.into()),
            days: days.count,
            reachable_s: self.reachable_s,
            unreachable_s: self.unreachable_s,
            unknown_s: self.unknown_s,
            refused_s: self.refused_s,
            reachable_share: None,
            checks: self.checks,
            open_p50_ms: latency.open_p50_ms,
            read_p50_ms: latency.read_p50_ms,
            open_values: latency.open_values,
            read_values: latency.read_values,
        };
        reach.reachable_share = reach.measured_share(min_checks);
        Some(reach)
    }
}

/// The reach of the relays, the largest share first, and those with no share last.
pub async fn relay_reach(
    q: &Query,
    ask: &RelayReachAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<RelayReachDoc, ReadError> {
    costed(q, budget, async {
        if !(1..=MAX_REACH_DAYS.into()).contains(&ask.days) {
            return Err(bad("days", "not a number of days from 1 to 366"));
        }
        let mut filter = Filter::default();
        filter.read("days", &ask.days, &REACH_DAYS);
        filter.read("min_checks", &ask.min_checks, &MIN_CHECKS);
        if let Some(network) = ask.network {
            filter.arg("--network", network.as_str());
        }
        if let Some(url) = &ask.relay {
            filter.relay("relay", url);
        }

        let r = Reads::new(q, budget).with_fix(&["fewer days", USE_SQL]);
        let asked = (filter, &Range::default());
        let start = Start::Page(ask.as_of, page);
        let mut frame: Frame<2> =
            Frame::open(r, Question::RelayReach, asked, &TABLES, start).await?;
        let days = Days {
            last: frame.day,
            count: ask.days,
        };
        let (first, last) = (date(days.first().into()), date(days.last.into()));
        frame.word(format!("{first}..{last}"));
        let relay = match &ask.relay {
            Some(url) => Some(canonical(r, url).await?.0),
            None => None,
        };

        // with the census off there is no list, so no page of one
        let mut found = if frame.is_off {
            Vec::new()
        } else {
            times(r, ask, (relay, days), &frame).await?
        };
        let has_next = found.len() > frame.limit;
        found.truncate(frame.limit);
        let next = found.last().filter(|_| has_next);
        let next = next.map(|t| frame.next([t.rank, t.id.into()]));
        let items = items(r, found, days, ask.min_checks).await?;
        let mut missing = Missing::default();
        let items = frame.known(q, items, ("items", &[]), &mut missing);
        let params = RelayReachParams {
            days: ask.days,
            min_checks: ask.min_checks,
            network: ask.network,
        };
        let doc = RelayReachDoc::try_from(RelayReachDocFields {
            format: RelayReachFormat::V1,
            meaning: RelayReachMeaning::Sentence,
            params,
            items,
            missing,
            complete: frame.complete(),
            citation: frame.citation_with(&params)?,
            page: StatsPage {
                next,
                plan: "stats.relay_reach".to_owned(),
                cost: Cost::default(),
            },
        });
        Ok(q.give(doc.map_err(broken(VIEW))?))
    })
    .await
}

/// The times of the page of `frame`, and one more when others follow.
async fn times(
    r: Reads<'_>,
    ask: &RelayReachAsk,
    (relay, days): (Option<u32>, Days),
    frame: &Frame<2>,
) -> Result<Vec<Time>, ReadError> {
    let network = ask.network.map(|n| format!("u.network = '{}'", n.as_str()));
    let (after, (text, number)): (Option<String>, Place) = match frame.key {
        Some([rank, relay]) => (
            Some(format!(
                "(rank < {rank} OR rank = {rank} AND u.place > ({{text:String}}, {{number:UInt32}}))"
            )),
            place_of(r, relay).await?,
        ),
        None => (None, Place::default()),
    };
    let conditions: Vec<String> = [network, after].into_iter().flatten().collect();
    let conditions = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };
    let sql = by_share(
        &seconds(days, &relay.map(|id| of_relays([id])).unwrap_or_default()),
        ask.min_checks,
        &format!(
            "{conditions} ORDER BY rank DESC, u.place LIMIT {}",
            frame.limit + 1
        ),
    );
    let number = number.to_string();
    let params: &[(&str, &str)] = &[("text", &text), ("number", &number)];
    let params = if frame.key.is_some() { params } else { &[] };
    r.rows("reach of the relays", &sql, params).await
}

/// The statement of the times `of` each relay with its URL and its share, with the conditions and the order `rest`.
fn by_share(of: &str, min_checks: u64, rest: &str) -> String {
    // the bits of two shares, which are 0 or more, have the order of the shares
    format!(
        "SELECT u.id AS id, u.url AS url, toString(u.network) AS network, w.up AS reachable_s, w.down AS unreachable_s, \
                w.unknown AS unknown_s, w.refused AS refused_s, w.n AS checks, \
                if(w.n < {min_checks} OR w.up + w.down = 0, 0, reinterpretAsUInt64(w.up / (w.up + w.down)) + 1) AS rank \
         FROM {of} AS w INNER JOIN {urls} AS u ON u.id = w.canonical {rest}",
        urls = urls(),
    )
}

/// The rows of `days` that count, of the addresses that the condition `of` takes, with `columns`. An address that became
/// an alias keeps its rows of the days before: of one relay and day the row of its own address stands, else that of the
/// alias with the most checks, so that no second counts twice.
fn standing(days: Days, of: &str, columns: &str) -> String {
    let window = format!(
        "day BETWEEN toDate({}) AND toDate({})",
        days.first(),
        days.last
    );
    format!(
        "(SELECT relay, {columns} FROM bigbrotr.relay_reach FINAL \
          WHERE {window}{of} AND (relay, day) NOT IN ( \
            SELECT relay, day FROM ( \
              SELECT t.relay AS relay, t.day AS day, row_number() OVER ( \
                       PARTITION BY a.canonical, t.day ORDER BY t.relay != a.canonical, t.checks DESC, t.relay) AS place \
              FROM (SELECT relay, day, checks FROM bigbrotr.relay_reach FINAL WHERE {window} AND relay IN ( \
                      SELECT arrayJoin([id, canonical]) FROM {ADDRESSES} WHERE id != canonical)) AS t \
              INNER JOIN {ADDRESSES} AS a ON a.id = t.relay) \
            WHERE place > 1))"
    )
}

/// The seconds and the checks of `days` by relay, as a table of a statement; `of` is a condition on the address.
fn seconds(days: Days, of: &str) -> String {
    let rows = standing(
        days,
        of,
        "reachable_s, unreachable_s, unknown_s, refused_s, checks",
    );
    format!(
        "(SELECT a.canonical AS canonical, sum(t.up) AS up, sum(t.down) AS down, sum(t.unknown) AS unknown, \
                 sum(t.refused) AS refused, sum(t.n) AS n \
          FROM (SELECT relay, sum(reachable_s) AS up, sum(unreachable_s) AS down, sum(unknown_s) AS unknown, \
                       sum(refused_s) AS refused, sum(checks) AS n FROM {rows} GROUP BY relay) AS t \
          INNER JOIN {ADDRESSES} AS a ON a.id = t.relay GROUP BY a.canonical)"
    )
}

/// The items of `found`, with their medians: the times of the relays of one page alone are read, as they are most of the
/// bytes of the table.
async fn items(
    r: Reads<'_>,
    found: Vec<Time>,
    days: Days,
    min_checks: u64,
) -> Result<Vec<RelayReach>, ReadError> {
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT a.canonical AS id, \
                if(open_values = 0, NULL, quantileExactLowArray(0.5)(t.open_ms)) AS open_p50_ms, \
                sum(length(t.open_ms)) AS open_values, \
                if(read_values = 0, NULL, quantileExactLowArray(0.5)(t.read_ms)) AS read_p50_ms, \
                sum(length(t.read_ms)) AS read_values \
         FROM {rows} AS t INNER JOIN {ADDRESSES} AS a ON a.id = t.relay GROUP BY a.canonical",
        rows = standing(
            days,
            &of_relays(found.iter().map(|t| t.id)),
            "open_ms, read_ms"
        ),
    );
    let latencies: Vec<Latency> = r.rows("times of the relays", &sql, &[]).await?;
    let latencies: HashMap<u32, Latency> = latencies.into_iter().map(|l| (l.id, l)).collect();
    let item = |time: Time| {
        let latency = latencies.get(&time.id).copied().unwrap_or_default();
        time.item(latency, days, min_checks)
    };
    Ok(found.into_iter().filter_map(item).collect())
}

/// The reach of the relay with the registry number `relay` in the window of a request with no parameter, up to the last
/// day of the census, or why there is none.
pub(super) async fn of_relay(
    r: Reads<'_>,
    relay: u32,
) -> Result<Result<RelayReach, MissingWord>, ReadError> {
    let days = match last_days(r).await? {
        Ok(days) => days,
        Err(word) => return Ok(Err(word)),
    };
    let sql = by_share(&seconds(days, &of_relays([relay])), MIN_CHECKS, "");
    let found: Vec<Time> = r.rows("reach of one relay", &sql, &[]).await?;
    let item = items(r, found, days, MIN_CHECKS).await?.pop();
    Ok(item.ok_or(MissingWord::NotMeasured))
}

/// The reach of every relay that has a share in the window of a request with no parameter, by its registry number, with
/// its place in its network, or why no relay has one.
pub(super) async fn reach(
    q: &Query,
    rest: Rest,
) -> Result<Result<HashMap<u32, Reach>, MissingWord>, ReadError> {
    let r = Reads::of_part(q, rest);
    let days = match last_days(r).await? {
        Ok(days) => days,
        Err(word) => return Ok(Err(word)),
    };
    let sql = format!(
        "SELECT w.canonical AS id, w.up AS reachable, w.down AS not_reachable, w.unknown AS not_judged, \
                rank() OVER (PARTITION BY u.network ORDER BY w.up / (w.up + w.down) DESC) AS place, \
                count() OVER (PARTITION BY u.network) AS places \
         FROM {} AS w INNER JOIN (SELECT id, argMax(network, discovered_at) AS network FROM bigbrotr.relays GROUP BY id) AS u \
           ON u.id = w.canonical WHERE w.n >= {MIN_CHECKS} AND w.up + w.down > 0",
        seconds(days, "")
    );
    let rows: Vec<(u32, u64, u64, u64, u64, u64)> =
        r.rows("reach of every relay", &sql, &[]).await?;
    let of = rows
        .into_iter()
        .filter_map(|(relay, up, down, unknown_s, place, places)| {
            let measured_s = up.checked_add(down)?;
            let reach = Reach {
                reachable_share: share(up, measured_s)?,
                measured_s,
                unknown_s,
                place,
                places,
            };
            Some((relay, reach))
        });
    Ok(Ok(of.collect()))
}

/// The window of a request with no parameter, up to the last day of the census that the table holds, or why there is
/// none: before the first day, and while the census does not run, when the window would be of days gone by.
async fn last_days(r: Reads<'_>) -> Result<Result<Days, MissingWord>, ReadError> {
    if !r.within(async { Ok(r.q.runs_census().await?) }).await? {
        return Ok(Err(MissingWord::NotMeasured));
    }
    let last = r.within(r.q.last_day(&[TABLE], r.rest)).await?.ok();
    let days = last.map(|last| Days {
        last,
        count: REACH_DAYS,
    });
    Ok(days.ok_or(MissingWord::NotYet))
}
