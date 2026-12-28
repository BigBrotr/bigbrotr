//! How much of the past the relays gave (docs/spec/api.md#res-coverage), from the coverage tables of the statistics job:
//! one item per relay, or one per month of `created_at`.

use std::collections::BTreeMap;

use bigbrotr_core::Method;
use bigbrotr_core::doc::{
    Cost, CoverageDoc, CoverageFormat, CoverageItems, Link, MethodCoverage, MonthRelayCounts,
    MonthRelays, Network, Page, ProblemField, RelayCoverage, RelayState, Sought, Window,
};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::lookup::{LookupError, RelayPlace};
use clickhouse::Row;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cost::costed;
use crate::cursor::{self, Fields};
use crate::denominator::{Denominator, month_kindless, month_of};
use crate::doors::{Rest, USE_SQL, of_relay, refused, rows};
use crate::error::date;
use crate::filter::invalid;
use crate::kept::Rests;
use crate::windows::{Range, bottom, covered, covered_share, cut, second, starts, union, without};
use crate::{Budget, Query, ReadError};

pub(crate) const DAY_S: u64 = 86_400;
/// The tables of both forms, all of the day job.
const TABLES: [&str; 4] = ["coverage_month", "coverage_span", "kind_day", "relay_day"];

/// What one item is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum By {
    /// A relay, in the order of the URLs (`RelayPlace`).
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
    /// What the relays gave by this method alone.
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

    /// The path of the coverage by `by` with this filter.
    fn link(&self, by: By) -> Link {
        let mut fields = self.fields(by);
        if by == By::default() {
            fields.remove("by");
        }
        // this resource takes a day or a month
        for end in ["since", "until"] {
            let day = fields.get(end).and_then(Value::as_u64);
            if let Some(day) = day.and_then(|second| i32::try_from(second / DAY_S).ok()) {
                fields.insert(end, json!(date(day)));
            }
        }
        Link::to("/v1/coverage").fields(&fields)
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

/// A canonical relay and a method, with the columns of `windows::starts`.
#[derive(Debug, Row, Deserialize)]
struct Starts {
    relay: u32,
    method: String,
    first: u64,
    failed: u64,
}

impl Spans {
    fn method(&self) -> Method {
        if self.method == "neg" {
            Method::Neg
        } else {
            Method::Req
        }
    }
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
        costed(self, budget, async {
            f.check(by)?;
            let (limit, rest) = (rows(limit)?, Rest::of(budget));
            let as_of_ms = self.as_of().await?;
            let link = f.link(by).page(limit, after);
            // the rest is of closed days alone, where `as_of_ms` moves with each epoch
            let read = Box::pin(self.closed_coverage(by, f, limit, after, budget));
            let asked = (by, f, limit, after);
            let read = self.kept(asked, Rests::OnClosedDays, budget, read);
            let (items, next, complete_to) = read.await?;
            // the wait to the first counted day is of now, so no kept answer has it
            let first_count = match complete_to {
                Some(_) => None,
                None => {
                    let first = rest.within(self.first_count(rest)).await;
                    let fix = vec![USE_SQL.to_owned()];
                    Some(first.map_err(|e| refused(e, Sought::Relay, Some(budget), fix))?)
                }
            };
            Ok(CoverageDoc {
                format: CoverageFormat::V1,
                items,
                complete_to,
                first_count,
                page: Page {
                    next,
                    plan: "coverage".to_owned(),
                    cost: Cost::default(),
                    as_of_ms,
                    links: link.into(),
                },
            })
        })
        .await
    }

    /// The items of `coverage`, its `next`, and the day up to which they are.
    async fn closed_coverage(
        &self,
        by: By,
        f: &CoverageFilter,
        limit: usize,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<(CoverageItems, Option<String>, Option<String>), ReadError> {
        let (rest, fields) = (Rest::of(budget), f.fields(by));
        let broad = |e| match &f.relay {
            Some(url) => of_relay(e, url, budget, vec![USE_SQL.to_owned()]),
            None => refused(e, Sought::Relay, Some(budget), vec![USE_SQL.to_owned()]),
        };
        let day = rest
            .within(self.last_day(&TABLES, rest))
            .await
            .map_err(broad)?
            .ok();
        let (items, next) = match (by, day) {
            (By::Relay, day) => {
                let after = after.map(|c| cursor::read(c, &fields)).transpose()?;
                let read = self.by_relay(f, limit, after, day, rest);
                let read = rest.within(read).await.map_err(broad);
                let (items, next) = self.known(read).await?;
                let next = next.map(|key| cursor::next(&key, &fields));
                (CoverageItems::Relays(items), next)
            }
            (By::Month, None) => {
                after.map(|c| cursor::read::<u32>(c, &fields)).transpose()?;
                (CoverageItems::Months(Vec::new()), None)
            }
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
        // what is kept has no path that these callers may not see
        Ok((self.give(items), next, day.map(|day| date(day.into()))))
    }

    /// The items by relay after the place `after`, and the place of the last one when more follow.
    async fn by_relay(
        &self,
        f: &CoverageFilter,
        limit: usize,
        after: Option<RelayPlace>,
        day: Option<u16>,
        rest: Rest,
    ) -> Result<(Vec<RelayCoverage>, Option<RelayPlace>), LookupError> {
        let mut cond = vec!["true".to_owned()];
        if let Some(url) = &f.relay {
            let (relay, _) = self.canonical(url, rest).await?;
            cond.push(format!("c.relay = {relay}"));
        }
        let Some(day) = day else {
            return Ok((Vec::new(), None));
        };
        let of_state = "c.relay IN (SELECT relay FROM bigbrotr.relay_state_log GROUP BY relay \
                        HAVING toString(argMax(to_state, at))";
        for (is_one, words, end) in [
            ("toString(r.network)", set(&f.network), ""),
            (of_state, set(&f.state), ")"),
        ] {
            let words = words.as_array().into_iter().flatten();
            let words: Vec<&str> = words.filter_map(Value::as_str).collect();
            if !words.is_empty() {
                cond.push(format!("{is_one} IN ('{}'){end}", words.join("', '")));
            }
        }
        if let Some(method) = f.method {
            cond.push(format!("c.method = '{}'", method.as_str()));
        }
        // Every relay, not a page of them: a `status` is known only once the windows are made. The table has a row for
        // each relay, access and method, so two to four for each relay. The registry gives the URL: `bb.relay` finds the state
        // and the NIP-11 document of every relay first.
        let sql = format!(
            "SELECT c.relay AS relay, r.url AS url, toString(c.method) AS method, \
                    arrayMap(s -> (s.1, s.2), c.spans) AS spans, c.holes AS holes, \
                    arrayMap(w -> (w.1, w.2, toString(w.3)), c.failed) AS failed \
             FROM bigbrotr.coverage_span AS c FINAL \
             INNER JOIN (SELECT id, argMax(url, discovered_at) AS url, any(network) AS network \
                         FROM bigbrotr.relays GROUP BY id) AS r ON r.id = c.relay \
             WHERE {} ORDER BY relay, method, c.access",
            cond.join(" AND ")
        );
        let found: Vec<Spans> = self.read(&sql, "coverage of the relays", rest).await?;
        let mut found: Vec<(RelayPlace, &[Spans])> = found
            .chunk_by(|a, b| a.relay == b.relay)
            .filter_map(|rows| {
                let first = rows.first()?;
                Some((RelayPlace::of(&first.url, first.relay), rows))
            })
            .filter(|(place, _)| after.as_ref().is_none_or(|after| place > after))
            .collect();
        found.sort_by(|(a, _), (b, _)| a.cmp(b));
        let asked = self.door(rest).asked_at(day).await?;
        let since = asked.map_or(u64::MAX, |asked| asked.since);
        // The end of the last closed day: nothing after it is asked for yet.
        let end = (u64::from(day) + 1) * DAY_S;
        let end = f.until.map_or(end, |until| end.min(until + 1));
        let range = (f.since.unwrap_or(0), end);

        let (mut page, mut next, mut last) = (Vec::new(), None, None);
        for (place, rows) in found {
            let windows = Windows::of(rows, range)?;
            if f.status
                .is_some_and(|s| windows.list.iter().all(|w| w.status != s))
            {
                continue;
            }
            if page.len() == limit {
                next = last;
                break;
            }
            last = Some(place);
            page.push((rows, windows));
        }
        // Only an open start asks where the history of each relay itself starts.
        let starts = match since {
            0 => {
                let relays = page
                    .iter()
                    .filter_map(|(rows, _)| Some(rows.first()?.relay));
                self.starts(relays, day, rest).await?
            }
            _ => Vec::new(),
        };
        let oldest = |windows: &Windows, relay: u32, method: Option<Method>| {
            let of = starts.iter().filter(|s| {
                s.relay == relay && method.is_none_or(|method| s.method == method.as_str())
            });
            let (first, failed) = of.fold((u64::MAX, u64::MAX), |(first, failed), s| {
                (first.min(s.first), failed.min(s.failed))
            });
            failed.min(bottom(&windows.ok, first).unwrap_or(u64::MAX))
        };

        let (mut items, mut ids) = (Vec::new(), BTreeMap::new());
        for (rows, windows) in page {
            let Some(Spans { relay, url, .. }) = rows.first() else {
                continue;
            };
            let methods = rows.chunk_by(|a, b| a.method == b.method);
            let methods = methods.filter_map(|of| Some((of.first()?.method(), of)));
            let methods = methods.map(|(method, of)| {
                let windows = Windows::of(of, range)?;
                Ok(MethodCoverage {
                    method,
                    covered_share: covered_share(
                        &windows.ok,
                        since,
                        oldest(&windows, *relay, Some(method)),
                        range,
                    ),
                    windows: windows.list,
                    refused: 0,
                })
            });
            ids.insert(*relay, items.len());
            items.push(RelayCoverage {
                relay: url.clone(),
                covered_share: covered_share(
                    &windows.ok,
                    since,
                    oldest(&windows, *relay, f.method),
                    range,
                ),
                windows: windows.list,
                refused: 0,
                methods: methods.collect::<Result<_, LookupError>>()?,
            });
        }
        for (relay, method, n) in self.refusals(ids.keys().copied(), day, rest).await? {
            let Some(item) = ids.get(&relay).and_then(|i| items.get_mut(*i)) else {
                continue;
            };
            let mut methods = item.methods.iter_mut();
            if let Some(of) = methods.find(|of| of.method.as_str() == method) {
                of.refused = n;
                item.refused += n;
            }
        }
        Ok((items, next))
    }

    /// The sessions of each of `relays` and each method that ended with a refusal of the document, up to the insert day
    /// `day`, but for those of the present state, which no coverage takes (docs/spec/statistics.md#coverage).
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
               AND NOT JSONExtractBool(s.filter, 'present') \
               AND s.ins <= {day} GROUP BY a.canonical, method",
            ids.join(", ")
        );
        self.read(&sql, "refusals of the relays", rest).await
    }

    /// Where the history of each of `relays` starts by each method, up to the insert day `day` (`windows::starts`).
    async fn starts(
        &self,
        relays: impl Iterator<Item = u32>,
        day: u16,
        rest: Rest,
    ) -> Result<Vec<Starts>, LookupError> {
        let ids: Vec<String> = relays.map(|id| id.to_string()).collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "WITH addresses AS ( \
               SELECT id, dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) AS canonical \
               FROM bigbrotr.relays FINAL WHERE canonical IN ({})), \
               JSONExtract(filter, 'Tuple(since UInt64, until UInt64)') AS f \
             SELECT a.canonical AS relay, toString(s.method) AS method, {} \
             FROM bigbrotr.sessions AS s FINAL INNER JOIN addresses AS a ON a.id = s.relay \
             WHERE s.relay IN (SELECT id FROM addresses) AND s.method IN ('req', 'neg') AND s.status != 'open' \
               AND JSONHas(filter, 'until') AND NOT JSONExtractBool(filter, 'present') \
               AND s.ins <= {day} GROUP BY a.canonical, method",
            ids.join(", "),
            starts()
        );
        self.read(&sql, "starts of the history of the relays", rest)
            .await
    }

    /// The months that history asks for at the end of the insert day `day` and `f` allows, the newest first. With
    /// `since = "all"` they start at the oldest month that a session asked.
    async fn asked_months(
        &self,
        f: &CoverageFilter,
        day: u16,
        rest: Rest,
    ) -> Result<Vec<u32>, LookupError> {
        let asked = self.door(rest).asked_at(day).await?;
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

/// The windows of some rows of one relay: those of a method over every access, or all of them.
struct Windows {
    /// The time that some session covered, sorted, with no two windows that touch.
    ok: Vec<Range>,
    list: Vec<Window>,
}

impl Windows {
    /// The windows of `rows` inside `range`: a second is `ok` when a row covers it, else `saturated` when it is a hole of
    /// a row, else it has the status of each window that asked it in vain.
    fn of(rows: &[Spans], range: Range) -> Result<Windows, LookupError> {
        let ok = covered(rows.iter().map(|r| (r.spans.clone(), r.holes.clone())));
        let holes = union(rows.iter().flat_map(|row| &row.holes).copied().map(second));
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
