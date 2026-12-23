//! `stats overlap`: the pairs of relays that hold the same events, from `overlap`, which keeps the 1,000 relays with the
//! most events of each month. For a relay outside them the pairs are counted from the sightings of the month. The
//! content groups are those of the statement of the monthly job, with the thresholds of the request.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use bigbrotr_core::doc::{
    ContentGroups, Denominator, Form, Missing, MonthGroups, NotStored, OverlapDoc, OverlapFormat,
    OverlapMeaning, OverlapPair, OverlapParams, Question, StatsPage, share,
};
use bigbrotr_core::shell_word;
use bigbrotr_core::url::RelayUrl;
use futures_util::{StreamExt, TryStreamExt, stream};

use super::ask::{Filter, Paging, Range, first_day, month_name, next_month};
use super::cursor::not_one;
use super::frame::{Frame, Reads, Start, Tables, bad, canonical, kept_months};
use crate::denominator::month_of;
use crate::{Budget, Query, ReadError};

const TABLES: Tables = Tables {
    needed: &["overlap"],
    daily: &[],
    monthly: &[],
};

/// The recipe of docs/spec/api.md#sql-recipes that counts one pair from the record.
const RECIPE: u32 = 13;

/// The content groups of a month take most of the time of an answer: 0.8 s for 1,000 relays, measured, whatever the
/// items of the page.
const MONTHS_AT_ONCE: usize = 4;

/// The groups of a month, one row for each relay of its stored set.
const CONTENT_GROUPS: &str = include_str!("../../../jobs/sql/content_groups.sql");

#[derive(Clone, Debug)]
pub struct OverlapAsk {
    pub range: Range,
    /// The pairs of this relay.
    pub relay: Option<RelayUrl>,
    /// This one pair, `relay_a` and `relay_b`; not together with `relay`.
    pub pair: Option<(RelayUrl, RelayUrl)>,
    /// The containment, both ways, that joins two relays in one content group.
    pub group_containment: f64,
    /// The least number of shared events that joins them.
    pub group_min_shared: u64,
    /// An insert day: refused, as the table keeps only its last state.
    pub as_of: Option<u16>,
}

impl OverlapAsk {
    const CONTAINMENT: f64 = 0.99;
    const MIN_SHARED: u64 = 10_000;
}

impl Default for OverlapAsk {
    fn default() -> OverlapAsk {
        OverlapAsk {
            range: Range::default(),
            relay: None,
            pair: None,
            group_containment: Self::CONTAINMENT,
            group_min_shared: Self::MIN_SHARED,
            as_of: None,
        }
    }
}

/// A pair of one month: the two relays, the events that they share, and those of each.
pub(super) struct Pair {
    pub(super) month: u32,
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
        month: u32,
        (a, b): ((u32, String), (u32, String)),
        [shared, events_a, events_b]: [u64; 3],
        form: Form,
    ) -> Option<Pair> {
        let union = events_a.checked_add(events_b)?.checked_sub(shared)?;
        Some(Pair {
            month,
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

/// The pairs of each month, the oldest month first, then by the URLs of the two relays.
pub async fn overlap(
    q: &Query,
    ask: &OverlapAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<OverlapDoc, ReadError> {
    ask.range.check()?;
    if !(0.0..=1.0).contains(&ask.group_containment) {
        return Err(bad("group_containment", "not a share from 0 to 1"));
    }
    if ask.relay.is_some() && ask.pair.is_some() {
        return Err(bad("relay", "not together with relay_a and relay_b"));
    }
    let r = Reads::new(q, budget);
    let start = Start::Page(ask.as_of, page);
    let frame: Frame<3> = Frame::open(r, Question::Overlap, filter(ask), &TABLES, start).await?;
    let limit = frame.limit;
    let months = ask.range.months(frame.day);
    let mut not_stored = Vec::new();
    let mut found = match (&ask.pair, &ask.relay) {
        (Some((a, b)), _) => {
            let (a, b) = (canonical(r, a).await?, canonical(r, b).await?);
            if a.0 == b.0 {
                return Err(bad("relay_b", "the same relay as relay_a"));
            }
            let after = frame.key.map(|[month, _, _]| month);
            let from = after.map_or(months.0, |month| months.0.max(next_month(month)));
            let to = months.1.min(month_of(frame.day));
            let since = ask.range.since.is_some();
            let of_pair = one_pair(r, a, b, (from, to), since || after.is_some()).await?;
            let mut items = Vec::new();
            for (month, pair) in of_pair {
                match pair {
                    Some(pair) => items.push(pair),
                    None => not_stored.push(month),
                }
                if items.len() > limit {
                    break;
                }
            }
            if items.len() > limit {
                // the months after the last item of the page are those of the next one
                let last = items[limit - 1].month;
                not_stored.retain(|month| *month < last);
            }
            items
        }
        (None, relay) => {
            let relay = match relay {
                Some(url) => Some(canonical(r, url).await?),
                None => None,
            };
            pairs(r, relay.as_ref(), months, frame.key, limit + 1).await?
        }
    };
    let has_next = found.len() > limit;
    found.truncate(limit);
    let next = found.last().filter(|_| has_next);
    let next = next.map(|p| frame.next([p.month, p.a.0, p.b.0]));

    let of_page: BTreeSet<u32> = found.iter().map(|p| p.month).collect();
    let months = stream::iter(&of_page).map(|month| groups(r, *month, ask));
    let months: Vec<MonthGroups> = months.buffered(MONTHS_AT_ONCE).try_collect().await?;
    let kept = frame.kept("overlap", &runs(r, &of_page).await?);
    let items = found.into_iter().map(|p| OverlapPair {
        month: month_name(p.month),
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
    Ok(OverlapDoc {
        format: OverlapFormat::V1,
        meaning: OverlapMeaning::Sentence,
        params: OverlapParams {
            group_containment: ask.group_containment,
            group_min_shared: ask.group_min_shared,
        },
        groups: ContentGroups {
            group_containment: ask.group_containment,
            group_min_shared: ask.group_min_shared,
            months,
        },
        items: if not_stored.is_empty() {
            frame.known(q, items, ("items", &[], true), &mut missing)
        } else {
            Some(items)
        },
        not_stored: not_stored
            .into_iter()
            .map(|month| NotStored {
                month: month_name(month),
                recipe: RECIPE,
            })
            .collect(),
        missing,
        complete: frame.complete(),
        kept: kept_months(kept),
        citation: frame.citation(Denominator::None),
        page: StatsPage {
            next,
            plan: "stats.overlap".to_owned(),
        },
    })
}

fn filter(ask: &OverlapAsk) -> Filter {
    let mut filter = Filter::default();
    filter.range(&ask.range);
    let pair = ask.pair.as_ref();
    for (name, flag, url) in [
        ("relay", "--relay", ask.relay.as_ref()),
        ("relay_a", "--relay-a", pair.map(|(a, _)| a)),
        ("relay_b", "--relay-b", pair.map(|(_, b)| b)),
    ] {
        if let Some(url) = url {
            filter.word(format!("{name} {}", url.as_str()));
            filter.arg(flag, &shell_word(url.as_str()));
        }
    }
    if ask.group_containment.to_bits() != OverlapAsk::CONTAINMENT.to_bits() {
        filter.word(format!("group_containment {}", ask.group_containment));
        filter.arg("--group-containment", &ask.group_containment.to_string());
    }
    if ask.group_min_shared != OverlapAsk::MIN_SHARED {
        filter.word(format!("group_min_shared {}", ask.group_min_shared));
        filter.arg("--group-min-shared", &ask.group_min_shared.to_string());
    }
    filter
}

/// The first `limit` pairs of the months `from` to `to` after the item with the key `after`; `relay`: only its pairs,
/// with it first.
pub(super) async fn pairs(
    r: Reads<'_>,
    relay: Option<&(u32, String)>,
    (from, to): (u32, u32),
    after: Option<[u32; 3]>,
    limit: usize,
) -> Result<Vec<Pair>, ReadError> {
    let from = after.map_or(from, |[month, _, _]| from.max(month));
    let sql = format!(
        "SELECT month FROM bigbrotr.overlap WHERE month BETWEEN {from} AND {to} GROUP BY month ORDER BY month"
    );
    let stored: Vec<u32> = r.rows("months of overlap", &sql, &[]).await?;
    // The months in which the relay is outside the stored set, and has an event.
    let mut outside = BTreeSet::new();
    if let Some((id, _)) = relay {
        let sql = format!(
            "SELECT DISTINCT month FROM bigbrotr.relay_kind_month WHERE relay = {id} AND month BETWEEN {from} AND {to} \
             AND n > 0 AND month NOT IN (SELECT month FROM bigbrotr.overlap WHERE r1 = {id} AND r2 = {id})"
        );
        let months: Vec<u32> = r.rows("months outside overlap", &sql, &[]).await?;
        outside.extend(months);
    }
    let after = match after {
        Some([month, a, b]) => {
            let mut urls = urls(r, &[a, b]).await?;
            let (a, b) = (urls.remove(&a), urls.remove(&b));
            Some((month, a.ok_or_else(not_one)?, b.ok_or_else(not_one)?))
        }
        None => None,
    };
    let mut found = Vec::new();
    for month in stored {
        let after = after.as_ref().filter(|(m, _, _)| *m == month);
        let after = after.map_or(("", ""), |(_, a, b)| (a.as_str(), b.as_str()));
        let left = limit - found.len();
        found.extend(match relay {
            Some(relay) if outside.contains(&month) => {
                direct(r, relay, month, after.1, left).await?
            }
            relay => of_month(r, relay.map(|(id, _)| *id), month, after, left).await?,
        });
        if found.len() >= limit {
            break;
        }
    }
    Ok(found)
}

/// The stored pairs of `month`, of `relay` alone when there is one, after the pair of the URLs `after`.
async fn of_month(
    r: Reads<'_>,
    relay: Option<u32>,
    month: u32,
    after: (&str, &str),
    limit: usize,
) -> Result<Vec<Pair>, ReadError> {
    // each pair is stored both ways: one of the two is the item
    let (rows, item) = match relay {
        Some(id) => (
            format!(" AND (r1 = {id} OR r1 = r2)"),
            format!("p.r1 = {id}"),
        ),
        None => (String::new(), "ua.url < ub.url".to_owned()),
    };
    let sql = format!(
        "WITH pairs AS (SELECT r1, r2, sum(n) AS events FROM bigbrotr.overlap WHERE month = {month}{rows} \
                        GROUP BY r1, r2), \
              alone AS (SELECT r1 AS relay, events FROM pairs WHERE r1 = r2), \
              urls AS (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) \
         SELECT p.r1, ua.url, p.r2, ub.url, p.events, a.events, b.events FROM pairs AS p \
         INNER JOIN alone AS a ON a.relay = p.r1 INNER JOIN alone AS b ON b.relay = p.r2 \
         INNER JOIN urls AS ua ON ua.id = p.r1 INNER JOIN urls AS ub ON ub.id = p.r2 \
         WHERE p.r1 != p.r2 AND {item} AND (ua.url, ub.url) > ({{a:String}}, {{b:String}}) \
         ORDER BY ua.url, ub.url LIMIT {limit}"
    );
    let params = [("a", after.0), ("b", after.1)];
    let rows: Vec<(u32, String, u32, String, u64, u64, u64)> =
        r.rows("pairs of overlap", &sql, &params).await?;
    let pair = |(a, url_a, b, url_b, shared, of_a, of_b)| {
        let relays = ((a, url_a), (b, url_b));
        Pair::new(month, relays, [shared, of_a, of_b], Form::Table)
    };
    Ok(rows.into_iter().filter_map(pair).collect())
}

/// The pairs of `relay`, outside the stored set of `month`, with each relay of the set, from the sightings up to the
/// insert day of the run that stored it, as the monthly job counts them.
async fn direct(
    r: Reads<'_>,
    relay: &(u32, String),
    month: u32,
    after: &str,
    limit: usize,
) -> Result<Vec<Pair>, ReadError> {
    let id = relay.0;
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
         SELECT s.relay, u.url, s.events, assumeNotNull((SELECT any(events) FROM shared WHERE relay = {id})), b.events \
         FROM shared AS s INNER JOIN stored AS b ON b.relay = s.relay \
         INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS u \
                 ON u.id = s.relay \
         WHERE u.url > {{after:String}} ORDER BY u.url LIMIT {limit}",
        from = second(month),
        to = second(next_month(month)),
    );
    let rows: Vec<(u32, String, u64, u64, u64)> = r
        .rows("pairs of one relay", &sql, &[("after", after)])
        .await?;
    let pair = |(b, url, shared, of_a, of_b)| {
        let relays = (relay.clone(), (b, url));
        Pair::new(month, relays, [shared, of_a, of_b], Form::Direct)
    };
    Ok(rows.into_iter().filter_map(pair).collect())
}

/// Each month from `from` to `to` with the stored pair of `a` and `b`, or none when one of them is outside its stored
/// set. With no `is_bounded` start the first month is the first one with a stored set.
async fn one_pair(
    r: Reads<'_>,
    a: (u32, String),
    b: (u32, String),
    (from, to): (u32, u32),
    is_bounded: bool,
) -> Result<BTreeMap<u32, Option<Pair>>, ReadError> {
    let (ia, ib) = (a.0, b.0);
    let first = if is_bounded {
        from
    } else {
        let sql = "SELECT month FROM bigbrotr.overlap WHERE month >= 197001 GROUP BY month ORDER BY month LIMIT 1";
        let first: Vec<u32> = r.rows("first month of overlap", sql, &[]).await?;
        first.first().copied().unwrap_or(next_month(to))
    };
    let sql = format!(
        "SELECT month, sumIf(n, r1 = {ia} AND r2 = {ib}), sumIf(n, r1 = {ia} AND r2 = {ia}) AS of_a, \
                sumIf(n, r1 = {ib} AND r2 = {ib}) AS of_b \
         FROM bigbrotr.overlap WHERE r1 IN ({ia}, {ib}) AND r2 IN ({ia}, {ib}) AND month BETWEEN {from} AND {to} \
         GROUP BY month HAVING of_a > 0 AND of_b > 0"
    );
    let rows: Vec<(u32, u64, u64, u64)> = r.rows("one pair of overlap", &sql, &[]).await?;
    let mut found = BTreeMap::new();
    let mut month = first;
    while month <= to {
        found.insert(month, None);
        month = next_month(month);
    }
    for (month, shared, of_a, of_b) in rows {
        let relays = (a.clone(), b.clone());
        let pair = Pair::new(month, relays, [shared, of_a, of_b], Form::Table);
        found.insert(month, pair);
    }
    Ok(found)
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

/// The insert day of the run of each of `months`.
pub(super) async fn runs(
    r: Reads<'_>,
    months: &BTreeSet<u32>,
) -> Result<BTreeMap<u32, u16>, ReadError> {
    if months.is_empty() {
        return Ok(BTreeMap::new());
    }
    let months: Vec<String> = months.iter().map(u32::to_string).collect();
    let sql = format!(
        "SELECT month, max(as_of) FROM bigbrotr.overlap WHERE month IN ({}) AND r1 = r2 GROUP BY month",
        months.join(", ")
    );
    let runs: Vec<(u32, u16)> = r.rows("runs of overlap", &sql, &[]).await?;
    Ok(runs.into_iter().collect())
}

/// The URLs of the relays with these registry numbers.
async fn urls(r: Reads<'_>, ids: &[u32]) -> Result<HashMap<u32, String>, ReadError> {
    let ids: Vec<String> = ids.iter().map(u32::to_string).collect();
    let sql = format!(
        "SELECT id, argMax(url, discovered_at) FROM bigbrotr.relays WHERE id IN ({}) GROUP BY id",
        ids.join(", ")
    );
    let urls: Vec<(u32, String)> = r.rows("relays by number", &sql, &[]).await?;
    Ok(urls.into_iter().collect())
}
