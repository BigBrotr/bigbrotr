//! Whether a number over the tags of a kind can be made here (docs/spec/statistics.md#not-known). An event stored at
//! `meta` names nobody, and one of a kind at `skip` never came, so a count over them would say 0 of what is not known. A
//! document gives `null` and the word for it, and a signed event has no tag.

use std::collections::HashMap;

use bigbrotr_core::doc::MissingWord;
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::{Kind, Level};
use serde::Deserialize;

use crate::config_log::policy;
use crate::pg::rows::job::{Raise, Raises};

/// The kinds whose tags a number reads: the notes, reposts, reactions, comments and zaps that cite an event, the requests
/// to delete and to vanish, the reports, and the follow, mute and relay lists.
const TAGGED: [u16; 12] = [1, 3, 5, 6, 7, 16, 62, 1111, 1984, 9735, 10_000, 10_002];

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

/// The time from one start of collect to the next, in Unix milliseconds.
struct Span {
    from: i64,
    to: i64,
    levels: Levels,
}

/// The level of each kind of `TAGGED`, in its order. `None`: a text that this build does not read.
type Levels = Option<[Level; TAGGED.len()]>;

impl Span {
    fn level(&self, kind: u16) -> Option<Level> {
        let at = TAGGED.iter().position(|k| *k == kind)?;
        self.levels.as_ref()?.get(at).copied()
    }

    /// Whether it can have left an event of `kind` with no tags.
    fn is_bare(&self, kind: u16) -> bool {
        self.level(kind).is_none_or(|level| level == Level::Meta)
    }
}

/// An import or a prune that left events with no tags.
struct Writer {
    /// The kinds that it left at `meta`: every one where that is not known.
    meta: Vec<u16>,
    /// Its start, in Unix milliseconds.
    from: i64,
    end: End,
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
fn at_meta(named: &Named) -> Vec<u16> {
    let is_named = |kind: &u16| named.iter().any(|n| n.is_none_or(|n| n == *kind));
    TAGGED.into_iter().filter(is_named).collect()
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
        let levels = *read.entry(text).or_insert_with_key(|text| {
            let policy = policy(text)?;
            Some(TAGGED.map(|kind| policy.level(Kind(kind))))
        });
        Span {
            from: millis(from),
            to,
            levels,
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
                    meta: at_meta(&serde_json::from_str(&text).unwrap_or(vec![None])),
                    from: start,
                    end: End::Import(u16::try_from(n).unwrap_or(0)),
                }),
                "import" => {
                    import_removed = import_removed.max(millis(updated));
                    let arg: Pruned = serde_json::from_str(&text).unwrap_or_default();
                    writers.push(Writer {
                        meta: at_meta(&arg.unread.unwrap_or_default()),
                        from: start,
                        end: End::Rebuild,
                    });
                    let is_last = left.as_ref().is_none_or(|(id, _)| *id < n);
                    if is_last && (is_done || arg.meta.is_some()) {
                        let meta = at_meta(&arg.meta.unwrap_or(vec![None]));
                        let end = End::Removal(millis(updated));
                        let from = start;
                        left = Some((n, Writer { meta, from, end }));
                    }
                }
                _ => {
                    let arg: Pruned = serde_json::from_str(&text).unwrap_or_default();
                    if arg.to.as_deref() == Some("meta") && arg.marked.is_none() {
                        writers.push(Writer {
                            meta: at_meta(&arg.kinds.unwrap_or(vec![None])),
                            from: start,
                            end: End::Prune(if is_done { millis(updated) } else { i64::MAX }),
                        });
                    }
                }
            }
        }
        writers.extend(left.map(|(_, writer)| writer));
        writers.retain(|writer| !writer.meta.is_empty());
        Periods {
            spans: spans(starts),
            writers,
            raises: Raises::default(),
            import_removed,
        }
    }

    /// The kinds that this installation stores with their tags now, by `now`, and of which a period can have left events
    /// with none; and the import runs that did. What the raises say of them decides (`raised`). `None`: nothing to ask.
    pub fn undecided(&self, now: &KindPolicy) -> Option<(Vec<u16>, Vec<u16>)> {
        let is_open = |kind: &u16| keeps_tags(now, *kind).is_ok() && self.names(*kind);
        let kinds: Vec<u16> = TAGGED.into_iter().filter(is_open).collect();
        let runs = self.writers.iter().filter_map(|writer| match writer.end {
            End::Import(run) => Some(run),
            End::Prune(_) | End::Removal(_) | End::Rebuild => None,
        });
        (!kinds.is_empty()).then(|| (kinds, runs.collect()))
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

    /// The same of the numbers that `table` has of the insert day `day`. A day has the events that came on it, so the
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
                        let end = self.raises.ended.get(&run).copied().unwrap_or(i64::MAX);
                        writer.from < to && from <= end && !is_over(end)
                    }
                    End::Prune(end) => {
                        from <= end && (writer.from < to || writer.from < rebuilt) && !is_over(end)
                    }
                    End::Removal(end) => from <= end && !is_over(end),
                    End::Rebuild => false,
                };
                touches && writer.meta.contains(&kind)
            });
        match lacks {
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
            || self
                .writers
                .iter()
                .any(|writer| writer.meta.contains(&kind))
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
        let raise = self.raise(kind, of);
        let is_over = |end: i64| raise.is_some_and(|raise| raise.started > end);
        let is_of_deletion = matches!(of, Of::Table(DELETION) | Of::TableAt(DELETION, _));
        self.spans
            .iter()
            .any(|span| span.is_bare(kind) && !is_over(span.to))
            || self.writers.iter().any(|writer| {
                let is_done = match writer.end {
                    End::Prune(end) | End::Removal(end) => is_over(end),
                    End::Import(run) => {
                        self.raises.ended.get(&run).is_some_and(|end| is_over(*end))
                    }
                    End::Rebuild => !is_of_deletion || !self.raises.open.contains(DELETION),
                };
                writer.meta.contains(&kind) && !is_done
            })
    }
}

/// Whether this installation stores the events of `kind` with their tags, by `now`; else the word.
fn keeps_tags(now: &KindPolicy, kind: u16) -> Result<(), MissingWord> {
    match now.level(Kind(kind)) {
        Level::Lean | Level::Full => Ok(()),
        Level::Meta => Err(MissingWord::NotMeasured),
        Level::Skip => Err(MissingWord::NotCollected),
    }
}
