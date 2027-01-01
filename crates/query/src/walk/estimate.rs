//! What a read costs before it runs, held against the budget of its request (docs/spec/api.md#budget), and which path
//! reads a range for the least (docs/spec/api.md#read-paths, "The cheapest path"). Each number is of rows, and a row that
//! a merge has not replaced yet is one of them: it says what a read takes, and an answer gives it only as an upper bound,
//! named as one (`matching_at_most`, `count_at_most`). So this is the one place that may count with a plain `count()`
//! (docs/spec/data.md#exact-counts).

use std::collections::HashMap;

use super::{ESTIMATE, Reads, Rows, SET, Source, Start, Walk, Way, between, fix, window};
use crate::filter::Filter;
use crate::plan::{self, Path, Table};
use crate::slice::{Slice, Slicer};
use crate::{ReadError, TooBroad};

/// The most rows of a way in which its events are counted before the first slice, at most a sixteenth of the budget.
const FEW: u64 = 131_072;
/// The rows of two granules of the locators with the largest ones: where a key holds one value, only the granule at each
/// of its ends has rows of others, so with more rows in a part (start value) it leads to many events, and no count says more.
const ENDS: u64 = 16_384;

/// The parts in which a read by keys is taken to meet its rows (start value). It takes at most a granule of each for each
/// key, and far less where keys are neighbours. A month whose merges are far behind has more (`makes_again`).
pub(super) const PARTS: u64 = 16;

/// The part of the rows of a request that the number of the matches of a search can read beside its page (start value).
const MATCHING_ROWS: u64 = 16;

/// The most rows that a refused count reads to see that the range which it names holds an event (start value). A range
/// with more is taken to hold one: the rows are those of a value that the filter asks for.
const LOOKED: u64 = 1_000_000;

/// The settings of a count from the text index alone. The profile `bb_public` has them for the user who may set none
/// (`Query::settings`).
const FROM_INDEX: &str = "SETTINGS use_skip_indexes = 1, use_query_condition_cache = 0";

/// The rows that the files of a part are worth which an estimate opens (start value).
const OPENED: u64 = 8_192;

/// What a read takes, as the engine says before it.
#[derive(Clone, Copy)]
pub(super) struct Estimate {
    rows: u64,
    parts: u64,
}

/// The rows of `sightings`, from the marks of its parts, and the relays that stand for an import. The pairs of an event
/// and a relay are no more than these rows (`Sightings::count_at_most`). A `count()` would read the table while a part has
/// rows that a prune hid; the marks count those too.
pub(crate) const SIGHTING_ROWS: &str = "SELECT \
     assumeNotNull((SELECT sum(rows_in_granule) FROM mergeTreeIndex(currentDatabase(), 'sightings'))), \
     assumeNotNull((SELECT count() FROM relay_urls WHERE network = 'import'))";

/// What a way costs for a range of `created_at`.
#[derive(Clone, Copy)]
pub(super) struct Cost {
    pub(super) way: usize,
    /// The rows of its tables, which the budget counts. `None`: the engine refused to estimate one of them, or a set has
    /// more rows than a statement holds.
    pub(super) rows: Option<u64>,
    /// The parts in which its main table has them.
    pub(super) parts: u64,
    /// The same with the weight of each (`Path::read`).
    pub(super) read: u64,
    /// The rows of its sets, with their weight: a granule at least for each key value in each part, however short the range.
    pub(super) sets: u64,
    /// The most events that its rows can be.
    pub(super) events: u64,
    /// With what the open conditions cost (`Path::follow`), to compare the ways.
    pub(super) all: u64,
}

impl Cost {
    /// `estimates`: those of its tables, the main one first. `kin`: as in `Walk`.
    fn of(way: usize, w: &Way, estimates: &[Option<Estimate>], kin: u64) -> Cost {
        let rows: Vec<Option<u64>> = estimates.iter().map(|e| e.map(|e| e.rows)).collect();
        let is_held = |(i, rows): (usize, &Option<u64>)| rows.filter(|n| i == 0 || *n <= SET);
        let rows: Option<Vec<u64>> = rows.iter().enumerate().map(is_held).collect();
        let read = rows.as_deref().map_or(u64::MAX, Path::read);
        let main = rows.as_ref().and_then(|rows| rows.first()).copied();
        // no more events than the smallest of its tables has rows
        let events = rows.iter().flatten().fold(w.events, |n, rows| n.min(*rows));
        Cost {
            way,
            parts: estimates.first().copied().flatten().map_or(0, |e| e.parts),
            rows: rows.map(|rows| rows.iter().fold(0, |sum, n| n.saturating_add(sum))),
            read,
            sets: main.map_or(0, |main| read.saturating_sub(main)),
            events,
            all: read.saturating_add(w.path.follow(events, kin)),
        }
    }

    /// Whether its sets are most of it, and more than the files are worth that the estimate of a longer range opens: that
    /// range costs about the same.
    fn is_of_sets(self) -> bool {
        self.sets > self.all / 2 && self.sets > self.parts.saturating_mul(OPENED)
    }

    /// Whether it is at most twice `other`, or has no more rows over it than the files of its parts are worth.
    fn is_little_over(self, other: Cost) -> bool {
        let files = other.parts.saturating_mul(OPENED);
        self.is_near(other) || self.rows.is_some() && self.all <= other.all.saturating_add(files)
    }

    /// Whether it is at most twice `other`.
    pub(super) fn is_near(self, other: Cost) -> bool {
        self.rows.is_some() && self.all <= other.all.saturating_mul(2)
    }
}

/// The rows of one part that a read of `n` keys takes, a granule of `rows` rows for each.
pub(super) fn of_keys(n: usize, rows: u64) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX).saturating_mul(rows)
}

impl Reads<'_> {
    /// The rows that `sql` would read. `None`: they pass the row limit of the user, and the engine, which counts them as
    /// for the read, refused the estimate itself.
    pub(super) async fn estimated(&self, sql: &str, f: &Filter) -> Result<Option<u64>, ReadError> {
        Ok(self.estimate_of(sql, f).await?.map(|e| e.rows))
    }

    /// The same with the parts.
    async fn estimate_of(&self, sql: &str, f: &Filter) -> Result<Option<Estimate>, ReadError> {
        // the columns of the answer: database, table, parts, rows, marks
        match self
            .fetch_as::<(String, String, u64, u64, u64)>(
                &format!("EXPLAIN ESTIMATE {sql}"),
                f,
                ESTIMATE,
            )
            .await
        {
            Ok((tables, _)) => Ok(Some(Estimate {
                rows: tables.iter().map(|t| t.3).fold(0, u64::saturating_add),
                parts: tables.iter().map(|t| t.2).fold(0, u64::saturating_add),
            })),
            Err(ReadError::QueryTooBroad {
                cause: TooBroad::RowLimit(_),
                ..
            }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Whether a read by keys, which take `rows` rows of one part (`of_keys`), needs no estimate: that would cost as much as
    /// the read. `max_rows_to_read` ends one that meets many more parts than `PARTS`, and none is small after it.
    pub(super) fn is_small(&self, rows: u64) -> bool {
        !self.estimates_all && self.has_room(rows.saturating_mul(PARTS))
    }

    /// Lets `reads` by keys, which take `rows` rows of one part, through, as `is_small` or by their estimates, which are no
    /// part of the budget: each counts when it is made (`read`). Past the budget, `422 query-too-broad`.
    pub(super) async fn expect(
        &self,
        reads: &[String],
        f: &Filter,
        rows: u64,
    ) -> Result<(), ReadError> {
        if self.is_small(rows) {
            return Ok(());
        }
        let mut sum = Some(0u64);
        for sql in reads {
            let rows = self.estimated(sql, f).await?;
            sum = sum.zip(rows).map(|(a, b)| a.saturating_add(b));
            if !sum.is_some_and(|rows| self.has_room(rows)) {
                return Err(self.over(sum, fix(f)));
            }
        }
        Ok(())
    }

    /// Adds the estimate of `sql` to the request, and gives it; past the budget, `422 query-too-broad`.
    pub(super) async fn estimate(&mut self, sql: &str, f: &Filter) -> Result<u64, ReadError> {
        match self.estimated(sql, f).await? {
            Some(rows) if self.has_room(rows) => {
                self.spent += rows;
                Ok(rows)
            }
            rows => Err(self.over(rows, fix(f))),
        }
    }

    /// The rows that the search of `f` matches in its whole range, a phrase and the other fields included: no fewer than
    /// its events, for a row that a merge has not replaced yet is one of them. `None` when the read of them costs more
    /// than its part of the budget (`MATCHING_ROWS`), or has no time, and for the fields that are in no row of `events`. For words alone the engine counts them from the index, with no row read, but only with no cached
    /// condition, and only with a token: the row policy of a visitor reads the kind of each match.
    pub(crate) async fn matching_at_most(&self, f: &Filter) -> Result<Option<u64>, ReadError> {
        let is_in_row = f.ids.is_empty() && f.coordinates.is_empty() && f.relay.is_none();
        let Some(question) = self.question.as_ref().filter(|_| is_in_row) else {
            return Ok(None);
        };
        let of = Rows::of(Table::Text, f, &self.relay);
        let phrases = question.conditions(true);
        let phrases = phrases.iter().map(|c| format!(" AND {c}"));
        let sql = format!(
            "SELECT count() {}{}{} {}",
            of.from,
            window(f, "created_at"),
            phrases.collect::<String>(),
            self.q.settings(FROM_INDEX),
        );
        // a page of no event reads nothing
        let most = match f.limit {
            0 => 0,
            _ => self.budget.max_rows_to_read / MATCHING_ROWS,
        };
        let count = async {
            match self.estimated(&sql, f).await? {
                Some(rows) if rows <= most && self.has_room(rows) => {
                    self.fetch::<u64>(&sql, f).await
                }
                _ => Ok(Vec::new()),
            }
        };
        match count.await {
            Ok(rows) => Ok(rows.first().copied()),
            Err(ReadError::QueryTooBroad { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The estimates of the reads of `slice`: the main table, then each set.
    pub(super) async fn rows_of(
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

    /// An old `since` with which the estimate of the count of `whole`, which does not fit, is at most `most` rows, and that
    /// count is not 0, as it is for the time after the last import: a halving of `whole` finds a range that fits, and while
    /// it holds no event one between it and the last that did not fit. Each is estimated whole, up to the end of `whole`, as
    /// the count reads it: two ranges beside each other share a granule in each part, so their sum says too much. `None`: no
    /// range that fits holds one.
    pub(super) async fn since_of(
        &self,
        source: &Source,
        f: &Filter,
        slicer: &Slicer,
        whole: Slice,
        most: u64,
    ) -> Result<Option<u64>, ReadError> {
        let room = self.budget.max_rows_to_read.saturating_sub(self.spent);
        let mut left = LOOKED.min(room);
        // the shortest range that does not fit, and the longest that is known to hold no event, with its rows
        let (mut over, mut empty) = (whole, None::<(Slice, u64)>);
        while let Some(slice) = match &empty {
            None => slicer.halved(&over),
            Some((empty, _)) => slicer.between(&over, empty),
        } {
            let rows = sum(&self.rows_of(source, f, &slice).await?);
            let Some(rows) = rows.filter(|rows| *rows <= most) else {
                over = slice;
                continue;
            };
            let more = empty.map_or(rows, |(_, known)| rows.saturating_sub(known));
            let part = empty.map_or(slice, |(empty, _)| slicer.older(&slice, &empty));
            // with an estimate of 0 no granule can hold a row
            if more > left || rows > 0 && self.has_event(source, f, &part).await? {
                return Ok(Some(slice.from));
            }
            left -= more;
            empty = Some((slice, rows));
        }
        Ok(None)
    }

    /// Whether a row of `slice` is one of the count of `f`.
    async fn has_event(
        &self,
        source: &Source,
        f: &Filter,
        slice: &Slice,
    ) -> Result<bool, ReadError> {
        let words = self.question.iter().flat_map(|q| q.conditions(true));
        let words: String = words.map(|c| format!(" AND {c}")).collect();
        let rows = source.rows(slice, &Start::at(slice.to));
        let found: Vec<u8> = self
            .fetch(&format!("SELECT 1 {rows}{words} LIMIT 1"), f)
            .await?;
        Ok(!found.is_empty())
    }

    /// The one of `paths` that counts `f` for the fewest rows. The estimates of its tables read nothing, so they take only time of
    /// the budget.
    pub(super) async fn cheapest(
        &mut self,
        f: &Filter,
        paths: Vec<Path>,
    ) -> Result<Path, ReadError> {
        let mut rows: HashMap<Table, u64> = HashMap::new();
        if paths.len() > 1 {
            let range = between(f.since.unwrap_or(0), f.until);
            for table in paths.iter().flat_map(Path::tables) {
                if rows.contains_key(&table) {
                    continue;
                }
                self.plan = table.plan();
                let of = Rows::of(table, f, &self.relay);
                let sql = format!("SELECT DISTINCT created_at {}{range}", of.from);
                let estimate = self.estimated(&sql, f).await?;
                rows.insert(table, estimate.unwrap_or(u64::MAX));
            }
        }
        plan::cheapest(paths, |table| rows.get(&table).copied().unwrap_or(0))
            .ok_or_else(|| self.too_broad(TooBroad::NoPath, fix(f)))
    }

    /// What each way of `w` that is `asked` costs in `slice` from `start`, the least first.
    pub(super) async fn costs(
        &mut self,
        w: &Walk<'_>,
        slice: &Slice,
        start: &Start,
        asked: impl Fn(&Way) -> bool,
    ) -> Result<Vec<Cost>, ReadError> {
        let mut known = HashMap::new();
        let mut costs = Vec::new();
        for way in (0..w.ways.len()).filter(|way| asked(&w.ways[*way])) {
            costs.push(self.cost(w, way, slice, start, &mut known).await?);
        }
        costs.sort_by_key(|c| c.all);
        Ok(costs)
    }

    /// What the ways of `w` cost in `whole`, the least first (`Walk::rest`). The rows of the kinds over all months open
    /// files in each part of `events`, so they are asked only where they can change the order.
    pub(super) async fn rest(
        &mut self,
        w: &mut Walk<'_>,
        whole: &Slice,
        start: &Start,
    ) -> Result<(), ReadError> {
        w.rest = self
            .costs(w, whole, start, |way| !way.is_of_months())
            .await?;
        let least = w.rest.iter().map(|c| c.all).min().unwrap_or(0);
        let needs_kin = |c: &Cost| c.read < least && w.ways[c.way].path.needs_kin();
        if w.ways.len() > 1 && w.rest.iter().any(needs_kin) {
            w.kin = self.kin(w.f, whole).await?;
            for cost in &mut w.rest {
                let of = w.ways[cost.way].path.follow(cost.events, w.kin);
                cost.all = cost.read.saturating_add(of);
            }
        }
        w.rest.sort_by_key(|c| c.all);
        Ok(())
    }

    /// The same of one way. `known`: the estimates of the statements so far, since the ways share their tables.
    pub(super) async fn cost(
        &mut self,
        w: &Walk<'_>,
        way: usize,
        slice: &Slice,
        start: &Start,
        known: &mut HashMap<String, Option<Estimate>>,
    ) -> Result<Cost, ReadError> {
        let of = &w.ways[way];
        self.plan = of.path.main.plan();
        let mut estimates = Vec::new();
        for sql in of.source.reads(slice, start) {
            let estimate = match known.get(&sql) {
                Some(estimate) => *estimate,
                None => self.estimate_of(&sql, w.f).await?,
            };
            known.insert(sql, estimate);
            estimates.push(estimate);
        }
        Ok(Cost::of(way, of, &estimates, w.kin))
    }

    /// What the sets alone of `way` cost in `slice`, with their weight (`Path::read`).
    async fn sets(
        &mut self,
        w: &Walk<'_>,
        way: usize,
        slice: &Slice,
        start: &Start,
        known: &mut HashMap<String, Option<Estimate>>,
    ) -> Result<u64, ReadError> {
        // no row of the main table
        let mut rows = vec![0];
        for sql in w.ways[way].source.reads(slice, start).into_iter().skip(1) {
            let estimate = self.estimate_of(&sql, w.f).await?;
            rows.push(estimate.map_or(u64::MAX, |e| e.rows));
            known.insert(sql, estimate);
        }
        Ok(Path::read(&rows))
    }

    /// The longest slice from the top of `slice` that costs little more than `first`, the cost of `slice`, and that cost: at
    /// most twice as much, or no more rows over it than the files are worth that the next slice opens again. A slice of
    /// `sightings` reads a granule at least in each part of its months, and all key values of its sets, however short it is:
    /// with short ones a list with few events reads them again and again. Only where the sets are most of the cost is a
    /// month asked that the walk has not reached.
    pub(super) async fn longest(
        &mut self,
        w: &Walk<'_>,
        slicer: &Slicer,
        start: &Start,
        slice: Slice,
        first: Cost,
    ) -> Result<(Slice, Cost), ReadError> {
        let way = &w.ways[first.way];
        let mut longest = (slice, first);
        while way.is_of_months() {
            let Some(longer) = slicer.longer(&longest.0, first.is_of_sets()) else {
                break;
            };
            // The sets first: they are cut by no month, so their estimates open few files. Where they alone cost too much,
            // no part of a longer range is opened.
            let mut known = HashMap::new();
            let sets = self.sets(w, first.way, &longer, start, &mut known).await?;
            if !(Cost { all: sets, ..first }).is_little_over(first) {
                break;
            }
            let cost = self.cost(w, first.way, &longer, start, &mut known).await?;
            let fits = |rows| slicer.takes_rest(rows) && self.has_room(rows);
            if !cost.is_little_over(first) || !cost.rows.is_some_and(fits) || way.is_large(cost) {
                break;
            }
            longest = (longer, cost);
        }
        Ok(longest)
    }

    /// The rows of `events` of the kinds of `f`, and of its authors, in `whole`.
    pub(super) async fn kin(&mut self, f: &Filter, whole: &Slice) -> Result<u64, ReadError> {
        if f.kinds.is_empty() {
            return Ok(u64::MAX);
        }
        let of = Rows::of(Table::Events, f, &self.relay);
        let range = between(whole.from, whole.to);
        let sql = format!("SELECT DISTINCT created_at {}{range}", of.from);
        Ok(self.estimated(&sql, f).await?.unwrap_or(u64::MAX))
    }

    /// Counts the events of the ways that open a body or the sightings of each of their events, where they are in few
    /// rows: an estimate counts whole granules, and each event costs one of another table. The way with the fewest rows
    /// goes first, and all of it takes at most half of what the best way costs so far.
    pub(super) async fn count_events(
        &mut self,
        w: &mut Walk<'_>,
        whole: &Slice,
        start: &Start,
    ) -> Result<(), ReadError> {
        if w.ways.len() < 2 {
            return Ok(());
        }
        let mut least = w.rest[0].all;
        let mut left = FEW.min(self.budget.max_rows_to_read / 16);
        w.rest.sort_by_key(|c| c.rows.unwrap_or(u64::MAX));
        for cost in &mut w.rest {
            let way = &mut w.ways[cost.way];
            if way.path.holds_all() {
                continue;
            }
            left = left.min(least / 2);
            let Some(rows) = cost.rows.filter(|rows| *rows <= left) else {
                break;
            };
            if way.source.is_lazy() && rows > cost.parts.saturating_mul(ENDS) {
                continue;
            }
            left -= rows;
            self.spent += rows;
            self.plan = way.path.main.plan();
            let (id, from) = (way.source.main.id, way.source.rows(whole, start));
            let sql = format!("SELECT uniqExact(created_at, {id}) {from}");
            let events: Vec<u64> = self.fetch(&sql, w.f).await?;
            way.events = events.iter().sum();
            cost.all = cost.read.saturating_add(way.path.follow(way.events, w.kin));
            least = least.min(cost.all);
        }
        w.rest.sort_by_key(|c| c.all);
        Ok(())
    }
}

/// The rows of a statement; `None` when the engine refused to estimate a part of it.
pub(super) fn sum(rows: &[Option<u64>]) -> Option<u64> {
    rows.iter()
        .try_fold(0u64, |sum, rows| Some(sum.saturating_add((*rows)?)))
}
