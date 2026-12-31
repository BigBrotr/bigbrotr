//! The exact count of the events of a filter (docs/spec/api.md#counts): the distinct keys of the table that holds every
//! condition, in slices whose keys fit the memory of one query. The bodies are read where a table cannot say it: for
//! `ids` and `coordinates`, and while a locator still has the rows of events that a prune removed. Whole days of kinds
//! are in `kind_day` up to its last insert day, and what came since is in `by_arrival`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use bigbrotr_core::doc::{CountBasis, CountGroup, Cut, DayCount, GroupBy, KindCount};
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_store::locator::Locator;

use super::estimate::sum;
use super::{FINAL, Id, Reads, SET, Source, Start, between, fix, now_s, one_of};
use crate::error::{date, first_of_month};
use crate::filter::Filter;
use crate::plan::{self, Path, Table};
use crate::slice::{Slice, Slicer};
use crate::stats::events::{Whole, whole_days};
use crate::{Plan, ReadError, TooBroad};

/// The most groups of a count.
const GROUPS: usize = 5_000;
/// The most rows of one statement: the engine holds each key in memory, about 120 bytes (measured: 28.8 GB for 241 M
/// keys, docs/spec/data.md#exact-counts), and an anonymous query has 1 GB at most.
const HELD: u64 = 4_000_000;
/// The rows that a count reads in a second, before it has read any (measured: 4 M keys of `by_time` take 0.9 s with the 4
/// threads of `reader`, at a load of 80 on 28 cores).
const PACE: u64 = 4_000_000;
/// The most rows that the exact count of whole days of kinds reads where `kind_day` has the number of its last insert day
/// alone (start value).
const EXACT: u64 = 1_000_000;
/// The rows of the granules of `by_arrival` at the ends of a range of epochs, of all parts (start value: 64 granules).
const ENDS: u64 = 65_536;
/// How long after its seal an epoch can wait for its acknowledgement, in seconds (start value). An arrival that is older, above
/// the last acknowledged epoch and in no open one of collect is of a writer that stopped: its body is stored, and no epoch
/// says so.
const ACKNOWLEDGED: u64 = 60;
/// The fewest rows of a statement whose time says how fast the next ones read: a shorter one is mostly its way to the
/// engine and back.
const TIMED: u64 = HELD / 4;
/// The day after 9999-12-31, in days since 1970-01-01: a later date has no four digits, so all of them are one group.
const NO_DATE: u64 = 2_932_897;

/// A count, and its basis.
pub(crate) struct Counted {
    pub(crate) count: u64,
    pub(crate) items: Option<Vec<CountGroup>>,
    pub(crate) basis: CountBasis,
    pub(crate) plan: Plan,
    /// The last insert day of the statistics table, and its cut.
    pub(crate) cut: Option<(String, Cut)>,
}

impl Counted {
    /// What the writers have counted (`Query::stored`).
    pub(crate) fn stored(count: u64) -> Counted {
        Counted {
            count,
            items: None,
            basis: CountBasis::Stored,
            plan: Plan::Stored,
            cut: None,
        }
    }
}

/// The events of each group: a kind, or the first day of a period in days since 1970-01-01. One group with no `by`.
struct Groups {
    by: Option<GroupBy>,
    of: BTreeMap<u64, u64>,
}

impl Groups {
    fn new(by: Option<GroupBy>) -> Groups {
        Groups {
            by,
            of: BTreeMap::new(),
        }
    }

    /// The key of a row in SQL, from its columns `created_at` and `kind`.
    fn sql(&self) -> String {
        match self.by {
            None => "toUInt64(0)".to_owned(),
            Some(GroupBy::Kind) => "toUInt64(kind)".to_owned(),
            Some(GroupBy::Day | GroupBy::Month) => {
                format!("least(intDiv(created_at, 86400), {NO_DATE})")
            }
        }
    }

    /// The most keys of one statement: the days of a month are grouped here, and more days than those of `GROUPS`
    /// months are in more months.
    fn keys(&self) -> usize {
        match self.by {
            Some(GroupBy::Month) => GROUPS * 31 + 1,
            _ => GROUPS + 1,
        }
    }

    /// Adds `n` events of `key`, a kind or a day.
    fn add(&mut self, key: u64, n: u64) {
        let key = match self.by {
            Some(GroupBy::Month) if key < NO_DATE => first_of_month(key),
            _ => key,
        };
        *self.of.entry(key).or_default() += n;
    }

    fn is_too_many(&self) -> bool {
        self.of.len() > GROUPS
    }

    fn count(&self) -> u64 {
        self.of.values().sum()
    }

    fn items(self) -> Option<Vec<CountGroup>> {
        let by = self.by?;
        let item = |(key, count): (u64, u64)| match by {
            GroupBy::Kind => CountGroup::Kind(KindCount {
                kind: u16::try_from(key).unwrap_or(u16::MAX),
                count,
            }),
            GroupBy::Day | GroupBy::Month => CountGroup::Day(DayCount {
                start: (key < NO_DATE).then(|| day(key)),
                count,
            }),
        };
        Some(self.of.into_iter().map(item).collect())
    }
}

/// `YYYY-MM-DD` of a day before `NO_DATE`.
fn day(day: u64) -> String {
    date(i32::try_from(day).unwrap_or(i32::MAX))
}

impl Reads<'_> {
    /// The number of the distinct events of `f`, on `path` or on the cheapest one, and of each group of `by`.
    pub(crate) async fn count(
        mut self,
        f: &Filter,
        by: Option<GroupBy>,
        path: Option<Path>,
    ) -> Result<Counted, ReadError> {
        let mut groups = Groups::new(by);
        if let Some(plan) = plan::fixed(f) {
            self.plan = plan;
            return self.of_bodies(f, None, groups).await;
        }
        // the number of the last insert day, where it is not the one of now
        let mut last = None;
        if path.is_none() {
            match self.of_days(f, by).await {
                Ok(Some(days)) if days.cut.is_none() => return Ok(days),
                Ok(days) => last = days,
                // the read of the record says how many groups there are, or what would fit
                Err(ReadError::QueryTooBroad { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        self.find_relay(f).await?;
        let paths = path.map_or_else(|| plan::paths(f), |path| vec![path]);
        let paths = paths.into_iter().map(|path| path.of_count(f)).collect();
        let (ways, looks) = self.ways(f, paths).await?;
        let paths = ways.into_iter().map(|way| way.path).collect();
        let path = self.cheapest(f, paths).await?;
        self.plan = path.main.plan();
        let source = Source::of(&path, f, &self.relay);
        let left = self.remaining(f)?;
        if !path.holds_all() || self.q.has_removed(&source.locators, left).await? {
            return self.of_bodies(f, Some(path), groups).await;
        }
        // A search is counted month by month, and takes the granules of its matches twice: for their keys, then for the
        // events of these keys as they are now.
        let by_words = path.main == Table::Text;
        let most = self.budget.max_rows_to_read;
        let (mut slicer, times) = if by_words {
            (Slicer::of_months(f.since, now_s(), most), 2)
        } else {
            (Slicer::of_count(f.since, now_s(), most), 1)
        };
        let cost = |rows: &[Option<u64>]| sum(rows).map(|rows| rows.saturating_mul(times));
        // The most rows of an estimate whose cost is inside the budget and at most `cost`.
        let estimate_of = |cost: u64| cost.min(most) / times;
        let whole = slicer.whole(f.until);
        let rows = self.rows_of(&source, f, &whole).await?;
        let all = cost(&rows).filter(|rows| self.has_room(*rows));
        if let Some(last) = last.take_if(|_| all.is_none_or(|all| all > EXACT)) {
            return Ok(last);
        }
        let Some(all) = all else {
            let paced = in_time(PACE, Duration::from_secs(1), self.budget.max_time);
            let since = self
                .since_of(&source, f, &slicer, whole, estimate_of(paced))
                .await?;
            return Err(self.over(cost(&rows), fix(f)).with_fits(since));
        };
        self.spent += all;

        // the estimate of the whole range is in the budget: those of its slices only say how many keys a statement holds
        let mut left = if by_words {
            let month = slicer.month(f.until);
            Some((month, self.rows_of(&source, f, &month).await?))
        } else {
            Some((whole, rows))
        };
        let (mut read, mut pace) = (0u64, None);
        while let Some((mut slice, mut rows)) = left {
            // The pace of the last statement says whether the rest ends in time: a refusal now, not when the time has
            // ended.
            let (rest, time) = (all.saturating_sub(read), self.remaining(f)?);
            if let Some((n, took)) = pace
                && in_time(n, took, time) < rest
            {
                if let Some(last) = last {
                    return Ok(last);
                }
                let paced = in_time(n, took, self.budget.max_time) / 2;
                self.spent = self.spent.saturating_sub(rest);
                let since = self
                    .since_of(&source, f, &slicer, whole, estimate_of(paced))
                    .await?;
                let whole = self.budget.max_time.saturating_sub(time) + needs(n, took, rest);
                let cause = TooBroad::OverTime(self.rows(all), whole);
                return Err(self.too_broad(cause, fix(f)).with_fits(since));
            }
            // A range with no match of a search is passed over whole.
            while !is_held(&rows) || (by_words && sum(&rows) != Some(0)) {
                let Some(half) = slicer.halved(&slice) else {
                    if is_held(&rows) {
                        break;
                    }
                    // A set costs a granule of each part for each author, however short the slice: the bodies decide.
                    return self.of_bodies(f, None, Groups::new(by)).await;
                };
                slice = half;
                rows = self.rows_of(&source, f, &slice).await?;
            }
            let n = cost(&rows).unwrap_or(0);
            // with an estimate of 0 no granule can hold a row
            if n > 0 {
                let start = Instant::now();
                let sql = if by_words {
                    self.found(&source, &groups, &slice)
                } else {
                    keys(&path, &source, &groups, &slice)
                };
                for (key, n) in self.fetch::<(u64, u64)>(&sql, f).await? {
                    groups.add(key, n);
                }
                if groups.is_too_many() {
                    return Err(self.too_broad(TooBroad::Groups, vec![by_fewer(by)]));
                }
                read = read.saturating_add(n);
                pace = (n >= TIMED).then(|| (n, start.elapsed())).or(pace);
            }
            slicer.take(&slice, 0);
            left = match slicer.below(&slice, false) {
                Some(top) => {
                    let next = if by_words && n > 0 {
                        slicer.month(Some(top))
                    } else {
                        slicer.next(Some(top))
                    };
                    let rows = self.rows_of(&source, f, &next).await?;
                    Some((next, rows))
                }
                None => None,
            };
        }
        self.missed(&looks, &source.locators).await?;
        let is_whole = matches!(path.main, Table::Events | Table::Sightings | Table::Text);
        Ok(Counted {
            count: groups.count(),
            items: groups.items(),
            basis: if is_whole && path.sets.is_empty() {
                CountBasis::DistinctIds
            } else {
                CountBasis::Locator
            },
            plan: self.plan,
            cut: None,
        })
    }

    /// The number of the events of the restricted kinds, by the start of the key of `events`: `by_time` would be read whole
    /// for them.
    pub(crate) async fn restricted(self) -> Result<u64, ReadError> {
        let f = Filter {
            kinds: RESTRICTED.map(|kind| kind.0).to_vec(),
            ..Filter::default()
        };
        let sql = format!(
            "SELECT count() FROM bigbrotr.events FINAL WHERE {} {}",
            one_of("kind", &f.kinds),
            self.q.settings(FINAL)
        );
        Ok(self.fetch::<u64>(&sql, &f).await?.into_iter().sum())
    }

    /// The number of the distinct events of `f`, up to `most`: a number for a person beside a list. A filter with more of
    /// them costs about as much as one with `most`: the statement ends when it has so many keys.
    pub(crate) async fn count_to(mut self, f: &Filter, most: u64) -> Result<u64, ReadError> {
        if plan::fixed(f).is_none() && f.search.is_none() {
            self.find_relay(f).await?;
            let paths = plan::paths(f).into_iter().map(|path| path.of_count(f));
            let (ways, looks) = self.ways(f, paths.collect()).await?;
            let paths = ways.into_iter().map(|way| way.path).collect();
            let path = self.cheapest(f, paths).await?;
            let source = Source::of(&path, f, &self.relay);
            let slicer = Slicer::of_count(f.since, now_s(), self.budget.max_rows_to_read);
            let whole = slicer.whole(f.until);
            let rows = self.rows_of(&source, f, &whole).await?;
            let mut sets = rows.iter().skip(1);
            if sets.all(|rows| rows.is_some_and(|rows| rows <= SET))
                && path.holds_all()
                && !self
                    .q
                    .has_removed(&source.locators, self.remaining(f)?)
                    .await?
            {
                self.plan = path.main.plan();
                let (key, from) = keyed(&path, &source, &whole);
                let sql =
                    format!("SELECT count() FROM (SELECT DISTINCT {key} {from} LIMIT {most})");
                let found: Vec<u64> = self.fetch(&sql, f).await?;
                self.missed(&looks, &source.locators).await?;
                return Ok(found.into_iter().sum());
            }
        }
        let mut n = 0u64;
        let want = usize::try_from(most).unwrap_or(usize::MAX);
        self.walk(f, None, None, Some(want), |rows: Vec<Id>| {
            n += u64::try_from(rows.len()).unwrap_or(u64::MAX);
        })
        .await?;
        Ok(n.min(most))
    }

    /// The events of a search in `slice`, by group: the keys of the rows that match, by the text index, then the events of
    /// these keys. So a row that a merge has not replaced yet is no event more, and an event that lost its content is none.
    fn found(&self, source: &Source, groups: &Groups, slice: &Slice) -> String {
        let phrases = self.question.iter().flat_map(|q| q.conditions(true));
        let phrases: String = phrases.map(|c| format!(" AND {c}")).collect();
        format!(
            "SELECT {} AS g, count() FROM bigbrotr.events AS e FINAL \
             WHERE (e.kind, e.pubkey, e.created_at, e.id) IN \
             (SELECT kind, pubkey, created_at, id {}{phrases}) AND e.level = 'full'{} \
             GROUP BY g ORDER BY g LIMIT {} {}",
            groups.sql(),
            source.rows(slice, &Start::at(slice.to)),
            between(slice.from, slice.to),
            groups.keys(),
            self.q.settings(FINAL)
        )
    }

    /// The same from the bodies, all of them.
    async fn of_bodies(
        mut self,
        f: &Filter,
        path: Option<Path>,
        mut groups: Groups,
    ) -> Result<Counted, ReadError> {
        let by = groups.by;
        self.walk(f, None, path, None, |rows: Vec<Id>| {
            for row in rows {
                let key = match by {
                    None => 0,
                    Some(GroupBy::Kind) => row.kind.into(),
                    Some(GroupBy::Day | GroupBy::Month) => (row.created_at / 86_400).min(NO_DATE),
                };
                groups.add(key, 1);
            }
        })
        .await?;
        if groups.is_too_many() {
            return Err(self.too_broad(TooBroad::Groups, vec![by_fewer(by)]));
        }
        Ok(Counted {
            count: groups.count(),
            items: groups.items(),
            basis: CountBasis::DistinctIds,
            plan: self.plan,
            cut: None,
        })
    }

    /// The same from `kind_day`, for whole days of kinds and nothing else, with the events that arrived after its last
    /// insert day. Where these cannot be added it is the number of that day, and has its cut. `None` when the table cannot
    /// say it, as after a prune: it still counts the events that are gone.
    async fn of_days(&self, f: &Filter, by: Option<GroupBy>) -> Result<Option<Counted>, ReadError> {
        let Some(whole) = Whole::of(f) else {
            return Ok(None);
        };
        if self.q.has_pruned(self.remaining(f)?).await? {
            return Ok(None);
        }
        let mut groups = Groups::new(by);
        let column = match by {
            None => "toUInt64(0)",
            Some(GroupBy::Kind) => "toUInt64(kind)",
            Some(GroupBy::Day | GroupBy::Month) => "toUInt64(toUInt16(day))",
        };
        let budget = crate::Budget {
            max_time: self.remaining(f)?,
            ..self.budget
        };
        let of = (column, groups.keys());
        let Some(days) = whole_days(self.q, &whole, of, by, budget).await? else {
            return Ok(None);
        };
        let since = self.arrived_after(f, &whole, days.day, &groups).await?;
        let is_of_now = since.is_some();
        for (key, n) in days.rows.into_iter().chain(since.unwrap_or_default()) {
            groups.add(key, n);
        }
        if groups.is_too_many() {
            return Err(self.too_broad(TooBroad::Groups, vec![by_fewer(by)]));
        }
        Ok(Some(Counted {
            count: groups.count(),
            items: groups.items(),
            basis: CountBasis::Statistics,
            plan: Plan::KindDay,
            cut: (!is_of_now).then_some((days.complete_to, days.cut)),
        }))
    }

    /// The number of `count` where it comes from `kind_day` and is the one of now.
    pub(crate) async fn count_of_days(&self, f: &Filter) -> Result<Option<u64>, ReadError> {
        let counted = self.of_days(f, None).await?;
        Ok(counted.filter(|c| c.cut.is_none()).map(|c| c.count))
    }

    /// The events of `whole` that arrived after the insert day `day`, by group. `None` where the arrivals of that time are
    /// no proof of it: an event that came again, as a richer body, has a second arrival, and each one that an import brought
    /// has an arrival too. Collect counts the new events of each day in the transaction of their epoch, and each has an
    /// arrival: with as many arrivals and as many ids as these, each arrival is one new event. The arrivals of every kind are
    /// compared, those of the kinds that this caller does not get too, and only the groups that it asks for are given.
    async fn arrived_after(
        &self,
        f: &Filter,
        whole: &Whole,
        day: u16,
        groups: &Groups,
    ) -> Result<Option<Vec<(u64, u64)>>, ReadError> {
        let look = self.q.look(Locator::ByArrival).await?;
        let seen = self.q.acknowledged(day).await?;
        let Some(new) = seen.new_after(day).filter(|new| *new <= HELD) else {
            return Ok(None);
        };
        // the number of an epoch is the millisecond of its seal, and its insert day that of the seal
        let from = (u64::from(day) + 1) * 86_400_000;
        let to = seen.last.max(now_s().saturating_sub(ACKNOWLEDGED) * 1_000);
        let open: Vec<String> = seen.open.iter().map(u64::to_string).collect();
        let without = match open.is_empty() {
            true => String::new(),
            false => format!(" AND epoch NOT IN ({})", open.join(", ")),
        };
        let sql = format!(
            "SELECT {} AS g, toBool({}) AS is_asked, uniqExact(created_at, kind, id8, pk4) AS n, \
             sum(n) OVER () AS ids, sum(count()) OVER () AS arrivals \
             FROM bigbrotr.by_arrival WHERE epoch BETWEEN {from} AND {to}{without} \
             GROUP BY g, is_asked ORDER BY is_asked DESC, g LIMIT {}",
            groups.sql(),
            whole.of_event(),
            groups.keys(),
        );
        let budget = crate::Budget {
            max_time: self.remaining(f)?,
            ..self.budget
        };
        let reads = Reads::new(self.q.whole(), Plan::KindDay, budget, None);
        // more arrivals than new events: they prove nothing, and an import can bring any number of them
        let most = new.saturating_add(ENDS);
        if reads
            .estimated(&sql, f)
            .await?
            .is_none_or(|rows| rows > most)
        {
            return Ok(None);
        }
        let rows: Vec<(u64, bool, u64, u64, u64)> = match reads.fetch(&sql, f).await {
            Err(ReadError::QueryTooBroad { .. }) => return Ok(None),
            rows => rows?,
        };
        let arrived = rows.first().map_or((0, 0), |(.., ids, n)| (*ids, *n));
        let later = self.q.look(Locator::ByArrival).await?;
        if arrived != (new, new) || look.proves_miss(&later).is_err() {
            return Ok(None);
        }
        let asked = rows.into_iter().filter(|(_, is_asked, ..)| *is_asked);
        Ok(Some(asked.map(|(key, _, n, ..)| (key, n)).collect()))
    }
}

/// The time that a read which took `took` for `n` rows needs for `rows`.
fn needs(n: u64, took: Duration, rows: u64) -> Duration {
    let micros = took.as_micros() * u128::from(rows) / u128::from(n.max(1));
    Duration::from_micros(u64::try_from(micros).unwrap_or(u64::MAX))
}

/// The rows that a read which took `took` for `rows` reads in `time`.
pub(super) fn in_time(rows: u64, took: Duration, time: Duration) -> u64 {
    let rows = u128::from(rows) * time.as_micros() / took.as_micros().max(1);
    u64::try_from(rows).unwrap_or(u64::MAX)
}

/// Whether the memory of one query holds the keys of the main table and the rows of each set.
fn is_held(rows: &[Option<u64>]) -> bool {
    let most = |i| if i == 0 { HELD } else { SET };
    let mut rows = rows.iter().enumerate();
    rows.all(|(i, rows)| rows.is_some_and(|rows| rows <= most(i)))
}

/// The distinct keys of `slice`, by group.
fn keys(path: &Path, source: &Source, groups: &Groups, slice: &Slice) -> String {
    let (key, from) = keyed(path, source, slice);
    format!(
        "SELECT {} AS g, uniqExact({key}) {from} GROUP BY g ORDER BY g LIMIT {}",
        groups.sql(),
        groups.keys()
    )
}

/// The columns that make a row of `slice` one event, and its rows, from `FROM` on.
fn keyed(path: &Path, source: &Source, slice: &Slice) -> (String, String) {
    let main = &source.main;
    let key = match path.main {
        Table::Events | Table::Sightings => "id".to_owned(),
        _ => format!(
            "created_at, kind, {}, {}",
            main.pk.unwrap_or(main.id),
            main.id
        ),
    };
    // two versions of one body can hold other tags: the one that stays decides
    let is_merged = path.main == Table::Events && main.from.contains("arrayExists");
    let from = source.rows(slice, &Start::at(slice.to));
    let from = if is_merged {
        from.replacen(" WHERE ", " FINAL WHERE ", 1)
    } else {
        from
    };
    (key, from)
}

/// What a client changes when its count has too many groups.
fn by_fewer(by: Option<GroupBy>) -> String {
    let fix = match by {
        Some(GroupBy::Day) => "by=month, or narrow since/until",
        Some(GroupBy::Kind) => "add kinds",
        Some(GroupBy::Month) | None => "narrow since/until",
    };
    fix.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a count goes on while its pace so far reads the rest in the time left, and a refused one names a range
    // that the same pace reads and the time that it would need. Source of truth: the rule of three, by hand.
    #[test]
    fn pace_of_a_count() {
        let ms = Duration::from_millis;
        assert_eq!(in_time(4_000_000, ms(900), ms(9_000)), 40_000_000);
        assert_eq!(in_time(PACE, ms(1_000), ms(10_000)), 40_000_000);
        assert_eq!(in_time(7, ms(0), ms(1)), 7_000);
        assert_eq!(in_time(u64::MAX, ms(1), ms(10)), u64::MAX);
        assert_eq!(in_time(5, ms(1), ms(0)), 0);
        assert_eq!(needs(4_000_000, ms(900), 40_000_000), ms(9_000));
        assert_eq!(
            needs(PACE, ms(1_000), 18_063_146),
            Duration::from_micros(4_515_786)
        );
        assert_eq!(needs(1, ms(1), 0), ms(0));
    }

    // Property: a month starts at its first day, leap years and the last month of the calendar too, and what is dated
    // after 9999-12-31 is one group with no date, the last one. Source of truth: the calendar, by hand.
    #[test]
    fn groups_of_months() {
        let mut groups = Groups::new(Some(GroupBy::Month));
        // 1970-01-31, 1970-02-01, 2024-02-29, 9999-12-31, the day after it
        for day in [30, 31, 19_782, NO_DATE - 1, NO_DATE] {
            groups.add(day, 2);
        }
        assert_eq!(groups.count(), 10);
        let starts: Vec<Option<String>> = groups
            .items()
            .unwrap()
            .into_iter()
            .map(|item| match item {
                CountGroup::Day(day) => day.start,
                CountGroup::Kind(_) => panic!("a kind"),
            })
            .collect();
        let expected = [
            Some("1970-01-01"),
            Some("1970-02-01"),
            Some("2024-02-01"),
            Some("9999-12-01"),
            None,
        ];
        assert_eq!(starts, expected.map(|s| s.map(str::to_owned)));
    }
}
