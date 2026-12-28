//! Whether a number over the tags of a kind can be made here (docs/spec/statistics.md#not-known). An event stored at
//! `meta` names nobody, and one of a kind at `skip` never came, so a count over them would say 0 of what is not known. A
//! document gives `null` and the word for it, and a signed event has no tag.

use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::Arc;

use bigbrotr_core::doc::MissingWord;
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::{Kind, Level};
use serde::Deserialize;

use crate::config_log::policy;
use crate::pg::rows::job::{Raise, Raises};

/// The kinds of a request (NIP-09, NIP-62), whose targets `deletion` holds.
const REQUESTS: [u16; 2] = [5, 62];

const DELETION: &str = "deletion";

const DAY_MS: i64 = 86_400_000;

/// Where a number over tags comes from.
#[derive(Clone, Copy, Debug)]
pub enum Of<'a> {
    /// The events, as they stand.
    Events,
    /// The events as they stood at this time, in Unix milliseconds: a table that a job counts anew each day.
    EventsAt(i64),
    /// A table that a job made of them, as it stands. It has the tags of a raised event only from its next rebuild on
    /// (docs/spec/statistics.md#level-raise).
    Table(&'a str),
    /// The table as it stood at this time, in Unix milliseconds: a run of the ranking keeps what it read.
    TableAt(&'a str, i64),
}

/// What wrote rows into the record, and at which level: the periods of `config_log`, from one start of collect to the
/// next, the imports, and the prunes. A raise from `meta` leaves the stored rows of the kind with no tags
/// (docs/spec/config.md#change-level), so the level of today does not say that the record has them.
pub struct Periods {
    /// The oldest first.
    spans: Vec<Span>,
    writers: Vec<Writer>,
    raises: Raises,
    /// When the last removal of an import ended, or its last step so far, in Unix milliseconds; 0: none was removed.
    import_removed: i64,
}

/// The events that a filter can find by their time, in Unix milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct Time {
    /// The least `created_at`.
    pub created: i64,
    /// The first and the last arrival.
    pub arrived: (i64, i64),
}

impl Time {
    /// Whether such an event can have arrived from `from` to `to`. An event comes after it is created, but the clock of
    /// its author can be a day ahead (docs/spec/data.md#current-state, the future rule).
    fn meets(&self, from: i64, to: i64) -> bool {
        self.created <= to.saturating_add(DAY_MS) && from <= self.arrived.1 && self.arrived.0 <= to
    }
}

/// The time from one start of collect to the next, in Unix milliseconds.
struct Span {
    from: i64,
    to: i64,
    levels: Levels,
}

/// The runs of `KindPolicy::runs`. `None`: a text that this build does not read.
type Levels = Option<Arc<[(RangeInclusive<u16>, Level)]>>;

impl Span {
    fn level(&self, kind: u16) -> Option<Level> {
        let runs = self.levels.as_ref()?;
        let at = runs.partition_point(|(run, _)| *run.end() < kind);
        runs.get(at).map(|(_, level)| *level)
    }

    /// Whether it can have left an event of `kind` with no tags.
    fn is_bare(&self, kind: u16) -> bool {
        self.level(kind).is_none_or(|level| level == Level::Meta)
    }
}

/// An import or a prune that left events with no tags.
struct Writer {
    meta: Kinds,
    /// Its start, in Unix milliseconds.
    from: i64,
    end: End,
}

/// The kinds that a writer left at `meta`. `None`: every one, for that is not known.
type Kinds = Option<Vec<u16>>;

impl Writer {
    fn names(&self, kind: u16) -> bool {
        self.meta.as_ref().is_none_or(|kinds| kinds.contains(&kind))
    }
}

/// The time after which the writer wrote no more, in Unix milliseconds.
enum End {
    /// The end of an import is in its job row.
    Import(u16),
    /// A prune. A number that a table had before it stays true.
    Prune(i64),
    /// The removal of an import that left events of other sources at `meta`.
    Removal(i64),
    /// Every event has its tags, and `deletion` lacks some until its next rebuild.
    Rebuild,
}

/// A list of kinds as `imports` and `prune_log` name them: a null says that they are not known.
type Named = Vec<Option<u16>>;

/// The `arg` of a prune (docs/spec/data.md#small-record).
#[derive(Default, Deserialize)]
struct Pruned {
    meta: Option<Named>,
    unread: Option<Named>,
    kinds: Option<Named>,
    to: Option<String>,
    marked: Option<bool>,
}

/// A row of `Periods::SQL`: what it is, its text, its number, and the times, in Unix milliseconds, of its last change and
/// of its start.
pub type PeriodRow = (String, String, u64, u64, u64);

/// Those of `named`; every one with a null in it.
fn at_meta(named: Named) -> Kinds {
    named.into_iter().collect()
}

fn millis(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

/// The periods of the starts `starts` with their levels. The levels of a hundred starts are mostly the same, so each text
/// is read once.
fn spans(mut starts: Vec<(u64, String)>) -> Vec<Span> {
    starts.sort();
    let ends = starts.iter().skip(1).map(|(ms, _)| millis(*ms));
    let ends: Vec<i64> = ends.chain([i64::MAX]).collect();
    let mut read: HashMap<String, Levels> = HashMap::new();
    let starts = starts.into_iter().zip(ends);
    let spans = starts.map(|((from, text), to)| {
        let levels = read.entry(text).or_insert_with_key(|text| {
            let policy = policy(text)?;
            Some(policy.runs().collect())
        });
        Span {
            from: millis(from),
            to,
            levels: levels.clone(),
        }
    });
    spans.collect()
}

impl Periods {
    /// The rows of the writers as they stand: three plain reads, because a rule in SQL costs its plan at each request.
    pub const SQL: &'static str = "\
        SELECT 'config', levels, 0, 0, toUInt64(toUnixTimestamp64Milli(at)) FROM bigbrotr.config_log \
        UNION ALL SELECT 'run', toJSONString(meta_kinds), toUInt64(id), 0, toUInt64(toUnixTimestamp64Milli(started)) \
        FROM bigbrotr.imports FINAL \
        UNION ALL SELECT concat(toString(what), ' ', toString(state)), arg, id, toUInt64(toUnixTimestamp64Milli(updated)), \
        toUInt64(toUnixTimestamp64Milli(at)) FROM bigbrotr.prune_log FINAL WHERE what IN ('import', 'level')";

    /// The periods of `rows`, those of `SQL`, before the raises (`undecided`, `raised`). The kinds at `meta` of an import
    /// are in its `imports` row (docs/spec/data.md#import-meta-kinds); those that the imports removed by a prune left are
    /// in the last `prune_log` row that names them, and a prune to `meta` names its kinds. The prune of the marked events
    /// is none of them: it took the tags of events that their authors deleted or let expire, and the counts are those of
    /// the others.
    pub fn of(rows: Vec<PeriodRow>) -> Periods {
        let (mut starts, mut writers) = (Vec::new(), Vec::new());
        let mut left: Option<(u64, Writer)> = None;
        let mut import_removed = 0;
        for (source, text, n, updated, from) in rows {
            let is_done = source.ends_with(" done");
            let start = millis(from);
            match source.split(' ').next().unwrap_or_default() {
                "config" => starts.push((from, text)),
                "run" => writers.push(Writer {
                    meta: at_meta(serde_json::from_str(&text).unwrap_or(vec![None])),
                    from: start,
                    end: End::Import(u16::try_from(n).unwrap_or(0)),
                }),
                "import" => {
                    import_removed = import_removed.max(millis(updated));
                    let arg: Pruned = serde_json::from_str(&text).unwrap_or_default();
                    writers.push(Writer {
                        meta: at_meta(arg.unread.unwrap_or_default()),
                        from: start,
                        end: End::Rebuild,
                    });
                    let is_last = left.as_ref().is_none_or(|(id, _)| *id < n);
                    if is_last && (is_done || arg.meta.is_some()) {
                        let meta = at_meta(arg.meta.unwrap_or(vec![None]));
                        let end = End::Removal(millis(updated));
                        let from = start;
                        left = Some((n, Writer { meta, from, end }));
                    }
                }
                _ => {
                    let arg: Pruned = serde_json::from_str(&text).unwrap_or_default();
                    if arg.to.as_deref() == Some("meta") && arg.marked.is_none() {
                        writers.push(Writer {
                            meta: at_meta(arg.kinds.unwrap_or(vec![None])),
                            from: start,
                            end: End::Prune(if is_done { millis(updated) } else { i64::MAX }),
                        });
                    }
                }
            }
        }
        writers.extend(left.map(|(_, writer)| writer));
        writers.retain(|writer| writer.meta.as_ref().is_none_or(|kinds| !kinds.is_empty()));
        Periods {
            spans: spans(starts),
            writers,
            raises: Raises::default(),
            import_removed,
        }
    }

    /// The import runs that left events with no tags. `None`: nothing did, and so there is nothing to ask of the raises,
    /// which decide else (`raised`).
    pub fn undecided(&self) -> Option<Vec<u16>> {
        let has_bare = |span: &Span| {
            let mut runs = span.levels.iter().flat_map(|runs| runs.iter());
            span.levels.is_none() || runs.any(|(_, level)| *level == Level::Meta)
        };
        let is_open = !self.writers.is_empty() || self.spans.iter().any(has_bare);
        let runs = self.writers.iter().filter_map(|writer| match writer.end {
            End::Import(run) => Some(run),
            End::Prune(_) | End::Removal(_) | End::Rebuild => None,
        });
        is_open.then(|| runs.collect())
    }

    /// The same periods with the raises that brought tags back since.
    pub fn raised(self, raises: Raises) -> Periods {
        Periods { raises, ..self }
    }

    /// Whether a number over the tags of `kind` is known: this installation stores the kind with its tags, by `now`, and
    /// so did every period, or a raise brought them back. Else the word.
    pub fn known(&self, now: &KindPolicy, kind: u16, of: Of<'_>) -> Result<(), MissingWord> {
        keeps_tags(now, kind)?;
        match self.lacks(kind, of) {
            true => Err(MissingWord::NotMeasured),
            false => Ok(()),
        }
    }

    /// Whether the record can lack the tags of an event of a kind that a filter over `time` can find: the kind is
    /// stored at `meta` now, by `now`, or a period of that time left it so. One look at the periods answers for every
    /// kind.
    pub fn bare<'a>(&'a self, now: &'a KindPolicy, time: Time) -> impl Fn(u16) -> bool + 'a {
        // of the periods with the same levels the last one ended last
        let mut spans: Vec<&Span> = Vec::new();
        for span in self.spans.iter().rev() {
            let is_new = spans.iter().all(|later| later.levels != span.levels);
            spans.extend(Some(span).filter(|_| is_new && time.meets(span.from, span.to)));
        }
        let of_time = |writer: &&Writer| match writer.end {
            End::Import(run) => time.meets(writer.from, self.end_of(run)),
            // it took the tags of events that had arrived at any time before
            End::Prune(end) | End::Removal(end) => time.meets(i64::MIN, end),
            End::Rebuild => false,
        };
        let writers: Vec<&Writer> = self.writers.iter().filter(of_time).collect();
        let is_now = (self.spans.last()).is_none_or(|last| last.from <= time.arrived.1);
        move |kind| {
            let is_meta = is_now && now.level(Kind(kind)) == Level::Meta;
            let (spans, writers) = (spans.iter().copied(), writers.iter().copied());
            is_meta || self.left(spans, writers, kind, Of::Events)
        }
    }

    /// `known`, of the numbers that `table` has of the insert day `day`. A day has the events that came on it, so the
    /// levels of that day decide and not those of today: with the kind at `skip` at any time of it, some never came.
    pub fn known_on(
        &self,
        now: &KindPolicy,
        kind: u16,
        day: u16,
        table: &str,
    ) -> Result<(), MissingWord> {
        let from = i64::from(day) * DAY_MS;
        let to = from + DAY_MS;
        let of_day: Vec<&Span> = self
            .spans
            .iter()
            .filter(|s| s.from < to && from < s.to)
            .collect();
        // Before the first start of collect the events came by imports, which follow the file.
        let is_skipped = match of_day.is_empty() {
            true => now.level(Kind(kind)) == Level::Skip,
            false => of_day.iter().any(|s| s.level(kind) == Some(Level::Skip)),
        };
        if is_skipped {
            return Err(MissingWord::NotCollected);
        }
        let raise = self.raise(kind, Of::Table(table));
        let is_over = |end: i64| raise.is_some_and(|raise| raise.started > end);
        let rebuilt = self
            .raises
            .rebuilt
            .get(table)
            .map_or(0, |rebuild| rebuild.ended);
        let lacks = of_day
            .iter()
            .any(|span| span.is_bare(kind) && !is_over(span.to))
            || self.writers.iter().any(|writer| {
                let touches = match writer.end {
                    End::Import(run) => {
                        let end = self.end_of(run);
                        writer.from < to && from <= end && !is_over(end)
                    }
                    End::Prune(end) => {
                        from <= end && (writer.from < to || writer.from < rebuilt) && !is_over(end)
                    }
                    End::Removal(end) => from <= end && !is_over(end),
                    End::Rebuild => false,
                };
                touches && writer.names(kind)
            });
        match lacks {
            true => Err(MissingWord::NotMeasured),
            false => Ok(()),
        }
    }

    /// `known_on`, of what `table` says of the insert day `day` by the requests of `kind` that `deletion` had then,
    /// whatever day they came on: a period before it that left one with no tags counts too, until a rebuild after a
    /// refetch.
    pub fn known_by_requests(
        &self,
        now: &KindPolicy,
        kind: u16,
        day: u16,
        table: &str,
    ) -> Result<(), MissingWord> {
        self.known_on(now, kind, day, table)?;
        let to = (i64::from(day) + 1) * DAY_MS;
        let spans = self.spans.iter().filter(|span| span.from < to);
        let writers = self.writers.iter().filter(|writer| writer.from < to);
        match self.left(spans, writers, kind, Of::TableAt(DELETION, to)) {
            true => Err(MissingWord::NotMeasured),
            false => Ok(()),
        }
    }

    /// The time, in Unix milliseconds, before which a count of the requests can lack tags that `deletion` has now, or can
    /// have the requests of an import that was removed: the start of its last rebuild where a writer left a request with
    /// none, or the end of the removal; 0: every count stands.
    pub fn requests_from(&self) -> i64 {
        let was_left_out = REQUESTS.iter().any(|kind| self.names(*kind));
        let rebuilt = self.raises.rebuilt.get(DELETION).filter(|_| was_left_out);
        rebuilt
            .map_or(0, |rebuild| rebuild.started)
            .max(self.import_removed)
    }

    /// Whether a period can have left an event of `kind` with no tags, also when a raise brought them back.
    fn names(&self, kind: u16) -> bool {
        self.spans.iter().any(|span| span.is_bare(kind))
            || self.writers.iter().any(|writer| writer.names(kind))
    }

    /// The end of an import run; one that runs or has stopped has none yet.
    fn end_of(&self, run: u16) -> i64 {
        self.raises.ended.get(&run).copied().unwrap_or(i64::MAX)
    }

    /// The refetch that brought the tags of `kind` back, when `of` has them.
    fn raise(&self, kind: u16, of: Of<'_>) -> Option<Raise> {
        let raise = self.raises.served.get(&kind).copied()?;
        let (table, at) = match of {
            Of::Events => return Some(raise),
            Of::EventsAt(at) => return Some(raise).filter(|raise| raise.ended <= at),
            Of::Table(table) => (table, i64::MAX),
            Of::TableAt(table, at) => (table, at),
        };
        let rebuild = self.raises.rebuilt.get(table)?;
        (rebuild.started > raise.ended && rebuild.ended <= at).then_some(raise)
    }

    /// Whether `of` can lack the tags of an event of `kind`, as at levels that this build does not read: no raise that
    /// is served started after the end of each period that left such an event.
    fn lacks(&self, kind: u16, of: Of<'_>) -> bool {
        self.left(&self.spans, &self.writers, kind, of)
    }

    fn left<'a>(
        &self,
        spans: impl IntoIterator<Item = &'a Span>,
        writers: impl IntoIterator<Item = &'a Writer>,
        kind: u16,
        of: Of<'_>,
    ) -> bool {
        let raise = self.raise(kind, of);
        let is_over = |end: i64| raise.is_some_and(|raise| raise.started > end);
        let is_of_deletion = matches!(of, Of::Table(DELETION) | Of::TableAt(DELETION, _));
        let is_done = |writer: &Writer| match writer.end {
            End::Prune(end) | End::Removal(end) => is_over(end),
            End::Import(run) => is_over(self.end_of(run)),
            End::Rebuild => !is_of_deletion || !self.raises.open.contains(DELETION),
        };
        let mut spans = spans.into_iter();
        let mut writers = writers.into_iter();
        spans.any(|span| span.is_bare(kind) && !is_over(span.to))
            || writers.any(|writer| writer.names(kind) && !is_done(writer))
    }
}

/// Whether this installation stores the events of `kind` with their tags, by `now`; else the word.
pub fn keeps_tags(now: &KindPolicy, kind: u16) -> Result<(), MissingWord> {
    match now.level(Kind(kind)) {
        Level::Lean | Level::Full => Ok(()),
        Level::Meta => Err(MissingWord::NotMeasured),
        Level::Skip => Err(MissingWord::NotCollected),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::policy::Selector;

    use super::*;

    const D: u16 = 20_000;
    const COUNTS: &str = "author_counts";

    /// The hour `h` of the insert day `D + day`, in Unix milliseconds.
    fn at(day: i64, h: i64) -> i64 {
        (i64::from(D) + day) * DAY_MS + h * 3_600_000
    }

    fn row(source: &str, text: &str, n: u64, updated: i64, from: i64) -> PeriodRow {
        let ms = |ms: i64| u64::try_from(ms).unwrap();
        (source.to_owned(), text.to_owned(), n, ms(updated), ms(from))
    }

    fn start(levels: &str, from: i64) -> PeriodRow {
        row("config", levels, 0, 0, from)
    }

    fn at_level(level: Level) -> KindPolicy {
        KindPolicy::new(&[(Selector::Kind(Kind(7)), level)], Level::Full).unwrap()
    }

    fn raise(started: i64, ended: i64) -> Raise {
        Raise { started, ended }
    }

    /// A refetch of kind 7 in the hour 1 to 2 of the day `D + 5`, and the rebuilds of `tables` in the hour 3 to 4.
    fn raised(tables: &[&str]) -> Raises {
        let rebuilt = tables
            .iter()
            .map(|table| ((*table).to_owned(), raise(at(5, 3), at(5, 4))));
        Raises {
            served: [(7, raise(at(5, 1), at(5, 2)))].into(),
            ended: [(1, at(4, 0))].into(),
            rebuilt: rebuilt.collect(),
            ..Raises::default()
        }
    }

    const FULL: &str = r#"{"default":"full"}"#;
    const META: &str = r#"{"default":"full","7":"meta"}"#;
    const SKIP: &str = r#"{"default":"full","7":"skip"}"#;

    // periods::known_by_level. Property: a number over the tags of kind 7 in the whole record is known when the kind is
    // stored with its tags now and no period, import or prune left it at `meta`; with one of these it is known again
    // from a refetch that started after its end, for the events at once, for a table from its rebuild on, and for a
    // number that was read from the table before that rebuild never. A time at `skip` before leaves it known. The other
    // kinds stay known. Source of truth: docs/spec/statistics.md#not-known, the table and "A number over the whole
    // record".
    #[test]
    fn known_by_level() {
        use MissingWord::{NotCollected, NotMeasured};
        let known = |rows: &[PeriodRow], now: Level, raises: Option<Raises>, of: Of<'_>| {
            let periods = Periods::of(rows.to_vec()).raised(raises.unwrap_or_default());
            assert_eq!(periods.known(&at_level(now), 1984, of), Ok(()));
            periods.known(&at_level(now), 7, of)
        };
        let table = Of::Table(COUNTS);
        let always = [start(FULL, at(0, 0))];
        for (now, want) in [
            (Level::Full, Ok(())),
            (Level::Lean, Ok(())),
            (Level::Meta, Err(NotMeasured)),
            (Level::Skip, Err(NotCollected)),
        ] {
            assert_eq!(known(&always, now, None, table), want, "{now:?}");
        }
        assert_eq!(known(&[], Level::Full, None, table), Ok(()));
        let skipped = [start(SKIP, at(0, 0)), start(FULL, at(2, 0))];
        assert_eq!(known(&skipped, Level::Full, None, table), Ok(()));

        let import = row("run", "[7]", 1, 0, at(3, 0));
        let of_every_kind = row("run", "[null]", 1, 0, at(3, 0));
        let prune = row(
            "level done",
            r#"{"kinds":[7],"to":"meta"}"#,
            2,
            at(3, 1),
            at(3, 0),
        );
        for left in [
            vec![start(META, at(0, 0)), start(FULL, at(2, 0))],
            vec![always[0].clone(), import],
            vec![always[0].clone(), prune],
        ] {
            let of = |raises, of| known(&left, Level::Full, raises, of);
            assert_eq!(of(None, table), Err(NotMeasured), "{left:?}");
            // the refetch has ended, and the table has its tags only from its rebuild on
            assert_eq!(of(Some(raised(&[])), Of::Events), Ok(()), "{left:?}");
            assert_eq!(of(Some(raised(&[])), table), Err(NotMeasured), "{left:?}");
            assert_eq!(of(Some(raised(&["cited_day"])), table), Err(NotMeasured));
            assert_eq!(of(Some(raised(&[COUNTS])), table), Ok(()), "{left:?}");
            for (read, want) in [(at(5, 4) - 1, Err(NotMeasured)), (at(5, 4), Ok(()))] {
                let read = Of::TableAt(COUNTS, read);
                assert_eq!(of(Some(raised(&[COUNTS])), read), want, "{left:?}");
            }
            for (read, want) in [(at(5, 2) - 1, Err(NotMeasured)), (at(5, 2), Ok(()))] {
                assert_eq!(of(Some(raised(&[])), Of::EventsAt(read)), want, "{left:?}");
            }
        }
        // a refetch that started before the last start with the kind at `meta` ended says nothing of what came after it
        let later = [start(META, at(0, 0)), start(FULL, at(5, 2))];
        assert_eq!(
            known(&later, Level::Full, Some(raised(&[COUNTS])), table),
            Err(NotMeasured)
        );
        // an import of kinds that are not known stands for every one, and so does a start whose levels cannot be read
        let unread = start("a text of a later build", at(0, 0));
        for left in [vec![of_every_kind], vec![unread, start(FULL, at(2, 0))]] {
            let every = Periods::of(left);
            for kind in [7, 1984] {
                let known = every.known(&at_level(Level::Full), kind, table);
                assert_eq!(known, Err(NotMeasured), "{kind}");
            }
        }
    }

    // periods::known_by_requests_of_a_day. Property: what a table says of an insert day by the requests that `deletion`
    // had then is not known on the day at `meta` and on each day after it, until a refetch and a rebuild of `deletion`
    // that ended before the end of the day; no day before it counts, and the days with the kind at `skip` say that. A
    // prune to `meta` counts in the same way. Source of truth: docs/spec/statistics.md#not-known, "A number of one
    // insert day".
    #[test]
    fn known_by_requests_of_a_day() {
        use MissingWord::{NotCollected, NotMeasured};
        let rows = vec![
            start(FULL, at(0, 6)),
            start(META, at(1, 12)),
            start(FULL, at(2, 12)),
            start(SKIP, at(4, 0)),
            start(FULL, at(4, 1)),
        ];
        let days = |periods: &Periods, now: Level| {
            let of = |day| periods.known_by_requests(&at_level(now), 7, day, "removals");
            (D..D + 7).map(of).collect::<Vec<_>>()
        };
        let mut want = [
            Ok(()),
            Err(NotMeasured),
            Err(NotMeasured),
            Err(NotMeasured),
            Err(NotCollected),
            Err(NotMeasured),
            Err(NotMeasured),
        ];
        let periods = Periods::of(rows.clone());
        for now in [Level::Full, Level::Meta, Level::Skip] {
            assert_eq!(days(&periods, now), want, "{now:?}");
        }
        // the refetch and the rebuild of the day `D + 5`: the removals of the days before it were classed without them
        let back = Periods::of(rows).raised(raised(&[DELETION]));
        want[5..].fill(Ok(()));
        assert_eq!(days(&back, Level::Full), want);

        let prune = row(
            "level done",
            r#"{"kinds":[7],"to":"meta"}"#,
            2,
            at(3, 2),
            at(3, 1),
        );
        let pruned = Periods::of(vec![start(FULL, at(0, 0)), prune]);
        let known = days(&pruned, Level::Full)
            .into_iter()
            .map(|day| day.is_ok());
        assert_eq!(
            known.collect::<Vec<bool>>(),
            [true, true, true, false, false, false, false]
        );
    }

    // periods::known_on_a_day. Property: a number that `cited_day` has of one insert day follows the levels of that day:
    // the kind at `skip` or `meta` at any time of it, the first and the last second too, makes it not known, whatever the
    // level is now, and a day with the kind at `full` stays known when it is at `skip` now. An import counts for the days
    // from its start to its end; a prune to `meta` for the days before its end, only once the table was built again after
    // it. Without a start of collect the level of today decides. Source of truth: docs/spec/statistics.md#not-known, "A
    // number of one insert day".
    #[test]
    fn known_on_a_day() {
        use MissingWord::{NotCollected, NotMeasured};
        let rows = vec![
            start(FULL, at(0, 6)),
            start(META, at(2, 0)),
            start(FULL, at(3, 0)),
            start(SKIP, at(4, 23)),
            start(FULL, at(6, 1)),
        ];
        let days = |periods: &Periods, now: Level| {
            let of = |day| periods.known_on(&at_level(now), 7, day, "cited_day");
            (D..D + 8).map(of).collect::<Vec<_>>()
        };
        let of_levels = [
            Ok(()),
            Ok(()),
            Err(NotMeasured),
            Ok(()),
            Err(NotCollected),
            Err(NotCollected),
            Err(NotCollected),
            Ok(()),
        ];
        let periods = Periods::of(rows.clone());
        for now in [Level::Full, Level::Meta, Level::Skip] {
            assert_eq!(days(&periods, now), of_levels, "{now:?}");
        }
        // a refetch and a rebuild bring the day at `meta` back, and nothing brings what never came
        let back = Periods::of(rows).raised(raised(&["cited_day"]));
        let mut want = of_levels;
        want[2] = Ok(());
        assert_eq!(days(&back, Level::Full), want);

        let always = start(FULL, at(0, 0));
        let import = row("run", "[7]", 1, 0, at(3, 12));
        let ends = |day| Raises {
            ended: [(1, at(day, 1))].into(),
            ..Raises::default()
        };
        let known = |periods: &Periods| {
            let days = days(periods, Level::Full).into_iter();
            days.map(|day| day.is_ok()).collect::<Vec<bool>>()
        };
        let imported = Periods::of(vec![always.clone(), import.clone()]);
        assert_eq!(
            known(&imported),
            [true, true, true, false, false, false, false, false]
        );
        let imported = Periods::of(vec![always.clone(), import]).raised(ends(5));
        assert_eq!(
            known(&imported),
            [true, true, true, false, false, false, true, true]
        );

        let prune = row(
            "level done",
            r#"{"kinds":[7],"to":"meta"}"#,
            2,
            at(3, 2),
            at(3, 1),
        );
        let rebuilt = |ended| Raises {
            rebuilt: [("cited_day".to_owned(), raise(ended - 1, ended))].into(),
            ..Raises::default()
        };
        let pruned = Periods::of(vec![always.clone(), prune.clone()]).raised(rebuilt(at(3, 0)));
        assert_eq!(
            known(&pruned),
            [true, true, true, false, true, true, true, true]
        );
        let pruned = Periods::of(vec![always, prune]).raised(rebuilt(at(4, 0)));
        assert_eq!(
            known(&pruned),
            [false, false, false, false, true, true, true, true]
        );

        let none = Periods::of(Vec::new());
        for (now, want) in [(Level::Full, Ok(())), (Level::Skip, Err(NotCollected))] {
            assert_eq!(days(&none, now), vec![want; 8], "{now:?}");
        }
    }

    // periods::bare_in_a_time. Property: a filter over a time looks at the periods in which an event of it can have
    // arrived. With kind 7 at `meta` on the days 2 to 4, an event created before the end of the period, or up to a day
    // after it, can lack its tags, a later one not; of a window of arrivals the days in it decide, also when the kind
    // is at `meta` now. A prune took them from what had arrived before its end, an import from what came with it. Each
    // kind has its own answer, and one that no number of this program reads has it too. Source of truth:
    // docs/spec/statistics.md#not-known, "A filter by a tag", and the hours written here.
    #[test]
    fn bare_in_a_time() {
        let of = |rows: Vec<PeriodRow>, now: Level, created: i64, arrived: (i64, i64)| {
            let periods = Periods::of(rows);
            let now = at_level(now);
            let is_bare = periods.bare(&now, Time { created, arrived });
            assert!(!is_bare(1984));
            is_bare(7)
        };
        let ever = (i64::MIN, i64::MAX);
        let levels = vec![
            start(FULL, at(0, 0)),
            start(META, at(2, 0)),
            start(FULL, at(4, 0)),
        ];
        for (created, want) in [(0, true), (at(5, 0), true), (at(5, 0) + 1, false)] {
            assert_eq!(of(levels.clone(), Level::Full, created, ever), want);
        }
        for (arrived, want) in [
            ((at(0, 0), at(2, 0) - 1), false),
            ((at(0, 0), at(2, 0)), true),
            ((at(4, 0) + 1, i64::MAX), false),
        ] {
            assert_eq!(of(levels.clone(), Level::Full, 0, arrived), want);
        }
        let now = vec![start(FULL, at(0, 0)), start(META, at(2, 0))];
        assert!(of(now.clone(), Level::Meta, at(9, 0), ever));
        assert!(!of(now, Level::Meta, 0, (at(0, 0), at(1, 0))));
        // the file says it before a start of collect does, and where only imports came
        assert!(of(vec![start(FULL, at(0, 0))], Level::Meta, 0, ever));
        assert!(of(Vec::new(), Level::Meta, 0, ever));
        assert!(!of(Vec::new(), Level::Full, 0, ever));

        let text = r#"{"kinds":[7],"to":"meta"}"#;
        let prune = vec![row("level done", text, 2, at(3, 1), at(3, 0))];
        assert!(of(prune.clone(), Level::Full, 0, (at(0, 0), at(1, 0))));
        assert!(!of(prune, Level::Full, at(4, 2), ever));
        let import = vec![row("run", "[7]", 1, 0, at(3, 0))];
        assert!(!of(import.clone(), Level::Full, 0, (at(0, 0), at(2, 0))));
        assert!(of(import, Level::Full, at(9, 0), ever));

        // the levels of every kind, an unread text, and a refetch
        let all = |levels: &str| Periods::of(vec![start(levels, at(0, 0)), start(FULL, at(2, 0))]);
        let time = Time {
            created: 0,
            arrived: ever,
        };
        let full = at_level(Level::Full);
        let periods = all(r#"{"default":"meta","30000-30099":"full"}"#);
        let is_bare = periods.bare(&full, time);
        let found = [0, 7, 29_999, 30_000, 30_099, 30_100, u16::MAX].map(is_bare);
        assert_eq!(found, [true, true, false, false, false, true, true]);
        assert!((0..=u16::MAX).all(all("a text of a later build").bare(&full, time)));
        assert!(!all(META).raised(raised(&[])).bare(&full, time)(7));
    }

    // Property: what the raises say is asked where a period, an import or a prune left an event with no tags, also of a
    // kind that is at `meta` or `skip` now, for a day before that can be known again; with it each import that did. A
    // record that always had its tags asks for nothing. Source of truth: the rows here.
    #[test]
    fn what_the_raises_decide() {
        let asked = |rows: Vec<PeriodRow>| Periods::of(rows).undecided();
        assert_eq!(asked(vec![start(FULL, at(0, 0))]), None);
        assert_eq!(asked(vec![start(META, at(0, 0))]), Some(Vec::new()));
        let import = row("run", "[1984]", 9, 0, at(1, 0));
        assert_eq!(asked(vec![start(FULL, at(0, 0)), import]), Some(vec![9]));

        // an import of day 3 left the kind at `meta`, a refetch and a rebuild followed, and the file lowers it on day 6
        let rows = vec![
            start(FULL, at(0, 0)),
            row("run", "[7]", 1, 0, at(3, 0)),
            start(META, at(6, 0)),
        ];
        let periods = Periods::of(rows).raised(raised(&["cited_day"]));
        let of = |day| periods.known_on(&at_level(Level::Meta), 7, D + day, "cited_day");
        assert_eq!(of(3), Ok(()));
        assert_eq!(of(6), Err(MissingWord::NotMeasured));
    }
}
