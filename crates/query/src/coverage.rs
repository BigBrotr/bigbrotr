//! How much of the past the relays gave (docs/spec/api.md#res-coverage), from the coverage tables of the statistics job:
//! one item per relay and method, or one per month of `created_at`.

use std::collections::BTreeMap;

use bigbrotr_core::Method;
use bigbrotr_core::doc::{
    CoverageDoc, CoverageFormat, CoverageItems, MonthRelayCounts, MonthRelays, Network, Page,
    ProblemField, RelayCoverage, RelayState, Sought, Window,
};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::lookup::LookupError;
use clickhouse::Row;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cursor::{self, Fields};
use crate::denominator::{Denominator, month_kindless, month_of};
use crate::doors::{Rest, USE_SQL, of_relay, refused, rows, share};
use crate::error::date;
use crate::filter::invalid;
use crate::{Budget, Query, ReadError};

const DAY_S: u64 = 86_400;
/// The tables of both forms, all of the day job.
const TABLES: [&str; 4] = ["coverage_month", "coverage_span", "kind_day", "relay_day"];

/// What one item is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum By {
    /// A relay and a method, in the order of the URLs.
    #[default]
    Relay,
    /// A month of `created_at`, the newest first.
    Month,
}

/// The filters of `GET /v1/coverage` and `bigbrotr coverage`; an empty set and `None` filter nothing. A month counts
/// each collected relay, so `By::Month` takes only `since` and `until`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoverageFilter {
    /// Any address of the relay.
    pub relay: Option<RelayUrl>,
    pub network: Vec<Network>,
    /// The state of the canonical relay.
    pub state: Vec<RelayState>,
    pub method: Option<Method>,
    /// The items that have a window with this status.
    pub status: Option<Status>,
    /// The first second of a day (docs/spec/api.md#time-values).
    pub since: Option<u64>,
    /// The last second of a day.
    pub until: Option<u64>,
}

impl CoverageFilter {
    fn check(&self, by: By) -> Result<(), ReadError> {
        let mut errors = Vec::new();
        let mut refuse = |field, reason: &str| {
            errors.push(ProblemField::new(field, reason.to_owned()));
        };
        if by == By::Month {
            for (field, is_given) in [
                ("relay", self.relay.is_some()),
                ("network", !self.network.is_empty()),
                ("state", !self.state.is_empty()),
                ("method", self.method.is_some()),
                ("status", self.status.is_some()),
            ] {
                if is_given {
                    refuse(
                        field,
                        "not with by=month: a month counts each collected relay",
                    );
                }
            }
        }
        if self
            .method
            .is_some_and(|m| !matches!(m, Method::Req | Method::Neg))
        {
            refuse("method", "not req or neg, the methods of history");
        }
        if self.status == Some(Status::Open) {
            refuse("status", "an open session has no window yet");
        }
        if self.since.is_some_and(|s| !s.is_multiple_of(DAY_S)) {
            refuse("since", "not a day or a month");
        }
        if self.until.is_some_and(|u| u % DAY_S != DAY_S - 1) {
            refuse("until", "not a day or a month");
        }
        if let (Some(since), Some(until)) = (self.since, self.until)
            && since > until
        {
            refuse("since", "after until");
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(invalid(errors))
        }
    }

    /// The fields that the caller gave, for the hash of a cursor.
    fn fields(&self, by: By) -> Fields {
        let mut fields = Fields::new();
        fields.insert("by", json!(if by == By::Month { "month" } else { "relay" }));
        for (name, value) in [
            ("relay", json!(self.relay.as_ref().map(RelayUrl::as_str))),
            ("network", set(&self.network)),
            ("state", set(&self.state)),
            ("method", json!(self.method.map(Method::as_str))),
            ("status", json!(self.status.map(Status::as_str))),
            ("since", json!(self.since)),
            ("until", json!(self.until)),
        ] {
            if !value.is_null() {
                fields.insert(name, value);
            }
        }
        fields
    }
}

/// The words of `values`, sorted, each once; `null` for none.
fn set<T: Serialize>(values: &[T]) -> Value {
    let mut words: Vec<String> = values
        .iter()
        .filter_map(|v| json!(v).as_str().map(str::to_owned))
        .collect();
    words.sort_unstable();
    words.dedup();
    if words.is_empty() {
        Value::Null
    } else {
        json!(words)
    }
}

/// One row of `coverage_span`: a canonical relay, an access and a method.
#[derive(Debug, Row, Deserialize)]
struct Spans {
    relay: u32,
    url: String,
    method: String,
    spans: Vec<(u64, u64)>,
    holes: Vec<u64>,
    failed: Vec<(u64, u64, String)>,
}

/// The words of one month for the relays that covered nothing of it.
#[derive(Clone, Copy, Debug, Default, Row, Deserialize)]
struct Uncovered {
    month: u32,
    refused: u64,
    paused: u64,
    not_asked: u64,
}

impl Query {
    /// The page of the coverage by `by` that `f` allows, after the cursor `after`, a `next` of the same `by` and filter
    /// (`bigbrotr coverage`, `GET /v1/coverage`). A relay of `f` that the registry does not hold is `404`.
    pub async fn coverage(
        &self,
        by: By,
        f: &CoverageFilter,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<CoverageDoc, ReadError> {
        f.check(by)?;
        let (limit, rest, fields) = (rows(limit)?, Rest::of(budget), f.fields(by));
        let as_of_ms = self.as_of().await?;
        let broad = |e| match &f.relay {
            Some(url) => of_relay(e, url, budget, vec![USE_SQL.to_owned()]),
            None => refused(e, Sought::Relay, Some(budget), vec![USE_SQL.to_owned()]),
        };
        let day = rest
            .within(self.last_day(&TABLES, rest))
            .await
            .map_err(broad)?;
        let (items, next) = match (by, day) {
            (By::Relay, day) => {
                let after = after.map(|c| cursor::read(c, &fields)).transpose()?;
                let read = self.by_relay(f, limit, after, day, rest);
                let (items, next) = rest.within(read).await.map_err(broad)?;
                let next = next.map(|key| cursor::next(&key, &fields));
                (CoverageItems::Relays(items), next)
            }
            (By::Month, None) => (CoverageItems::Months(Vec::new()), None),
            (By::Month, Some(day)) => {
                let after = after.map(|c| cursor::read(c, &fields)).transpose()?;
                let months = rest.within(self.asked_months(f, day, rest)).await;
                let mut months = months.map_err(broad)?;
                months.retain(|month| after.is_none_or(|after: u32| *month < after));
                let is_last = months.len() <= limit;
                months.truncate(limit);
                let next = months.last().filter(|_| !is_last);
                let next = next.map(|month| cursor::next(month, &fields));
                let items = self.by_month(&months, day, rest).await?;
                (CoverageItems::Months(items), next)
            }
        };
        Ok(CoverageDoc {
            format: CoverageFormat::V1,
            items,
            complete_to: day.map(|day| date(day.into())),
            page: Page {
                next,
                plan: "coverage".to_owned(),
                as_of_ms,
            },
        })
    }

    /// The items by relay after the key `after`, and the key of the last one when more follow.
    async fn by_relay(
        &self,
        f: &CoverageFilter,
        limit: usize,
        after: Option<(String, String)>,
        day: Option<u16>,
        rest: Rest,
    ) -> Result<(Vec<RelayCoverage>, Option<(String, String)>), LookupError> {
        let mut cond = vec!["true".to_owned()];
        if let Some(url) = &f.relay {
            let sql = format!(
                "SELECT relay FROM bb.relay WHERE url = {}",
                text(url.as_str())
            );
            let relay: Vec<String> = self.read(&sql, "relay of the coverage", rest).await?;
            let relay = relay.first().ok_or(LookupError::NoRelay)?;
            cond.push(format!("r.url = {}", text(relay)));
        }
        let Some(day) = day else {
            return Ok((Vec::new(), None));
        };
        for (column, words) in [("r.network", set(&f.network)), ("r.state", set(&f.state))] {
            let words = words.as_array().into_iter().flatten();
            let words: Vec<String> = words.filter_map(Value::as_str).map(text).collect();
            if !words.is_empty() {
                cond.push(format!("toString({column}) IN ({})", words.join(", ")));
            }
        }
        if let Some(method) = f.method {
            cond.push(format!("c.method = '{}'", method.as_str()));
        }
        if let Some((url, method)) = &after {
            let key = format!("({}, {})", text(url), text(method));
            cond.push(format!("(r.url, toString(c.method)) > {key}"));
        }
        // Every relay after the cursor, not a page of them: a `status` is known only once the windows are made. The
        // table has a row for each relay, access and method, so about two for each relay.
        let sql = format!(
            "SELECT c.relay AS relay, r.url AS url, toString(c.method) AS method, \
                    arrayMap(s -> (s.1, s.2), c.spans) AS spans, c.holes AS holes, \
                    arrayMap(w -> (w.1, w.2, toString(w.3)), c.failed) AS failed \
             FROM bigbrotr.coverage_span AS c FINAL INNER JOIN bb.relay AS r ON r.relay_id = c.relay \
             WHERE {} ORDER BY url, method, c.access",
            cond.join(" AND ")
        );
        let found: Vec<Spans> = self.read(&sql, "coverage of the relays", rest).await?;
        let asked = self.store.asked_at(day).await?;
        let since = asked.map_or(u64::MAX, |asked| asked.since);
        // The end of the last closed day: nothing after it is asked for yet.
        let end = (u64::from(day) + 1) * DAY_S;
        let end = f.until.map_or(end, |until| end.min(until + 1));

        let (mut items, mut ids, mut next) = (Vec::new(), BTreeMap::new(), None);
        for rows in found.chunk_by(|a, b| (a.relay, &a.method) == (b.relay, &b.method)) {
            let Some(Spans {
                relay, url, method, ..
            }) = rows.first()
            else {
                continue;
            };
            let windows = Windows::of(rows, (f.since.unwrap_or(0), end))?;
            if f.status
                .is_some_and(|s| windows.list.iter().all(|w| w.status != s))
            {
                continue;
            }
            if items.len() == limit {
                next = items
                    .last()
                    .map(|i: &RelayCoverage| (i.relay.clone(), i.method.as_str().to_owned()));
                break;
            }
            // With `since = "all"` the asked time starts where the oldest session began.
            let since = if since == 0 { oldest(rows) } else { since };
            let from = since.max(f.since.unwrap_or(0));
            ids.insert((*relay, method.clone()), items.len());
            items.push(RelayCoverage {
                relay: url.clone(),
                method: if method == "neg" {
                    Method::Neg
                } else {
                    Method::Req
                },
                covered_share: share(
                    length(&cut(&windows.ok, (from, end))),
                    end.saturating_sub(from),
                ),
                windows: windows.list,
                refused: 0,
            });
        }
        for (relay, method, n) in self
            .refusals(ids.keys().map(|(id, _)| *id), day, rest)
            .await?
        {
            if let Some(item) = ids.get(&(relay, method)).and_then(|i| items.get_mut(*i)) {
                item.refused = n;
            }
        }
        Ok((items, next))
    }

    /// The sessions of each of `relays` and each method that the relay refused for good reason of its own, up to the
    /// insert day `day`.
    async fn refusals(
        &self,
        relays: impl Iterator<Item = u32>,
        day: u16,
        rest: Rest,
    ) -> Result<Vec<(u32, String, u64)>, LookupError> {
        let ids: Vec<String> = relays.map(|id| id.to_string()).collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "WITH addresses AS ( \
               SELECT id, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS canonical \
               FROM bigbrotr.relays FINAL WHERE canonical IN ({})) \
             SELECT a.canonical, toString(s.method) AS method, uniqExact(s.id) \
             FROM bigbrotr.sessions AS s FINAL INNER JOIN addresses AS a ON a.id = s.relay \
             WHERE s.relay IN (SELECT id FROM addresses) AND s.method IN ('req', 'neg') \
               AND s.status IN ('refused_auth', 'refused_size', 'refused_age') \
               AND s.ended < toDateTime64(toDate({day}) + 1, 3, 'UTC') GROUP BY a.canonical, method",
            ids.join(", ")
        );
        self.read(&sql, "refusals of the relays", rest).await
    }

    /// The months that history asks for at the end of the insert day `day` and `f` allows, the newest first. With
    /// `since = "all"` they start at the oldest month that a session asked.
    async fn asked_months(
        &self,
        f: &CoverageFilter,
        day: u16,
        rest: Rest,
    ) -> Result<Vec<u32>, LookupError> {
        let asked = self.store.asked_at(day).await?;
        let since = asked.map_or(u64::MAX, |asked| asked.since);
        let last = u64::from(day);
        let first = since.max(f.since.unwrap_or(0)) / DAY_S;
        let last = f.until.map_or(last, |until| last.min(until / DAY_S));
        let (Ok(first), Ok(last)) = (u16::try_from(first), u16::try_from(last)) else {
            return Ok(Vec::new());
        };
        if first > last {
            return Ok(Vec::new());
        }
        let sql = "SELECT min(month) FROM bigbrotr.coverage_month";
        let oldest: Vec<u32> = self.read(sql, "first asked month", rest).await?;
        let oldest = match oldest.first() {
            _ if since > 0 => 0,
            Some(&month) if month > 0 => month,
            // no session asked a month yet
            _ => return Ok(Vec::new()),
        };
        let (first, mut month) = (month_of(first).max(oldest), month_of(last));
        let mut months = Vec::new();
        while month >= first {
            months.push(month);
            month -= if month % 100 == 1 { 89 } else { 1 };
        }
        Ok(months)
    }

    /// The items of `months` at the end of the insert day `day`.
    async fn by_month(
        &self,
        months: &[u32],
        day: u16,
        rest: Rest,
    ) -> Result<Vec<MonthRelays>, ReadError> {
        if months.is_empty() {
            return Ok(Vec::new());
        }
        // While the job writes the rows of the next day, the denominators are still those of `day`, and a relay that
        // gained its coverage on the next day has no word here. So it counts as `partial`, and the words add up.
        let denominators = month_kindless(self, months, day, rest).await?;
        let parts = async {
            let uncovered = self.uncovered(months, day, rest).await?;
            Ok((uncovered, self.events_of(months, day, rest).await?))
        };
        let refused = |e| {
            refused(
                e,
                Sought::Relay,
                Some(rest.budget),
                vec!["fewer months: a lower limit".to_owned()],
            )
        };
        let (uncovered, events) = rest.within(parts).await.map_err(refused)?;
        let mut items = Vec::new();
        for (month, of) in months.iter().zip(denominators.of) {
            let Denominator::Of(d) = of else {
                continue;
            };
            let u = uncovered.get(month).copied().unwrap_or_default();
            let less = [d.relays_covered, u.refused, u.paused, u.not_asked];
            let partial = less
                .iter()
                .try_fold(d.relays_collected, |left, n| left.checked_sub(*n));
            let bad = |detail: String| ReadError::Row {
                view: "coverage_month",
                detail,
            };
            let item = MonthRelays::try_from(MonthRelayCounts {
                partial: partial.ok_or_else(|| {
                    bad(format!("{}: more words than relays: {d:?}, {u:?}", d.month))
                })?,
                month: d.month,
                relays_collected: d.relays_collected,
                relays_covered: d.relays_covered,
                refused: u.refused,
                paused: u.paused,
                not_asked: u.not_asked,
                weighted_share: d.weighted_share,
                low_coverage: d.low_coverage,
                events: events.get(month).copied().unwrap_or(0),
            });
            items.push(item.map_err(|e| bad(e.to_string()))?);
        }
        Ok(items)
    }

    async fn uncovered(
        &self,
        months: &[u32],
        day: u16,
        rest: Rest,
    ) -> Result<BTreeMap<u32, Uncovered>, LookupError> {
        let sql = include_str!("../sql/months.sql")
            .replace("{MONTHS}", &format!("{months:?}"))
            .replace("{T}", &day.to_string());
        let rows: Vec<Uncovered> = self.read(&sql, "words of the months", rest).await?;
        Ok(rows.into_iter().map(|u| (u.month, u)).collect())
    }

    /// The stored events of each month.
    async fn events_of(
        &self,
        months: &[u32],
        day: u16,
        rest: Rest,
    ) -> Result<BTreeMap<u32, u64>, LookupError> {
        let sql = format!(
            "SELECT toYYYYMM(day) AS month, sum(n) FROM bigbrotr.kind_day FINAL \
             WHERE ins <= {day} AND month IN {months:?} GROUP BY month"
        );
        let rows: Vec<(u32, u64)> = self.read(&sql, "events of the months", rest).await?;
        Ok(rows.into_iter().collect())
    }
}

/// `value` as a string of SQL: hex, so that no byte of a URL ends it.
fn text(value: &str) -> String {
    format!("unhex('{}')", hex::encode(value))
}

/// `[from, to)` on the `created_at` axis.
type Range = (u64, u64);

/// The windows of one relay and method, over every access.
struct Windows {
    /// The time that some session covered, sorted, with no two windows that touch.
    ok: Vec<Range>,
    list: Vec<Window>,
}

impl Windows {
    /// The windows of `rows` inside `range`: a second is `ok` when a row covers it, else `saturated` when it is a hole of
    /// a row, else it has the status of each window that asked it in vain.
    fn of(rows: &[Spans], range: Range) -> Result<Windows, LookupError> {
        let second = |s: &u64| (*s, s.saturating_add(1));
        let ok = union(rows.iter().flat_map(|row| {
            let holes: Vec<Range> = row.holes.iter().map(second).collect();
            without(&union(row.spans.iter().copied()), &union(holes))
        }));
        let holes = union(rows.iter().flat_map(|row| &row.holes).map(second));
        let mut by_status: BTreeMap<&str, Vec<Range>> = BTreeMap::new();
        by_status.insert(Status::Saturated.as_str(), without(&holes, &ok));
        let done = union(ok.iter().chain(&holes).copied());
        for (from, to, status) in rows.iter().flat_map(|row| &row.failed) {
            let left = without(&[(*from, *to)], &done);
            by_status.entry(status).or_default().extend(left);
        }
        by_status.insert(Status::Ok.as_str(), ok.clone());
        let mut list = Vec::new();
        for (word, windows) in by_status {
            let status = Status::ALL.into_iter().find(|s| s.as_str() == word);
            let status = status.ok_or_else(|| LookupError::Row {
                view: "coverage_span",
                detail: format!("the status {word}"),
            })?;
            let windows = cut(&union(windows), range);
            list.extend(windows.into_iter().map(|(t_from, t_to)| Window {
                t_from,
                t_to,
                status,
            }));
        }
        list.sort_by_key(|w| (std::cmp::Reverse((w.t_from, w.t_to)), w.status.as_str()));
        Ok(Windows { ok, list })
    }
}

/// The oldest `created_at` that a session of `rows` asked.
fn oldest(rows: &[Spans]) -> u64 {
    let spans = rows.iter().flat_map(|row| row.spans.iter().map(|w| w.0));
    let failed = rows.iter().flat_map(|row| row.failed.iter().map(|w| w.0));
    spans.chain(failed).min().unwrap_or(u64::MAX)
}

/// The union of `ranges`: sorted, with no two that touch and none that is empty.
fn union(ranges: impl IntoIterator<Item = Range>) -> Vec<Range> {
    let mut ranges: Vec<Range> = ranges.into_iter().filter(|(a, b)| a < b).collect();
    ranges.sort_unstable();
    let mut out: Vec<Range> = Vec::new();
    for (from, to) in ranges {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    out
}

/// The part of `ranges` that is in none of `holes`, a union.
fn without(ranges: &[Range], holes: &[Range]) -> Vec<Range> {
    let mut out = Vec::new();
    for &(mut from, to) in ranges {
        let first = holes.partition_point(|h| h.1 <= from);
        for &(a, b) in holes.iter().skip(first).take_while(|h| h.0 < to) {
            out.push((from, a));
            from = from.max(b);
        }
        out.push((from, to));
    }
    out.retain(|(a, b)| a < b);
    out
}

/// The part of `ranges` inside `range`.
fn cut(ranges: &[Range], range: Range) -> Vec<Range> {
    let inside = ranges.iter().map(|r| (r.0.max(range.0), r.1.min(range.1)));
    inside.filter(|(a, b)| a < b).collect()
}

/// The seconds of `ranges`, a union.
fn length(ranges: &[Range]) -> u64 {
    ranges.iter().map(|(a, b)| b - a).sum()
}
