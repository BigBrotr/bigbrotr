//! Why a read gives no answer, and the one problem document of each case (docs/spec/api.md#errors): the HTTP status
//! of the API and the exit code of the CLI (docs/spec/cli.md#exit-codes).

use std::fmt;

use bigbrotr_core::doc::{
    self, AvailableDays, FailedTable, FirstCount, ProblemDoc, ProblemField, ProblemType, RankOver,
    RankRun, RankSurface, Sought, thousands,
};
use bigbrotr_core::service::Service;
use bigbrotr_core::time::age;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{KindRuns, clock};
use bigbrotr_store::locator::Incomplete;
use bigbrotr_store::ops::APPLY;

use crate::Budget;
use crate::failed::wait_s;
use crate::status::roles::FIRST_TICK_MS;
use crate::status::{Unread, setup_gaps};

/// The refused fields that a problem names at most.
const REFUSED: usize = 20;

/// The choice `name` of a reader has a value that is not taken.
pub(crate) fn refused(name: &str, reason: &str) -> ReadError {
    invalid(vec![ProblemField::new(name, reason.to_owned())])
}

/// `400 invalid-filter` with the first of these fields and the number of the others.
pub fn invalid(mut errors: Vec<ProblemField>) -> ReadError {
    if let Some(more) = errors.len().checked_sub(REFUSED).filter(|n| *n > 0) {
        errors.truncate(REFUSED);
        errors.push(ProblemField::new("", format!("and {more} more")));
    }
    ReadError::InvalidFilter { errors }
}

/// The characters of the request that a `detail` echoes at most (docs/spec/api.md#errors).
const ECHO_CHARS: usize = 256;

/// Which limit of its budget ended a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooBroad {
    /// ClickHouse counted more rows for one read than the user may have.
    Rows,
    Time,
    /// Of one read.
    Memory,
}

impl fmt::Display for TooBroad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TooBroad::Rows => "ClickHouse counted more rows for one read than its row limit",
            TooBroad::Time => "the time of the request ended",
            TooBroad::Memory => {
                "one read, or its answer, took more memory than ClickHouse gives one query of this user"
            }
        })
    }
}

/// Why no search can answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoSearch {
    /// Search is off on this installation.
    Off,
    /// The query has no word.
    NoToken,
    /// The index holds none of the kinds of the filter; these it holds.
    Kinds(KindRuns),
}

/// How long a client waits for the first run of the ranking: maintain looks for one that is due every 5 min.
const RETRY_FIRST_RUN_S: u32 = 300;
/// The same when only the next insert day can give one (start value).
const RETRY_NEXT_CUT_S: u32 = 3_600;
/// How long a client waits while the text index is built: a build takes minutes to hours (docs/spec/api.md#search).
const RETRY_BUILDING_S: u32 = 60;
/// The wait that a read of an engine that does not answer gets (start value): a normal restart of the engine ends before it.
const RETRY_ENGINE_S: u32 = 60;

#[derive(Debug)]
pub enum ReadError {
    /// `400 invalid-filter`: a malformed request, with the refused fields as `filter::invalid` lists them.
    InvalidFilter { errors: Vec<ProblemField> },
    /// `422 cut-not-kept`: a well-formed request for the insert day `as_of`, at which this installation cannot answer.
    CutNotKept {
        /// `YYYY-MM-DD`.
        as_of: String,
        /// `None`: the question keeps only its last state.
        available: Option<AvailableDays>,
        /// The word of the question on the page "How it is counted".
        block: &'static str,
    },
    /// `422 arrival-not-kept`: a walk by arrival from a position before `from`, the first epoch number that it still
    /// has.
    ArrivalNotKept { from: u64 },
    /// `422 search-unavailable`.
    SearchUnavailable(NoSearch),
    /// `503 search-building`: maintain has built `progress` % of the text index, and a search can read the events from
    /// `from` on; `None`: none yet.
    SearchBuilding { progress: u8, from: Option<u64> },
    /// `400 cursor-filter-mismatch`: a cursor of another filter.
    CursorFilterMismatch,
    /// `422 query-too-broad`. `fix` names what to change: fields to add, fewer values of a field, a lower `limit`; or
    /// the same request again, where the time of a walk by arrival ended.
    QueryTooBroad {
        /// `None`: a scan, which has the limits of SQL in place of a budget (docs/spec/api.md#budget).
        budget: Option<Budget>,
        cause: TooBroad,
        fix: Vec<String>,
    },
    /// `503 index-incomplete`: a miss in a `locator` that can lack rows, or a list read through it then: the record may
    /// hold what the locator misses.
    IndexIncomplete(Incomplete),
    /// `404 not-found`, with every locator complete.
    NotFound { what: Sought },
    /// `404 not-found` of an event: the record has none, and those written before this second are not kept.
    NotKept { what: Sought, before: u64 },
    /// `404 not-found`: the key is no node of the graph of this run of the ranking.
    NotInTheGraph { run: u32 },
    /// `503 rank-unavailable`: seeds are set, and no run has converged yet: `last` is the newest, `over` the graph that
    /// needs more memory than it may have.
    RankUnavailable {
        last: Option<RankRun>,
        over: Option<RankOver>,
        /// With no counted day: when the first one is counted.
        first: Option<Box<FirstCount>>,
        /// The run that failed after `last`, or that waits for a table that did.
        failed: Option<Box<FailedTable>>,
    },
    /// `404 not-found`: the registry holds no relay of this URL.
    NoRelay { url: RelayUrl },
    /// `404 not-found`: the URL waits for its first check, and is a relay of the registry only after it.
    RelayWaits { url: RelayUrl },
    /// `503 no-status` or `500 status-row`: the `governor` row, which `writer` writes, gives no status.
    Status { why: Unread, writer: Service },
    /// `503 store-unavailable`: a view of the store gave a row outside its words, a bug of the view.
    Row { view: &'static str, detail: String },
    /// An engine did not answer (`503 store-unavailable`), refused the read (`503 store-refused`) or lacks a grant
    /// (`403 store-privilege`).
    Store(bigbrotr_store::Error),
}

impl ReadError {
    /// The document of the error, without `request_id`, which the HTTP adapter adds.
    pub fn problem(&self) -> ProblemDoc {
        match self {
            ReadError::InvalidFilter { errors } => {
                let fields: Vec<String> = errors.iter().map(field_text).collect();
                let names = errors.iter().map(|error| match error.field.as_str() {
                    "" => "the filter",
                    field => field,
                });
                let names: Vec<&str> = names.collect();
                ProblemDoc {
                    errors: errors.clone(),
                    ..ProblemDoc::new(
                        ProblemType::InvalidFilter,
                        "The filter is not valid".to_owned(),
                        fields.join("; "),
                        vec![format!("correct {}", names.join(", "))],
                    )
                }
            }
            ReadError::CutNotKept {
                as_of,
                available,
                block,
            } => {
                let ask = match available {
                    Some(days) => format!("ask with as_of {}, the newest day", days.to),
                    None => "ask with no as_of: the answer names its cut".to_owned(),
                };
                ProblemDoc::cut_not_kept(as_of.clone(), available.clone(), ask, block)
            }
            ReadError::ArrivalNotKept { from } => {
                let day = date(i32::try_from(from / 86_400_000).unwrap_or(i32::MAX));
                ProblemDoc::new(
                    ProblemType::ArrivalNotKept,
                    "The walk by arrival no longer goes back so far".to_owned(),
                    format!(
                        "sort=arrived_ms has the events that arrived since {day}, and what arrived between your position \
                         and that day is not on it any more; the record still holds these events"
                    ),
                    vec![
                        "bigbrotr export --to ./exports/all".to_owned(),
                        "then sort=arrived_ms with no cursor, and arrived_since = the time up to which that export is whole"
                            .to_owned(),
                    ],
                )
            }
            ReadError::SearchUnavailable(why) => {
                let (title, detail, fix) = match why {
                    NoSearch::Off => (
                        "Search is off on this installation",
                        "search is off on this installation".to_owned(),
                        "leave out search",
                    ),
                    NoSearch::NoToken => (
                        "The search has no word",
                        "the query gives no token: a token is a word of letters and digits, one Chinese or Japanese \
                         character, or one emoji"
                            .to_owned(),
                        "add a word to search",
                    ),
                    NoSearch::Kinds(kinds) => (
                        "Search does not read these kinds",
                        format!("the index of the search holds none of the kinds of the filter; it holds {kinds}"),
                        "ask for a kind that the index holds, or leave out search",
                    ),
                };
                ProblemDoc::new(
                    ProblemType::SearchUnavailable,
                    title.to_owned(),
                    detail,
                    vec![fix.to_owned()],
                )
            }
            ReadError::SearchBuilding { progress, from } => ProblemDoc {
                progress: Some(*progress),
                retry_after_s: Some(RETRY_BUILDING_S),
                ..ProblemDoc::new(
                    ProblemType::SearchBuilding,
                    "The text index is not built yet".to_owned(),
                    match from {
                        None => format!("{progress} % of the text index is built, and no month of it whole"),
                        Some(from) => format!(
                            "{progress} % of the text index is built, the newest months first: a search can read the events \
                             created from {from} on"
                        ),
                    },
                    from.map(|from| format!("ask with since={from} or later"))
                        .into_iter()
                        .chain(["ask again when bigbrotr status shows no text index build".to_owned()])
                        .collect(),
                )
            },
            ReadError::CursorFilterMismatch => ProblemDoc::new(
                ProblemType::CursorFilterMismatch,
                "The cursor belongs to another filter".to_owned(),
                "the cursor was made for a page of another filter, or of a state that is no longer kept".to_owned(),
                vec!["start again without a cursor".to_owned()],
            ),
            ReadError::QueryTooBroad {
                budget,
                cause,
                fix,
            } => {
                let limits = budget.map_or_else(
                    || {
                        "a scan has the limits of SQL: 600 s and the memory of one query in the profile bb_reader"
                            .to_owned()
                    },
                    |b| {
                        // a read that comes second has what the first one left
                        let time = b.max_time.as_millis().div_ceil(1_000);
                        match *cause == TooBroad::Time {
                            true => format!("a request has {time} s"),
                            false => {
                                let rows = thousands(b.max_rows_to_read);
                                format!("the budget is {rows} rows or {time} s")
                            }
                        }
                    },
                );
                ProblemDoc {
                    budget: budget.map(|b| doc::Budget {
                        max_rows_to_read: b.max_rows_to_read,
                        max_time_ms: u64::try_from(b.max_time.as_millis()).unwrap_or(u64::MAX),
                    }),
                    ..ProblemDoc::new(
                        ProblemType::QueryTooBroad,
                        "The filter needs more than one request budget".to_owned(),
                        format!("{cause}; {limits}"),
                        fix.clone(),
                    )
                }
            }
            ReadError::IndexIncomplete(Incomplete {
                progress: None, ..
            }) => ProblemDoc::index_incomplete(
                "No answer yet: it is being stored".to_owned(),
                "what you ask for is being stored now, and is found in a moment".to_owned(),
                vec!["ask again in a few seconds".to_owned()],
                None,
            ),
            ReadError::IndexIncomplete(Incomplete { locator, progress }) => {
                ProblemDoc::index_incomplete(
                    "No whole answer yet: an index is being rebuilt".to_owned(),
                    format!(
                        "the index {} is being rebuilt: an answer now could miss events that the record holds",
                        locator.as_str()
                    ),
                    // it grows with the record
                    vec![format!(
                        "ask again later: {} % is there now, and the whole index of a large record takes hours",
                        progress.unwrap_or(0)
                    )],
                    *progress,
                )
            }
            ReadError::NotFound {
                what: Sought::Ranking,
            } => ProblemDoc::not_found(
                Sought::Ranking,
                "No ranking".to_owned(),
                "no ranking: set [rank] seeds, for example your own key".to_owned(),
                // The steps of the setup gap, so every surface says the same ones.
                setup_gaps(true, true, true, false)
                    .into_iter()
                    .flat_map(|gap| gap.fix)
                    .collect(),
            ),
            ReadError::NotInTheGraph { run } => ProblemDoc::not_found(
                Sought::Author,
                "Not in the graph".to_owned(),
                format!("not in the graph of run {run}, which has no follow of the key and none that names it"),
                Vec::new(),
            ),
            ReadError::RankUnavailable {
                last,
                failed: Some(failed),
                ..
            } => rank_failed(last.clone(), failed),
            ReadError::RankUnavailable {
                last, over, first, ..
            } => rank_unavailable(last.clone(), over.clone(), first.as_deref()),
            ReadError::NotFound { what } => ProblemDoc::not_found(
                *what,
                "Not found".to_owned(),
                match what {
                    Sought::Relay => {
                        "collect read no relay with this URL up to this instant".to_owned()
                    }
                    what => format!(
                        "no {} with this reference, and the index is complete",
                        what.as_str()
                    ),
                },
                Vec::new(),
            ),
            ReadError::NotKept { what, before } => ProblemDoc {
                not_kept_before: Some(*before),
                ..ProblemDoc::not_found(
                    *what,
                    "Not found".to_owned(),
                    format!(
                        "no {} with this reference, and events written before {} are not kept",
                        what.as_str(),
                        date(i32::try_from(before / 86_400).unwrap_or(i32::MAX))
                    ),
                    Vec::new(),
                )
            },
            ReadError::NoRelay { url } => {
                let url: String = url.shown().chars().take(ECHO_CHARS).collect();
                ProblemDoc::not_found(
                    Sought::Relay,
                    "Not found".to_owned(),
                    format!("no relay {url} in the registry"),
                    vec!["look for it in the relay list of scope known".to_owned()],
                )
            }
            ReadError::RelayWaits { url } => {
                let url: String = url.shown().chars().take(ECHO_CHARS).collect();
                ProblemDoc::not_found(
                    Sought::Relay,
                    "Not found: the census has not checked this URL yet".to_owned(),
                    format!("{url} waits for its first check, and collect reads a relay after it"),
                    vec!["ask again after its first check".to_owned()],
                )
            }
            ReadError::Status {
                why: Unread::NoRow,
                writer,
            } => ProblemDoc::new(
                ProblemType::NoStatus,
                format!("{} has written no status row yet", writer.name()),
                format!(
                    "{} writes the first one up to {} after its start",
                    writer.name(),
                    age(u64::try_from(FIRST_TICK_MS).unwrap_or(0))
                ),
                vec![writer.start(), writer.log()],
            ),
            ReadError::Status { why, writer } => {
                let (part, detail) = match why {
                    Unread::Store(key) => (
                        "the store",
                        format!("stages.store has no {key}: the governor writes it with each row"),
                    ),
                    Unread::Collect(why) => ("collect", format!("stages.collect: {why}")),
                    Unread::NoRow => ("the governor", "there is no row".to_owned()),
                };
                ProblemDoc::new(
                    ProblemType::StatusRow,
                    format!("the part of {part} in the governor row cannot be read"),
                    detail,
                    vec![writer.log()],
                )
            }
            ReadError::Store(e) if e.is_busy() => ProblemDoc::busy(
                "Too many requests at once".to_owned(),
                "ClickHouse runs as many queries of this user as it may at once".to_owned(),
                vec!["ask again in some seconds".to_owned()],
            ),
            // The engine's text can hold bytes of the filter or of the record, and the address of an engine is no
            // answer for a reader of the API: the document has the type of the error and words of its own.
            ReadError::Store(e) if e.problem().is(ProblemType::StoreRefused) => ProblemDoc::new(
                ProblemType::StoreRefused,
                "The store refused the read".to_owned(),
                "ClickHouse or PostgreSQL answered the read with an error: over a limit that all reads share, a full \
                 disk or a missing table"
                    .to_owned(),
                vec!["ask again later: other reads share the limits".to_owned()],
            ),
            ReadError::Store(e) if e.problem().is(ProblemType::StorePrivilege) => ProblemDoc::new(
                ProblemType::StorePrivilege,
                "The store does not allow the read".to_owned(),
                "the ClickHouse user of the read lacks a grant that this build reads with".to_owned(),
                vec![APPLY.to_owned()],
            ),
            ReadError::Row { .. } | ReadError::Store(_) => {
                let engine = match self {
                    ReadError::Store(e) => e.problem().engine,
                    _ => None,
                };
                let (title, detail) = match engine.as_deref() {
                    Some(name) if name == Service::Clickhouse.name() => (
                        "ClickHouse does not answer",
                        "ClickHouse, the database of the events and of the statistics, did not answer the read",
                    ),
                    Some(_) => (
                        "PostgreSQL does not answer",
                        "PostgreSQL, the database of the relays and of the status, did not answer the read",
                    ),
                    None => (
                        "The store did not answer",
                        "ClickHouse or PostgreSQL did not answer the read",
                    ),
                };
                ProblemDoc {
                    engine,
                    retry_after_s: Some(RETRY_ENGINE_S),
                    ..ProblemDoc::new(
                        ProblemType::StoreUnavailable,
                        title.to_owned(),
                        detail.to_owned(),
                        vec!["see bigbrotr status".to_owned()],
                    )
                }
            }
        }
    }

    /// The exit code of the CLI: 2 for a request that fails again unchanged, 4 for not found, 1 for a state that a
    /// later retry can pass.
    pub fn exit_code(&self) -> u8 {
        match self {
            ReadError::InvalidFilter { .. }
            | ReadError::CutNotKept { .. }
            | ReadError::ArrivalNotKept { .. }
            | ReadError::SearchUnavailable(_)
            | ReadError::CursorFilterMismatch
            | ReadError::QueryTooBroad { .. } => 2,
            ReadError::NotFound { .. }
            | ReadError::NotKept { .. }
            | ReadError::NotInTheGraph { .. }
            | ReadError::NoRelay { .. }
            | ReadError::RelayWaits { .. } => 4,
            ReadError::IndexIncomplete(_)
            | ReadError::SearchBuilding { .. }
            | ReadError::RankUnavailable { .. }
            | ReadError::Status { .. }
            | ReadError::Row { .. } => 1,
            ReadError::Store(e) => e.exit_code(),
        }
    }
}

impl From<bigbrotr_store::Error> for ReadError {
    fn from(e: bigbrotr_store::Error) -> ReadError {
        ReadError::Store(e)
    }
}

impl From<Incomplete> for ReadError {
    fn from(e: Incomplete) -> ReadError {
        ReadError::IndexIncomplete(e)
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Store(e) => e.fmt(f),
            ReadError::Row { view, detail } => {
                write!(f, "{view} gave a row outside its words: {detail}")
            }
            other => f.write_str(&other.problem().detail),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReadError::Store(e) => Some(e),
            _ => None,
        }
    }
}

/// `503 rank-unavailable` while no run has its keys and the last try failed.
fn rank_failed(last: Option<RankRun>, failed: &FailedTable) -> ProblemDoc {
    let now_ms = clock::now_ms();
    let wait_s = wait_s(failed, now_ms);
    ProblemDoc {
        state: Some(RankSurface::Failed),
        last: Some(last),
        failed: Some(Box::new(failed.clone())),
        retry_after_s: Some(wait_s),
        ..ProblemDoc::new(
            ProblemType::RankUnavailable,
            "The count of the ranking failed".to_owned(),
            failed.clause(now_ms),
            vec![format!("ask again in {}", age(u64::from(wait_s) * 1000))],
        )
    }
}

/// `503 rank-unavailable`. A run is due some minutes after the seeds are set, and once a day after that, when the
/// statistics of an insert day are complete; one over the bound is tried again with the next day.
fn rank_unavailable(
    last: Option<RankRun>,
    over: Option<RankOver>,
    first: Option<&FirstCount>,
) -> ProblemDoc {
    let ask_again =
        |s: u32| format!("ask again in {s} s: a run follows the statistics of each insert day");
    let (state, detail, retry_after_s, fix) = match (&last, &over) {
        (_, Some(o)) => (
            RankSurface::OverTheMemoryBound,
            format!(
                "the follow graph of the insert day {} has {} keys and {} follows: it needs {} B of memory, and the \
                 ranking may have {} B, memory / 16",
                o.as_of, o.nodes, o.edges, o.need_bytes, o.bound_bytes
            ),
            RETRY_NEXT_CUT_S,
            "set a larger memory in [machine]".to_owned(),
        ),
        (Some(run), None) if run.converged => (
            RankSurface::ComputedAnew,
            format!(
                "the ranking is computed anew: the keys of run {} of the insert day {} are gone, as after a restore, \
                 because no backup holds them. A new run starts some minutes after the statistics are complete",
                run.run, run.as_of
            ),
            RETRY_FIRST_RUN_S,
            format!(
                "ask again in {RETRY_FIRST_RUN_S} s: the run follows the rebuild of the statistics"
            ),
        ),
        (Some(run), None) => (
            RankSurface::NoConvergedRun,
            format!(
                "run {} of the insert day {} did not converge in {} passes, and no run before it has its keys here",
                run.run, run.as_of, run.passes
            ),
            RETRY_NEXT_CUT_S,
            ask_again(RETRY_NEXT_CUT_S),
        ),
        (None, None) if let Some(first) = first => (
            RankSurface::NoConvergedRun,
            match first.at() {
                _ if first.failed.is_some() || first.is_in_doubt() => format!("the first ranking follows the first counted day: {}", first.when()),
                Some(at) => format!("the first ranking follows the first full day, which is counted at {at}"),
                None => "the first ranking follows the days that ended, which are being counted now".to_owned(),
            },
            first.in_s,
            format!("ask again in {}", age(u64::from(first.in_s) * 1000)),
        ),
        (None, None) => (
            RankSurface::NoConvergedRun,
            "seeds are set, and the ranking has not run yet: its first run follows the statistics of an insert day"
                .to_owned(),
            RETRY_FIRST_RUN_S,
            ask_again(RETRY_FIRST_RUN_S),
        ),
    };
    ProblemDoc {
        state: Some(state),
        last: Some(last),
        over,
        first_count: first.cloned(),
        retry_after_s: Some(retry_after_s),
        ..ProblemDoc::new(
            ProblemType::RankUnavailable,
            "No ranking can be given yet".to_owned(),
            detail,
            vec![fix],
        )
    }
}

/// A refused field in the `detail` of the problem.
fn field_text(f: &ProblemField) -> String {
    if f.field.is_empty() {
        f.reason.clone()
    } else {
        format!("{}: {}", f.field, f.reason)
    }
}

/// `YYYY-MM-DD` of a day number, days since 1970-01-01 (the civil calendar of H. Hinnant, "chrono-Compatible
/// Low-Level Date Algorithms").
pub(crate) fn date(days: i32) -> String {
    let z = i64::from(days) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use bigbrotr_store::locator::Locator;
    use serde_json::Value;

    use super::*;

    // Property: a wait for an index says how much of it is there and no short time, and one for an event that is being stored
    // is some seconds and names no rebuild. Source of truth: docs/spec/web.md#states, "Lookup table rebuilt"; by hand.
    #[test]
    fn an_index_says_how_long() {
        let answer = |progress| {
            let locator = Locator::Ids;
            let problem = ReadError::from(Incomplete { locator, progress }).problem();
            let wait = problem.retry_after_s.unwrap();
            (problem.detail, problem.fix.concat(), wait)
        };
        let (_, fix, wait) = answer(Some(42));
        assert!(
            fix.contains("later: 42 % is there now") && fix.contains("hours"),
            "{fix}"
        );
        assert_eq!(wait, 60);
        let (detail, _, wait) = answer(None);
        assert!(
            detail.contains("being stored") && !detail.contains("rebuilt"),
            "{detail}"
        );
        assert_eq!(wait, 5);
    }

    // Property: the name of a refused field is cut at 256 characters, and after 20 of them only the number of the others
    // stands. Source of truth: the echo rule of docs/spec/api.md#errors.
    #[test]
    fn a_refused_filter_is_short() {
        let field = |name: &str| ProblemField::new(name, "not here".to_owned());
        let of = |names: Vec<String>| {
            invalid(names.iter().map(|name| field(name)).collect())
                .problem()
                .errors
        };
        assert_eq!(of(vec!["é".repeat(10_000)])[0].field, "é".repeat(256));
        let many = of((0..25).map(|n| n.to_string()).collect());
        assert_eq!((many.len(), many[20].reason.as_str()), (21, "and 5 more"));
    }

    /// The days of a per-period table on 2026-12-09, with `month_ends` rolled up.
    fn days(from: &str, month_ends: &[&str]) -> AvailableDays {
        AvailableDays {
            from: from.to_owned(),
            to: "2026-12-09".to_owned(),
            month_ends: month_ends.iter().map(|d| (*d).to_owned()).collect(),
        }
    }

    // Property: a well-formed request for a cut that is not kept is `422 cut-not-kept`, exit 2, never `invalid-filter`:
    // it names the day asked for, the days that can be asked or `null`, and the section that says how it is counted;
    // its first fix is the newest day. A day before the first insert day and one before a `keep` boundary get the days
    // of the question. Source of truth: the row `cut-not-kept` of docs/spec/api.md#errors, and docs/spec/api.md#cut
    // ("Where it is not").
    #[test]
    fn cut_not_kept_names_the_days() {
        let problem = |as_of: &str, available, block| {
            let e = ReadError::CutNotKept {
                as_of: as_of.to_owned(),
                available,
                block,
            };
            assert_eq!(e.exit_code(), 2);
            assert_eq!(e.to_string(), e.problem().detail);
            serde_json::to_value(e.problem()).unwrap()
        };
        let last_state = problem("2026-11-30", None, "rank");
        assert_eq!(last_state["type"], "/guide#cut-not-kept");
        assert_eq!(last_state["status"], 422);
        assert_eq!(last_state["as_of"], "2026-11-30");
        assert_eq!(last_state.get("available"), Some(&Value::Null));
        assert_eq!(last_state["methods"], "/guide#rank");
        assert_eq!(last_state.get("errors"), None);

        let methods = "replication";
        for (available, kept) in [
            (days("2026-12-01", &[]), "2026-12-01 to 2026-12-09"),
            (
                days("2026-09-10", &["2026-08-31"]),
                "2026-09-10 to 2026-12-09, and 2026-08-31",
            ),
            (
                days("2026-09-10", &["2026-06-30", "2026-07-31", "2026-08-31"]),
                "2026-09-10 to 2026-12-09, and the last day of each month from 2026-06-30 to 2026-08-31",
            ),
        ] {
            let got = problem("2026-01-01", Some(available.clone()), methods);
            assert_eq!(got["available"], serde_json::to_value(&available).unwrap());
            assert_eq!(got["methods"], "/guide#replication");
            assert_eq!(got["fix"][0], "ask with as_of 2026-12-09, the newest day");
            assert_eq!(
                got["detail"],
                format!(
                    "as_of 2026-01-01 is no insert day that this question keeps: it keeps {kept}"
                )
            );
        }
    }

    // Property: the day number of a date gives that date. Source of truth: `date -u -d @<days * 86400> +%F` of
    // GNU date, and the fixtures of docs/spec/api.md (20785 is 2026-11-28).
    #[test]
    fn days_are_dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(20_785), "2026-11-28");
        assert_eq!(date(11_016), "2000-02-29");
        assert_eq!(date(-1), "1969-12-31");
    }

    // Property: a refusal says which limit ended the request, with the budget after it; one of the time says the time alone.
    // Source of truth: the texts written by hand.
    #[test]
    fn too_broad_says_why() {
        let budget = "the budget is 200,000,000 rows or 10 s";
        for (cause, why, budget) in [
            (
                TooBroad::Rows,
                "ClickHouse counted more rows for one read than its row limit",
                budget,
            ),
            (
                TooBroad::Time,
                "the time of the request ended",
                "a request has 10 s",
            ),
            (
                TooBroad::Memory,
                "one read, or its answer, took more memory than ClickHouse gives one query of this user",
                budget,
            ),
        ] {
            let problem = ReadError::QueryTooBroad {
                budget: Some(Budget::OPERATOR),
                cause,
                fix: Vec::new(),
            }
            .problem();
            assert_eq!(problem.detail, format!("{why}; {budget}"), "{cause:?}");
        }
    }
}
