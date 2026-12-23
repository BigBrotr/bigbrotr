//! The exact count of the events of a filter (docs/spec/api.md#counts): the distinct keys of the table that holds every
//! condition, in slices whose keys fit the memory of one query. The bodies are read where a table cannot say it: for
//! `ids` and `coordinates`, and while a locator still has the rows of events that a prune removed. Whole days of kinds
//! that are over the budget are in `kind_day`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{CountBasis, CountGroup, Cut, DayCount, GroupBy, KindCount};

use super::{Id, Reads, SET, Source, Start, between, fix, now};
use crate::error::date;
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

/// The first day of the month of `day`.
fn first_of_month(day: u64) -> u64 {
    let of_month: u64 = self::day(day)[8..].parse().unwrap_or(1);
    day + 1 - of_month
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
        if f.relay.is_some() {
            self.relay = self.relay_addresses(f).await?;
        }
        let path = match path {
            Some(path) => path.of_count(f),
            None => self.cheapest(f, None, None).await?,
        };
        self.plan = path.main.plan();
        let source = Source::of(&path, f, &self.relay);
        if !path.holds_all() || self.q.has_removed(&source.locators).await? {
            return self.of_bodies(f, Some(path), groups).await;
        }
        let before = self.looks(&source).await?;
        let mut slicer = Slicer::of_count(f.since, now(), self.budget.max_rows_to_read);
        let whole = slicer.whole(f.until);
        let rows = self.rows_of(&source, f, &whole).await?;
        if !fits(&rows, |rows| self.has_room(rows)) {
            if let Some(counted) = self.of_statistics(f, by).await? {
                return Ok(counted);
            }
            let sum = sum(&rows);
            let since = self.since_that_fits(&source, f, &slicer, whole).await?;
            return Err(self.over(sum, fix(f)).with_fits(since));
        }
        self.spent += sum(&rows).unwrap_or(0);

        // the estimate of the whole range is in the budget: those of its slices only say how many keys a statement holds
        let mut left = Some((whole, rows));
        while let Some((mut slice, mut rows)) = left {
            while !is_held(&rows) {
                let Some(half) = slicer.halved(&slice) else {
                    return Err(self.over(sum(&rows), fix(f)));
                };
                slice = half;
                rows = self.rows_of(&source, f, &slice).await?;
            }
            // with an estimate of 0 no granule can hold a row
            if sum(&rows).is_none_or(|rows| rows > 0) {
                let sql = keys(&path, &source, &groups, &slice);
                for (key, n) in self.fetch::<(u64, u64)>(&sql, f).await? {
                    groups.add(key, n);
                }
                if groups.is_too_many() {
                    return Err(self.too_broad(TooBroad::Groups, vec![by_fewer(by)]));
                }
            }
            slicer.take(&slice, 0);
            left = match slicer.below(&slice) {
                Some(top) => {
                    let next = slicer.next(Some(top));
                    let rows = self.rows_of(&source, f, &next).await?;
                    Some((next, rows))
                }
                None => None,
            };
        }
        self.missed(&before).await?;
        let is_whole = matches!(path.main, Table::Events | Table::Sightings);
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

    /// The same from `kind_day`, for whole days of kinds and nothing else; `None` when it cannot say it.
    async fn of_statistics(
        &self,
        f: &Filter,
        by: Option<GroupBy>,
    ) -> Result<Option<Counted>, ReadError> {
        let Some(days) = Whole::of(f) else {
            return Ok(None);
        };
        let mut groups = Groups::new(by);
        let column = match by {
            None => "toUInt64(0)",
            Some(GroupBy::Kind) => "toUInt64(kind)",
            Some(GroupBy::Day | GroupBy::Month) => "toUInt64(toUInt16(day))",
        };
        let left = self.remaining(f)?;
        let budget = crate::Budget {
            max_time: left,
            ..self.budget
        };
        let of = (column, groups.keys());
        let read = whole_days(self.q, &days, of, by, budget).await?;
        let Some((rows, complete_to, cut)) = read else {
            return Ok(None);
        };
        for (key, n) in rows {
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
            cut: Some((complete_to, cut)),
        }))
    }

    /// The estimates of the reads of `slice`: the main table, then each set.
    async fn rows_of(
        &self,
        source: &Source,
        f: &Filter,
        slice: &Slice,
    ) -> Result<Vec<Option<u64>>, ReadError> {
        let mut rows = Vec::new();
        for sql in source.reads(slice, &Start::at(slice.to)) {
            rows.push(self.estimated(&sql, f).await?);
        }
        Ok(rows)
    }

    /// The oldest `since` with which the count is inside the budget, as the estimates of the halves of `slice` say it.
    async fn since_that_fits(
        &self,
        source: &Source,
        f: &Filter,
        slicer: &Slicer,
        mut slice: Slice,
    ) -> Result<Option<u64>, ReadError> {
        while let Some(half) = slicer.halved(&slice) {
            let rows = self.rows_of(source, f, &half).await?;
            if fits(&rows, |rows| self.has_room(rows)) {
                return Ok(Some(half.from));
            }
            slice = half;
        }
        Ok(None)
    }
}

/// The rows of a statement; `None` when the engine refused to estimate a part of it.
fn sum(rows: &[Option<u64>]) -> Option<u64> {
    rows.iter()
        .try_fold(0u64, |sum, rows| Some(sum.saturating_add((*rows)?)))
}

fn fits(rows: &[Option<u64>], has_room: impl Fn(u64) -> bool) -> bool {
    sum(rows).is_some_and(has_room)
}

/// Whether the memory of one query holds the keys of the main table and the rows of each set.
fn is_held(rows: &[Option<u64>]) -> bool {
    let most = |i| if i == 0 { HELD } else { SET };
    let mut rows = rows.iter().enumerate();
    rows.all(|(i, rows)| rows.is_some_and(|rows| rows <= most(i)))
}

/// The distinct keys of `slice`, by group.
fn keys(path: &Path, source: &Source, groups: &Groups, slice: &Slice) -> String {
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
    let from = if is_merged {
        main.from.replacen(" WHERE ", " FINAL WHERE ", 1)
    } else {
        main.from.clone()
    };
    let range = between(slice.from, slice.to);
    let sets = source.sets.iter();
    let sets = sets.map(|(key, set)| format!(" AND {key} IN ({set}{range})"));
    format!(
        "SELECT {} AS g, uniqExact({key}) {from}{range}{} GROUP BY g ORDER BY g LIMIT {}",
        groups.sql(),
        sets.collect::<String>(),
        groups.keys()
    )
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
