//! `stats overlap`: the pairs of relays that hold the same events, from `overlap`, which keeps the 1,000 relays with the
//! most events of each month. For a relay outside them the pairs are counted from the sightings of the month, when that
//! fits the budget. The content groups are those of the statement of the monthly job, with the thresholds of the request.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    ContentGroups, Denominator, Form, GROUP_CONTAINMENT, GROUP_MIN_SHARED, Missing, MonthGroups,
    NotStored, OverlapDoc, OverlapFormat, OverlapMeaning, OverlapPair, OverlapParams, Period,
    Question, share,
};
use bigbrotr_core::url::RelayUrl;
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, LAST_MONTH, Paging, Range, Since, first_day, next_month};
use super::events::one_period;
use super::frame::{Frame, OF_PAIRS, Origin, Reads, Start, Tables, bad, canonical, kept_months};
use super::groups::Sort;
use super::place::{Place, places, urls};
use super::relay::is_collected;
use crate::cost::answered;
use crate::cursor::not_one;
use crate::denominator::{month_name, month_of};
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["overlap"],
    daily: &[],
    monthly: &[],
    by_run: Some(OF_PAIRS),
    origin: Origin::Sightings,
};

/// The recipe of docs/spec/api.md#sql-recipes that counts one pair from the record.
const RECIPE: u32 = 13;

/// The months of a page at most, so that its groups fit the time of a request. A start value: one year. The content groups
/// of a month take most of the time of an answer, whatever the items of the page, and they are read in turn, as a request
/// has one slot: 12 months of 1,000 relays with 2 CPU slots take 0.6 to 3.6 s (measured).
const MONTHS: usize = 12;

/// The relays of the stored set of a month (docs/spec/statistics.md#monthly).
pub const MOST_LARGEST: u16 = 1_000;

/// The groups of a month, one row for each relay of its stored set.
const CONTENT_GROUPS: &str = include_str!("../../../jobs/sql/content_groups.sql");

#[derive(Clone, Debug)]
pub struct OverlapAsk {
    pub range: Range,
    /// The pairs of this relay.
    pub relay: Option<RelayUrl>,
    /// This one pair, `relay_a` and `relay_b`; not together with `relay`.
    pub pair: Option<(RelayUrl, RelayUrl)>,
    /// Only the pairs between so many relays, those with the most events of the month; for the pairs of every relay alone.
    pub largest: Option<u16>,
    pub sort: Sort,
    /// The containment, both ways, that joins two relays in one content group.
    pub group_containment: f64,
    /// The least number of shared events that joins them.
    pub group_min_shared: u64,
    /// An insert day: refused, as the table keeps only its last state.
    pub as_of: Option<u16>,
}

impl Default for OverlapAsk {
    fn default() -> OverlapAsk {
        OverlapAsk {
            range: Range::default(),
            relay: None,
            pair: None,
            largest: None,
            sort: Sort::default(),
            group_containment: GROUP_CONTAINMENT,
            group_min_shared: GROUP_MIN_SHARED,
            as_of: None,
        }
    }
}

/// A pair of one month: the two relays, the events that they share, and those of each.
pub(super) struct Pair {
    pub(super) month: u32,
    /// The insert day of the run that counted the month.
    pub(super) as_of: u16,
    a: (u32, String),
    pub(super) b: (u32, String),
    pub(super) shared: u64,
    events_a: u64,
    events_b: u64,
    pub(super) jaccard: f64,
    pub(super) a_in_b: f64,
    pub(super) b_in_a: f64,
    pub(super) form: Form,
}

impl Pair {
    /// `None` when one of the two has no event: no share is known.
    fn new(
        (month, as_of): (u32, u16),
        (a, b): ((u32, String), (u32, String)),
        [shared, events_a, events_b]: [u64; 3],
        form: Form,
    ) -> Option<Pair> {
        let union = events_a.checked_add(events_b)?.checked_sub(shared)?;
        Some(Pair {
            month,
            as_of,
            a,
            b,
            shared,
            events_a,
            events_b,
            jaccard: share(shared, union)?,
            a_in_b: share(shared, events_a)?,
            b_in_a: share(shared, events_b)?,
            form,
        })
    }
}

/// The pairs of each month, the oldest month first or the most shared events, then by the places of the two relays (`place`).
pub async fn overlap(
    q: &Query,
    ask: &OverlapAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<OverlapDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        if !(0.0..=1.0).contains(&ask.group_containment) {
            return Err(bad("group_containment", "not a share from 0 to 1"));
        }
        if ask.relay.is_some() && ask.pair.is_some() {
            return Err(bad("relay", "it cannot stand beside relay_a and relay_b"));
        }
        if ask
            .largest
            .is_some_and(|n| !(2..=MOST_LARGEST).contains(&n))
        {
            return Err(bad("largest", "not a number of relays from 2 to 1000"));
        }
        if ask.largest.is_some() && (ask.relay.is_some() || ask.pair.is_some()) {
            return Err(bad(
                "largest",
                "it cannot stand beside relay, relay_a or relay_b",
            ));
        }
        if ask.sort == Sort::Events {
            if ask.pair.is_some() {
                return Err(bad("sort", "one pair has one item a month"));
            }
            one_period(&ask.range, Period::Month)?;
        }
        let r = Reads::new(q, budget);
        let start = Start::Page(ask.as_of, page);
        let filter = filter(ask);
        let mut frame: Frame<3> = Frame::open(r, Question::Overlap, filter, &TABLES, start).await?;
        let which = Which {
            sort: ask.sort,
            largest: ask.largest,
        };
        let end = End {
            pairs: frame.limit,
            months: MONTHS,
        };
        let (mut found, mut not_stored) = match (&ask.pair, &ask.relay) {
            (Some((a, b)), _) => {
                let (a, b) = (canonical(r, a).await?, canonical(r, b).await?);
                if a.0 == b.0 {
                    return Err(bad("relay_b", "it is the same relay as relay_a"));
                }
                let month = frame.key.map(|[month, _, _]| number(month)).transpose()?;
                one_pair(r, (a, b), &frame, month, ask.range.since != Since::All).await?
            }
            (None, relay) => {
                let relay = match relay {
                    Some(url) => Some(canonical(r, url).await?),
                    None => None,
                };
                let found = pairs(r, (relay.as_ref(), which), &frame.runs, frame.key, end).await?;
                if let Some((id, _)) = relay.filter(|_| found.0.is_empty()) {
                    frame.is_collected = is_collected(r, id).await?;
                }
                found
            }
        };
        let has_next = end.is_passed(&found);
        found.truncate(end.of(&found));
        let mut next = None;
        if let Some(last) = found.last().filter(|_| has_next) {
            // the months after the last item of the page are those of the next one
            not_stored.retain(|month| *month < last.month);
            let first = match ask.sort {
                Sort::Start => last.month.into(),
                Sort::Events => last.shared,
            };
            next = Some(frame.next([first, last.a.0.into(), last.b.0.into()]));
        }

        let of_page: BTreeMap<u32, u16> = found.iter().map(|p| (p.month, p.as_of)).collect();
        let mut months = Vec::with_capacity(of_page.len());
        for month in of_page.keys() {
            months.push(groups(r, *month, ask).await?);
        }
        let kept = frame.kept("overlap", &of_page);
        let items = found.into_iter().map(|p| OverlapPair {
            month: month_name(p.month),
            as_of: date(p.as_of.into()),
            jaccard: p.jaccard,
            a_in_b: p.a_in_b,
            b_in_a: p.b_in_a,
            relay_a: p.a.1,
            relay_b: p.b.1,
            shared: p.shared,
            events_a: p.events_a,
            events_b: p.events_b,
            form: p.form,
        });
        let items: Vec<OverlapPair> = items.collect();
        let mut missing = Missing::default();
        let complete = frame.complete(&mut missing);
        let page = frame.page(next);
        Ok(q.give(OverlapDoc {
            format: OverlapFormat::V1,
            meaning: OverlapMeaning::Sentence,
            params: OverlapParams {
                group_containment: ask.group_containment,
                group_min_shared: ask.group_min_shared,
            },
            range: frame.range(),
            groups: ContentGroups {
                group_containment: ask.group_containment,
                group_min_shared: ask.group_min_shared,
                months,
            },
            items: if not_stored.is_empty() {
                frame.known(q, items, ("items", &[]), &mut missing)?
            } else {
                Some(items)
            },
            not_stored: of_not_stored(not_stored),
            not_recorded: frame.months_not_recorded(),
            missing,
            complete,
            kept: kept_months(kept),
            citation: frame.citation(Denominator::None),
            page,
        }))
    })
    .await
}

/// `not_stored` of a document.
pub(super) fn of_not_stored(months: Vec<u32>) -> Vec<NotStored> {
    let month = |month| NotStored {
        month: month_name(month),
        recipe: RECIPE,
    };
    months.into_iter().map(month).collect()
}

/// A stored pair with the insert day of its run, and the events of each of its two relays alone.
#[derive(Row, Deserialize)]
struct Stored {
    run: u16,
    a: u32,
    url_a: String,
    b: u32,
    url_b: String,
    shared: u64,
    of_a: u64,
    of_b: u64,
}

/// Which of the pairs of a month, and in which order.
#[derive(Clone, Copy, Default)]
pub(super) struct Which {
    sort: Sort,
    largest: Option<u16>,
}

/// Where a list of pairs begins: after the pair with these places, of this month or, with `Sort::Events`, with so many
/// shared events.
struct After {
    first: u64,
    a: Place,
    b: Place,
}

/// Where a list of pairs ends.
#[derive(Clone, Copy)]
pub(super) struct End {
    pairs: usize,
    months: usize,
}

impl End {
    pub(super) const NONE: End = End {
        pairs: usize::MAX,
        months: usize::MAX,
    };

    /// How many of `found` come before the end.
    fn of(self, found: &[Pair]) -> usize {
        let mut months = BTreeSet::new();
        let is_before = |p: &&Pair| {
            months.insert(p.month);
            months.len() <= self.months
        };
        found.iter().take(self.pairs).take_while(is_before).count()
    }

    fn is_passed(self, found: &[Pair]) -> bool {
        self.of(found) < found.len()
    }
}

fn filter(ask: &OverlapAsk) -> Filter {
    let mut filter = Filter::new(Period::Month);
    filter.range(&ask.range);
    let pair = ask.pair.as_ref();
    for (name, url) in [
        ("relay", ask.relay.as_ref()),
        ("relay_a", pair.map(|(a, _)| a)),
        ("relay_b", pair.map(|(_, b)| b)),
    ] {
        if let Some(url) = url {
            filter.relay(name, url);
        }
    }
    if let Some(n) = ask.largest {
        filter.word(format!("the {n} relays with the most events"));
        filter.arg("largest", &n.to_string());
    }
    filter.sort(ask.sort);
    if ask.group_containment.to_bits() != GROUP_CONTAINMENT.to_bits() {
        filter.word(format!("group_containment {}", ask.group_containment));
        filter.arg("group_containment", &ask.group_containment.to_string());
    }
    if ask.group_min_shared != GROUP_MIN_SHARED {
        filter.word(format!("group_min_shared {}", ask.group_min_shared));
        filter.arg("group_min_shared", &ask.group_min_shared.to_string());
    }
    filter
}

/// The pairs of the stored months `runs` after the item with the key `after`, up to the first one after `end`; `relay`:
/// only its pairs, with it first. Beside them the months in which it is outside the stored set and its count did not
/// fit: the direct counts of an answer have half of its time, so the stored months keep theirs.
pub(super) async fn pairs(
    r: Reads<'_>,
    (relay, which): (Option<&(u32, String)>, Which),
    runs: &BTreeMap<u32, u16>,
    after: Option<[u64; 3]>,
    end: End,
) -> Result<(Vec<Pair>, Vec<u32>), ReadError> {
    let from = match (after, which.sort) {
        (Some([month, _, _]), Sort::Start) => number(month)?,
        _ => 0,
    };
    let stored: Vec<u32> = runs.range(from..).map(|(month, _)| *month).collect();
    // The months in which the relay is outside the stored set, and has an event.
    let mut outside = BTreeSet::new();
    if let (Some((id, _)), Some(last)) = (relay, stored.last()) {
        let sql = format!(
            "SELECT DISTINCT month FROM bigbrotr.relay_kind_month WHERE relay = {id} AND month BETWEEN {from} AND {last} \
             AND n > 0 AND month NOT IN (SELECT month FROM bigbrotr.overlap WHERE r1 = {id} AND r2 = {id})"
        );
        let months: Vec<u32> = r.rows("months outside overlap", &sql, &[]).await?;
        outside.extend(months);
    }
    let after = match after {
        Some([first, a, b]) => {
            let (a, b) = (number(a)?, number(b)?);
            let mut places = places(r, &[a, b]).await?;
            let (a, b) = (places.remove(&a), places.remove(&b));
            Some(After {
                first,
                a: a.ok_or_else(not_one)?,
                b: b.ok_or_else(not_one)?,
            })
        }
        None => None,
    };
    let part = Reads {
        rest: r.rest.half(),
        ..r
    };
    let (mut found, mut not_counted) = (Vec::new(), Vec::new());
    for month in stored {
        // an order by the events is of one month
        let is_here =
            |after: &&After| which.sort == Sort::Events || after.first == u64::from(month);
        let after = after.as_ref().filter(is_here);
        // one more than the page: it says that more follow
        let left = end.pairs.saturating_sub(found.len()).saturating_add(1);
        found.extend(match relay {
            Some(relay) if outside.contains(&month) => {
                match direct(part.whole(), relay, month, (after, which.sort), left).await {
                    Err(ReadError::QueryTooBroad { .. }) => {
                        not_counted.push(month);
                        continue;
                    }
                    pairs => pairs?,
                }
            }
            relay => {
                let relay = relay.map(|(id, _)| *id);
                of_month(r, (relay, which), month, after, left).await?
            }
        });
        if end.is_passed(&found) {
            break;
        }
    }
    Ok((found, not_counted))
}

/// The condition of the pairs after `after`, and their order: `shared` and `places` are SQL.
fn ordered(
    sort: Sort,
    after: Option<&After>,
    (shared, places): (&str, &str),
    place: &str,
) -> (String, String) {
    match sort {
        Sort::Start => {
            let after = after.map(|_| format!(" AND {places} > {place}"));
            (after.unwrap_or_default(), places.to_owned())
        }
        Sort::Events => {
            let after = after.map(|after| {
                let n = after.first;
                format!(" AND ({shared} < {n} OR {shared} = {n} AND {places} > {place})")
            });
            let order = format!("{shared} DESC, {places}");
            (after.unwrap_or_default(), order)
        }
    }
}

/// The stored pairs of `month`, of `relay` alone when there is one, after the pair `after`.
async fn of_month(
    r: Reads<'_>,
    (relay, which): (Option<u32>, Which),
    month: u32,
    after: Option<&After>,
    limit: usize,
) -> Result<Vec<Pair>, ReadError> {
    // each pair is stored both ways: one of the two is the item
    let (rows, item) = match relay {
        Some(id) => (
            format!(" AND (r1 = {id} OR r1 = r2)"),
            format!("p.r1 = {id}"),
        ),
        None => {
            let of_largest = which.largest.map(|n| {
                let largest = format!(
                    "(SELECT r1 FROM bigbrotr.overlap WHERE month = {month} AND r1 = r2 GROUP BY r1 \
                      ORDER BY sum(n) DESC, r1 LIMIT {n})"
                );
                format!(" AND r1 IN {largest} AND r2 IN {largest}")
            });
            let item = "ua.place < ub.place".to_owned();
            (of_largest.unwrap_or_default(), item)
        }
    };
    let (after_it, order) = ordered(
        which.sort,
        after,
        ("p.events", "(ua.place, ub.place)"),
        "(({a:String}, {ia:UInt32}), ({b:String}, {ib:UInt32}))",
    );
    let sql = format!(
        "WITH pairs AS (SELECT r1, r2, sum(n) AS events, max(as_of) AS run FROM bigbrotr.overlap WHERE month = {month}{rows} \
                        GROUP BY r1, r2), \
              alone AS (SELECT r1 AS relay, events FROM pairs WHERE r1 = r2), \
              urls AS {urls} \
         SELECT p.run AS run, p.r1 AS a, ua.url AS url_a, p.r2 AS b, ub.url AS url_b, \
                p.events AS shared, alone_a.events AS of_a, alone_b.events AS of_b FROM pairs AS p \
         INNER JOIN alone AS alone_a ON alone_a.relay = p.r1 INNER JOIN alone AS alone_b ON alone_b.relay = p.r2 \
         INNER JOIN urls AS ua ON ua.id = p.r1 INNER JOIN urls AS ub ON ub.id = p.r2 \
         WHERE p.r1 != p.r2 AND {item}{after_it} ORDER BY {order} LIMIT {limit}",
        urls = urls(),
    );
    let places = after.map(|after| {
        let ((a, ia), (b, ib)) = (&after.a, &after.b);
        (a, ia.to_string(), b, ib.to_string())
    });
    let params = places
        .iter()
        .flat_map(|(a, ia, b, ib)| [("a", a.as_str()), ("ia", ia), ("b", b.as_str()), ("ib", ib)]);
    let params: Vec<(&str, &str)> = params.collect();
    let rows: Vec<Stored> = r.rows("pairs of overlap", &sql, &params).await?;
    let pair = |p: Stored| {
        let relays = ((p.a, p.url_a), (p.b, p.url_b));
        let events = [p.shared, p.of_a, p.of_b];
        Pair::new((month, p.run), relays, events, Form::Table)
    };
    Ok(rows.into_iter().filter_map(pair).collect())
}

/// The pairs of `relay`, outside the stored set of `month`, with each relay of the set, from the sightings up to the
/// insert day of the run that stored it, as the monthly job counts them.
async fn direct(
    r: Reads<'_>,
    relay: &(u32, String),
    month: u32,
    (after, sort): (Option<&After>, Sort),
    limit: usize,
) -> Result<Vec<Pair>, ReadError> {
    let id = relay.0;
    let (after_it, order) = ordered(
        sort,
        after,
        ("s.events", "u.place"),
        "({b:String}, {ib:UInt32})",
    );
    let second = |month: u32| u64::from(first_day(month)) * 86_400;
    let sql = format!(
        "WITH stored AS (SELECT r1 AS relay, sum(n) AS events, max(as_of) AS as_of FROM bigbrotr.overlap \
                         WHERE month = {month} AND r1 = r2 GROUP BY r1), \
              held AS (\
                SELECT groupUniqArray(dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(relay), relay) \
                                      AS canon) AS relays \
                FROM bigbrotr.sightings WHERE created_at >= {from} AND created_at < {to} \
                  AND ins <= (SELECT max(as_of) FROM stored) \
                  AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import') \
                  AND (canon = {id} OR canon IN (SELECT relay FROM stored)) \
                GROUP BY created_at, id HAVING has(relays, {id})), \
              shared AS (SELECT arrayJoin(relays) AS relay, count() AS events FROM held GROUP BY relay) \
         SELECT b.as_of, s.relay, u.url, s.events, assumeNotNull((SELECT any(events) FROM shared WHERE relay = {id})), b.events \
         FROM shared AS s INNER JOIN stored AS b ON b.relay = s.relay \
         INNER JOIN {urls} AS u ON u.id = s.relay \
         WHERE s.relay != {id}{after_it} ORDER BY {order} LIMIT {limit}",
        urls = urls(),
        from = second(month),
        to = second(next_month(month)),
    );
    let place = after.map(|after| (&after.b.0, after.b.1.to_string()));
    let params = place
        .iter()
        .flat_map(|(b, ib)| [("b", b.as_str()), ("ib", ib)]);
    let params: Vec<(&str, &str)> = params.collect();
    let rows: Vec<(u16, u32, String, u64, u64, u64)> =
        r.rows("pairs of one relay", &sql, &params).await?;
    let pair = |(run, b, url, shared, of_a, of_b)| {
        let relays = (relay.clone(), (b, url));
        Pair::new((month, run), relays, [shared, of_a, of_b], Form::Direct)
    };
    Ok(rows.into_iter().filter_map(pair).collect())
}

/// The month or the relay of a key: `400 invalid-filter` for a number that is none.
fn number(n: u64) -> Result<u32, ReadError> {
    u32::try_from(n).map_err(|_| not_one())
}

/// The stored pairs of `a` and `b` in the months of `frame` after its key, the oldest first, and the recorded months in
/// which one of the two is outside the stored set, or that have none. With no `since` the first month is the first one
/// with a stored set.
async fn one_pair(
    r: Reads<'_>,
    (a, b): ((u32, String), (u32, String)),
    frame: &Frame<3>,
    after: Option<u32>,
    since: bool,
) -> Result<(Vec<Pair>, Vec<u32>), ReadError> {
    let (ia, ib) = (a.0, b.0);
    let to = frame.months.1.min(month_of(frame.newest));
    let first = frame.runs.keys().next().copied();
    let from = match after {
        Some(month) => frame.months.0.max(next_month(month.min(LAST_MONTH))),
        None if since => frame.months.0,
        None => first.unwrap_or(next_month(to)),
    };
    let sql = format!(
        "SELECT month, sumIf(n, r1 = {ia} AND r2 = {ib}), sumIf(n, r1 = {ia} AND r2 = {ia}) AS of_a, \
                sumIf(n, r1 = {ib} AND r2 = {ib}) AS of_b, max(as_of) \
         FROM bigbrotr.overlap WHERE r1 IN ({ia}, {ib}) AND r2 IN ({ia}, {ib}) AND month BETWEEN {from} AND {to} \
         GROUP BY month HAVING of_a > 0 AND of_b > 0 ORDER BY month"
    );
    let rows: Vec<(u32, u64, u64, u64, u16)> = r.rows("one pair of overlap", &sql, &[]).await?;
    let pair = |(month, shared, of_a, of_b, run)| {
        let relays = (a.clone(), b.clone());
        Pair::new((month, run), relays, [shared, of_a, of_b], Form::Table)
    };
    let mut found: Vec<Pair> = rows.into_iter().filter_map(pair).collect();
    found.retain(|p| !frame.not_recorded.contains(&p.month));
    let stored: BTreeSet<u32> = found.iter().map(|p| p.month).collect();
    let mut not_stored = Vec::new();
    let mut month = from;
    while month <= to {
        if !stored.contains(&month) && !frame.not_recorded.contains(&month) {
            not_stored.push(month);
        }
        month = next_month(month);
    }
    Ok((found, not_stored))
}

/// The content groups of `month` with the thresholds of `ask`.
async fn groups(r: Reads<'_>, month: u32, ask: &OverlapAsk) -> Result<MonthGroups, ReadError> {
    let sql = format!(
        "SELECT arraySort(groupArray(u.url)) AS urls FROM ({CONTENT_GROUPS}) AS g \
         INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS u \
                 ON u.id = g.relay \
         GROUP BY g.grp ORDER BY urls"
    );
    let params = [
        ("m", month.to_string()),
        ("group_containment", ask.group_containment.to_string()),
        ("group_min_shared", ask.group_min_shared.to_string()),
    ];
    let params = params
        .each_ref()
        .map(|(name, value)| (*name, value.as_str()));
    let groups: Vec<Vec<String>> = r.rows("content groups", &sql, &params).await?;
    Ok(MonthGroups {
        month: month_name(month),
        distinct_content_groups: u64::try_from(groups.len()).unwrap_or(u64::MAX),
        joined: groups.into_iter().filter(|g| g.len() > 1).collect(),
    })
}
