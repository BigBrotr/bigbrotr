//! `stats relay-reach`: how long each relay could be reached from this installation in the last days of the census, and
//! how fast it answered, from `bb.relay_reach`. The two stay apart: no number holds both.

use std::collections::HashMap;

use bigbrotr_core::doc::{
    MIN_CHECKS, Missing, MissingWord, Network, Question, REACH_DAYS, Reach, RelayReach,
    RelayReachDoc, RelayReachDocFields, RelayReachFormat, RelayReachMeaning, RelayReachParams,
    StatsPage, share,
};
use bigbrotr_core::url::RelayUrl;
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range};
use super::frame::{Frame, Origin, Reads, Start, Tables, bad, canonical};
use super::months::broken;
use super::place::{Place, place_of, urls};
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

/// The window of one relay.
#[derive(Row, Deserialize)]
struct Window {
    id: u32,
    url: String,
    network: String,
    reachable_s: u64,
    unreachable_s: u64,
    unknown_s: u64,
    refused_s: u64,
    checks: u64,
    open_p50_ms: Option<u32>,
    open_values: u64,
    read_p50_ms: Option<u32>,
    read_values: u64,
    /// The share as a number of the same order; 0 for none.
    rank: u64,
}

impl Window {
    /// The item of the `days` up to `day`. `None` for a network that no relay of the census has.
    fn item(self, (day, days): (u16, u64), min_checks: u64) -> Option<RelayReach> {
        let all = [Network::Clearnet, Network::Tor, Network::I2p, Network::Loki];
        let network = all.into_iter().find(|n| n.as_str() == self.network)?;
        let mut reach = RelayReach {
            relay: self.url,
            network,
            as_of: date(day.into()),
            days,
            reachable_s: self.reachable_s,
            unreachable_s: self.unreachable_s,
            unknown_s: self.unknown_s,
            refused_s: self.refused_s,
            reachable_share: None,
            checks: self.checks,
            open_p50_ms: self.open_p50_ms,
            read_p50_ms: self.read_p50_ms,
            open_values: self.open_values,
            read_values: self.read_values,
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
    let mut frame: Frame<2> = Frame::open(r, Question::RelayReach, asked, &TABLES, start).await?;
    let first = frame
        .day
        .saturating_sub(u16::try_from(ask.days - 1).unwrap_or(0));
    frame.word(format!(
        "{}..{}",
        date(first.into()),
        date(frame.day.into())
    ));
    let relay = match &ask.relay {
        Some(url) => Some(canonical(r, url).await?.0),
        None => None,
    };

    let mut found = windows(r, ask, relay, &frame).await?;
    let has_next = found.len() > frame.limit;
    found.truncate(frame.limit);
    let next = found.last().filter(|_| has_next);
    let next = next.map(|w| frame.next([w.rank, w.id.into()]));
    let window = (frame.day, ask.days);
    let items = found.into_iter();
    let items = items
        .filter_map(|w| w.item(window, ask.min_checks))
        .collect();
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
        },
    });
    Ok(q.give(doc.map_err(broken(VIEW))?))
}

/// The windows of the page of `frame`, and one more when others follow.
async fn windows(
    r: Reads<'_>,
    ask: &RelayReachAsk,
    relay: Option<u32>,
    frame: &Frame<2>,
) -> Result<Vec<Window>, ReadError> {
    let network = ask.network.map(|n| format!("u.network = '{}'", n.as_str()));
    let one = relay.map(|id| format!("u.id = {id}"));
    let (after, (text, number)): (Option<String>, Place) = match frame.key {
        Some([rank, relay]) => (
            Some(format!(
                "(rank < {rank} OR rank = {rank} AND u.place > ({{text:String}}, {{number:UInt32}}))"
            )),
            place_of(r, relay).await?,
        ),
        None => (None, Place::default()),
    };
    let conditions: Vec<String> = [network, one, after].into_iter().flatten().collect();
    let conditions = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };
    let sql = of_windows(
        (ask.days, ask.min_checks),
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

/// The statement of the windows that `rest`, the conditions on `u` and `w` and the order, takes.
fn of_windows((days, min_checks): (u64, u64), rest: &str) -> String {
    // the bits of two shares, which are 0 or more, have the order of the shares
    format!(
        "SELECT u.id AS id, u.url AS url, toString(u.network) AS network, w.reachable_s AS reachable_s, \
                w.unreachable_s AS unreachable_s, w.unknown_s AS unknown_s, w.refused_s AS refused_s, \
                w.checks AS checks, w.open_p50_ms AS open_p50_ms, w.open_values AS open_values, \
                w.read_p50_ms AS read_p50_ms, w.read_values AS read_values, \
                if(w.checks < {min_checks} OR w.reachable_s + w.unreachable_s = 0, 0, \
                   reinterpretAsUInt64(w.reachable_s / (w.reachable_s + w.unreachable_s)) + 1) AS rank \
         FROM {VIEW}(days = {days}) AS w INNER JOIN {urls} AS u ON u.url = w.relay {rest}",
        urls = urls(),
    )
}

/// The reach of the relay with the registry number `relay` in the window of a request with no parameter, up to the last
/// day of the census, or the word for why it is not known.
pub(super) async fn of_relay(
    r: Reads<'_>,
    relay: u32,
) -> Result<Result<RelayReach, MissingWord>, ReadError> {
    let Some(day) = last_day(r).await? else {
        return Ok(Err(MissingWord::NotMeasured));
    };
    let sql = of_windows((REACH_DAYS, MIN_CHECKS), &format!("WHERE u.id = {relay}"));
    let found: Vec<Window> = r.rows("reach of one relay", &sql, &[]).await?;
    let window = found.into_iter().next();
    let reach = window.and_then(|w| w.item((day, REACH_DAYS), MIN_CHECKS));
    Ok(reach.ok_or(MissingWord::NotMeasured))
}

/// The reach of every relay that has a share in the window of a request with no parameter, by its registry number, as the
/// relay list shows it; none while the census does not run.
pub(crate) async fn reach(q: &Query, rest: Rest) -> Result<HashMap<u32, Reach>, ReadError> {
    let r = Reads::of_part(q, rest);
    if last_day(r).await?.is_none() {
        return Ok(HashMap::new());
    }
    let sql = format!(
        "SELECT u.id, w.reachable_s, w.unreachable_s, w.unknown_s FROM {VIEW}(days = {REACH_DAYS}) AS w \
         INNER JOIN {urls} AS u ON u.url = w.relay WHERE w.checks >= {MIN_CHECKS}",
        urls = urls(),
    );
    let rows: Vec<(u32, u64, u64, u64)> = r.rows("reach of every relay", &sql, &[]).await?;
    let of = rows.into_iter().filter_map(|(relay, up, down, unknown_s)| {
        let measured_s = up.checked_add(down)?;
        let reach = Reach {
            reachable_share: share(up, measured_s)?,
            measured_s,
            unknown_s,
        };
        Some((relay, reach))
    });
    Ok(of.collect())
}

/// The last day of the census that the table holds. `None` before the first one, and while the census does not run: the
/// window is then of days gone by.
async fn last_day(r: Reads<'_>) -> Result<Option<u16>, ReadError> {
    if !r.within(async { Ok(r.q.runs_census().await?) }).await? {
        return Ok(None);
    }
    Ok(r.within(r.q.last_day(&[TABLE], r.rest)).await?.ok())
}
