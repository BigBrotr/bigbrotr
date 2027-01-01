//! How much of the past the relays gave, from the readings: one item per relay, or one per month of `created_at`. A time
//! counts as read when a reading got through it that asked for each kind that collect wants now, as in the coverage that
//! stands beside a count (`CoverageAt`).

use std::collections::BTreeMap;

use bigbrotr_core::clock;
use bigbrotr_core::doc::{
    Cost, CoverageDoc, CoverageFormat, CoverageItems, HistoryReach, Link, MonthRelays, Network,
    Page, ProblemField, ReadingOutcome, RelayCoverage, Sought, Window, share,
};
use bigbrotr_core::policy::KindRuns;
use bigbrotr_core::time::Date;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_pages::things::RelayState;
use bigbrotr_store::config_log;
use bigbrotr_store::coverage::CoverageAt;
use bigbrotr_store::lookup::{Log, LookupError, RelayPlace, registered};
use clickhouse::Row;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cost::costed;
use crate::cursor::{self, Fields};
use crate::doors::{Rest, USE_SQL, of_relay, refused, rows};
use crate::error::date;
use crate::error::invalid;
use crate::relay::standing::standing;
use crate::windows::{Range, covered, cut, seconds, union, without};
use crate::{Budget, Query, ReadError};

pub(crate) const DAY_S: u64 = 86_400;
/// The first month that a list with no `since` begins with, 2020-01-01: no event was signed before that year, but an author
/// can write any date.
const OLDEST: u64 = 1_577_836_800;

/// A number that changes with all that can take from the history: another configuration, another relay map, as the reads
/// apply it now, and a removal of months.
const GROUND: &str = "\
    SELECT sum(of) FROM (\
      SELECT sipHash64('config', at, config_hash) AS of FROM bigbrotr.config_log \
      UNION ALL SELECT sipHash64('relay', version, relay_url_id, \
        dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(relay_url_id), relay_url_id)) \
      FROM bigbrotr.relay_of_url \
      UNION ALL SELECT sipHash64('removed', toString(what), arg, toString(state), updated) \
      FROM bigbrotr.prune_log FINAL)";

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
    /// How the relay stands now.
    pub state: Vec<RelayState>,
    /// The first second of a day.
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
            ] {
                if is_given {
                    refuse(
                        field,
                        "not with by=month: a month counts each collected relay",
                    );
                }
            }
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
            refuse("since", "it is after until");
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

/// The stretches of one relay that readings of one set of kinds and one outcome have: what those that say
/// `complete` got through, and what the others did not get to.
#[derive(Debug, Row, Deserialize)]
struct Stretches {
    relay_id: u32,
    kinds: KindRuns,
    outcome: String,
    starts: Vec<u64>,
    ends: Vec<u64>,
    /// The seconds in them of which the readings say nothing.
    incomplete_created_at: Vec<u64>,
    /// The readings that the relay refused.
    refused: u64,
}

impl Stretches {
    fn ranges(&self) -> impl Iterator<Item = Range> {
        let ends = self.ends.iter().copied();
        self.starts.iter().copied().zip(ends)
    }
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
        costed(budget, async {
            f.check(by)?;
            let (limit, rest, fields) = (rows(limit)?, Rest::of(budget), f.fields(by));
            let as_of_ms = self.as_of().await?;
            let link = f.link(by).page(limit, after);
            let fix = || vec![USE_SQL.to_owned()];
            let broad = |e| match &f.relay {
                Some(url) => of_relay(e, url, budget, fix()),
                None => refused(e, Sought::Relay, Some(budget), fix()),
            };
            let (items, next) = match by {
                By::Relay => {
                    let after = after.map(|c| cursor::read(c, &fields)).transpose()?;
                    let read = rest
                        .within(Box::pin(self.by_relay(f, limit, after, rest)))
                        .await;
                    let (items, next) = self.known(read.map_err(broad)).await?;
                    let next = next.map(|place| cursor::next(&place, &fields));
                    (CoverageItems::Relays(items), next)
                }
                By::Month => {
                    let after = after.map(|c| cursor::read(c, &fields)).transpose()?;
                    let read = rest.within(self.by_month(f, limit, after, rest)).await;
                    let (items, next) = read.map_err(broad)?;
                    let next = next.map(|month| cursor::next(&month, &fields));
                    (CoverageItems::Months(items), next)
                }
            };
            Ok(CoverageDoc {
                format: CoverageFormat::V1,
                items: self.give(items),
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

    /// The items by relay after the place `after`, and the place of the last one when more follow: the relays that history
    /// read at any time, or the one of `f`, read or not.
    async fn by_relay(
        &self,
        f: &CoverageFilter,
        limit: usize,
        after: Option<RelayPlace>,
        rest: Rest,
    ) -> Result<(Vec<RelayCoverage>, Option<RelayPlace>), LookupError> {
        let mut cond = vec![match &f.relay {
            Some(url) => format!("id = {}", self.canonical(url, rest).await?.0),
            None => "id IN (SELECT dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(relay_url_id), relay_url_id) \
                 FROM (SELECT DISTINCT relay_url_id FROM bigbrotr.readings WHERE looks_at = 'past'))"
                .to_owned(),
        }];
        if !f.network.is_empty() {
            let words: Vec<&str> = f.network.iter().map(|network| network.as_str()).collect();
            cond.push(format!(
                "toString(any(network)) IN ('{}')",
                words.join("', '")
            ));
        }
        if !f.state.is_empty() {
            let now_ms = clock::now_ms();
            let all = registered(&self.store, &self.collect, now_ms, Log::Read);
            let all = rest.within(async { all.await.map_err(LookupError::Store) });
            let all = all.await?;
            let stands = all
                .iter()
                .filter(|relay| f.state.contains(&standing(relay, now_ms).state));
            // no relay has the number 0: a list of none is no SQL
            let ids: Vec<String> = [0]
                .into_iter()
                .chain(stands.map(|relay| relay.id))
                .map(|id| id.to_string())
                .collect();
            cond.push(format!("id IN ({})", ids.join(", ")));
        }
        let sql = format!(
            "SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relay_urls GROUP BY id HAVING {}",
            cond.join(" AND ")
        );
        let found: Vec<(u32, String)> = self.read(&sql, "relays of the coverage", rest).await?;
        let mut found: Vec<(RelayPlace, u32, String)> = found
            .into_iter()
            .map(|(id, url)| (RelayPlace::of(&url, id), id, url))
            .filter(|(place, ..)| after.as_ref().is_none_or(|after| place > after))
            .collect();
        found.sort_by(|(a, ..), (b, ..)| a.cmp(b));
        let is_last = found.len() <= limit;
        found.truncate(limit);
        let next = found.last().filter(|_| !is_last);
        let next = next.map(|(place, ..)| place.clone());

        let ids: Vec<u32> = found.iter().map(|(_, id, _)| *id).collect();
        let mut of: BTreeMap<u32, Vec<Stretches>> = BTreeMap::new();
        for stretches in self.stretches(&ids, rest).await? {
            of.entry(stretches.relay_id).or_default().push(stretches);
        }
        // nothing is asked for before it is signed
        let end = u64::try_from(clock::now_ms() / 1_000).unwrap_or(0);
        let end = f.until.map_or(end, |until| end.min(until + 1));
        let range = (f.since.unwrap_or(0), end);
        let item = |(_, id, url): (RelayPlace, u32, String)| {
            let rows = of.remove(&id).unwrap_or_default();
            of_one(url, &rows, range)
        };
        Ok((found.into_iter().map(item).collect(), next))
    }

    /// The stretches of the relays `ids`, of each reading that asked for every kind that collect wants now.
    async fn stretches(&self, ids: &[u32], rest: Rest) -> Result<Vec<Stretches>, LookupError> {
        let last = "SELECT levels FROM bigbrotr.config_log ORDER BY at DESC LIMIT 1";
        let levels: Vec<String> = self.read(last, "kinds of the coverage", rest).await?;
        let policy = levels.first().and_then(|levels| config_log::policy(levels));
        let (Some(policy), false) = (policy, ids.is_empty()) else {
            return Ok(Vec::new());
        };
        let sql = include_str!("../sql/coverage.sql").replace("{RELAYS}", &format!("{ids:?}"));
        let mut found: Vec<Stretches> = self.read(&sql, "coverage of the relays", rest).await?;
        let wanted = KindRuns::wanted(&policy);
        found.retain(|of| of.kinds.covers(&wanted));
        Ok(found)
    }

    /// The time of `created_at` that the readings of `relay` got through, at all its addresses.
    pub(crate) async fn read_ranges(
        &self,
        relay: u32,
        rest: Rest,
    ) -> Result<Vec<Range>, LookupError> {
        let rows = self.stretches(&[relay], rest).await?;
        let rows = rows
            .iter()
            .filter(|row| row.outcome == word(ReadingOutcome::Complete));
        Ok(covered(rows.map(|row| {
            (row.ranges().collect(), row.incomplete_created_at.clone())
        })))
    }

    /// The items of the months after the month `after`, the newest first, and the last one when more follow: those that
    /// history asks for.
    async fn by_month(
        &self,
        f: &CoverageFilter,
        limit: usize,
        after: Option<u32>,
        rest: Rest,
    ) -> Result<(Vec<MonthRelays>, Option<u32>), LookupError> {
        let of = |at: &CoverageAt| {
            let until = f.until.unwrap_or(u64::MAX);
            let all = at.covered((f.since.unwrap_or(OLDEST), until), &[], None)?;
            let mut items = Vec::new();
            let mut month = Date::from_days(i64::try_from(all.until / DAY_S).ok()?).month_start();
            loop {
                let start = u64::try_from(month.days()).ok()? * DAY_S;
                let end = u64::try_from(month.next_month().days()).ok()? * DAY_S;
                let number = number(month);
                if after.is_none_or(|after| number < after) {
                    if items.len() == limit {
                        let last: Option<&(u32, MonthRelays)> = items.last();
                        let last = last.map(|(number, _)| *number);
                        return Some((items, last));
                    }
                    if let Some(of) = at.covered((start, end - 1), &[], None) {
                        let of = MonthRelays {
                            month: month_name(number),
                            relays_collected: of.relays_collected,
                            relays_covered: of.relays_covered,
                            low_coverage: of.low_coverage,
                        };
                        items.push((number, of));
                    }
                }
                if start <= all.since {
                    return Some((items, None));
                }
                month = month.months_ago(1);
            }
        };
        let of_all = self.windows(rest, of).await?;
        let (items, next) = of_all.flatten().unwrap_or_default();
        Ok((items.into_iter().map(|(_, item)| item).collect(), next))
    }

    /// `of` what says how complete the history is: the windows that the callers of this core share while the record rests
    /// on the same, or a read of its own.
    async fn windows<T>(
        &self,
        rest: Rest,
        of: impl Fn(&CoverageAt) -> T,
    ) -> Result<Option<T>, LookupError> {
        let now = clock::now();
        let read = |most| CoverageAt::read(self.door(rest), (0, u64::MAX), None, now, most);
        if let Some(shared) = &self.shared {
            let rows = self.read::<u64>(GROUND, "ground of the history", rest);
            let ground = rows.await?.first().copied().unwrap_or(0);
            if let Some(at) = shared.windows(ground, read).await? {
                return Ok(Some(of(&at)));
            }
        }
        Ok(read(usize::MAX).await?.as_ref().map(of))
    }
}

/// The item of the relay `url` inside `range`, from its stretches.
fn of_one(url: String, rows: &[Stretches], range: Range) -> RelayCoverage {
    let windows = Windows::of(rows, range);
    let read: Vec<Range> = windows.of_outcome(ReadingOutcome::Complete);
    let first = read.iter().map(|w| w.0).min();
    RelayCoverage {
        relay: url,
        history: HistoryReach {
            t_from: first,
            uncovered_s: first.map(|first| (range.1 - first).saturating_sub(seconds(&read))),
            ..HistoryReach::default()
        },
        covered_of_asked: windows.covered_of_asked(),
        refused: rows.iter().map(|row| row.refused).sum(),
        windows: windows.0,
    }
}

/// The windows of the stretches of one relay.
struct Windows(Vec<Window>);

impl Windows {
    /// The windows of `rows` inside `range`, the newest first. A second is `complete` when a reading got through it, else it
    /// has the outcome of each reading that asked for it and did not get to it.
    fn of(rows: &[Stretches], range: Range) -> Windows {
        let with = |outcome: ReadingOutcome| {
            let of = rows.iter().filter(move |row| row.outcome == word(outcome));
            of.map(|row| (row.ranges().collect(), row.incomplete_created_at.clone()))
        };
        let read = covered(with(ReadingOutcome::Complete));
        let mut list = Vec::new();
        for outcome in [
            ReadingOutcome::Open,
            ReadingOutcome::Interrupted,
            ReadingOutcome::Refused,
        ] {
            let asked = union(with(outcome).flat_map(|(ranges, _): (Vec<Range>, _)| ranges));
            list.extend(within(&without(&asked, &read), range, outcome));
        }
        list.extend(within(&read, range, ReadingOutcome::Complete));
        list.sort_by_key(|w| (std::cmp::Reverse((w.t_from, w.t_to)), word(w.outcome)));
        Windows(list)
    }

    fn of_outcome(&self, outcome: ReadingOutcome) -> Vec<Range> {
        let of = self.0.iter().filter(|w| w.outcome == outcome);
        union(of.map(|w| (w.t_from, w.t_to)))
    }

    /// The time that some reading got through over the time that some reading asked for; `None`: none asked.
    fn covered_of_asked(&self) -> Option<f64> {
        let asked = union(self.0.iter().map(|w| (w.t_from, w.t_to)));
        let read = self.of_outcome(ReadingOutcome::Complete);
        share(seconds(&read), seconds(&asked))
    }
}

fn within(ranges: &[Range], range: Range, outcome: ReadingOutcome) -> impl Iterator<Item = Window> {
    let inside = cut(ranges, range).into_iter();
    inside.map(move |(t_from, t_to)| Window {
        t_from,
        t_to,
        outcome,
    })
}

/// The word of `outcome` in the column of `readings`.
fn word(outcome: ReadingOutcome) -> &'static str {
    match outcome {
        ReadingOutcome::Complete => "complete",
        ReadingOutcome::Interrupted => "interrupted",
        ReadingOutcome::Refused => "refused",
        ReadingOutcome::Open => "open",
    }
}

/// YYYYMM of `month`.
fn number(month: Date) -> u32 {
    let days = i32::try_from(month.days()).unwrap_or(0);
    let digits: String = date(days).split('-').take(2).collect();
    digits.parse().unwrap_or(0)
}

/// `YYYY-MM` of YYYYMM.
pub(crate) fn month_name(month: u32) -> String {
    format!("{:04}-{:02}", month / 100, month % 100)
}
