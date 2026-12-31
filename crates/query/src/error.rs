//! Why a read gives no answer, and the one problem document of each case (docs/spec/api.md#errors): the HTTP status
//! of the API and the exit code of the CLI (docs/spec/cli.md#exit-codes).

use std::fmt;
use std::time::Duration;

use bigbrotr_core::doc::{
    self, AvailableDays, FailedTable, FirstCount, Instead, ProblemDoc, ProblemField, ProblemType,
    RankOver, RankRun, RankSurface, Sought, thousands,
};
use bigbrotr_core::service::Service;
use bigbrotr_core::time::age;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{KindRuns, clock};
use bigbrotr_store::locator::Incomplete;

use crate::failed::wait_s;
use crate::status::roles::FIRST_TICK_MS;
use crate::status::{Unread, setup_gaps};
use crate::{Budget, Plan};

/// The rows of the reads of a plan, as the core estimated them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Estimate {
    pub rows: u64,
    pub plan: Plan,
}

/// The characters of the request that a `detail` echoes at most (docs/spec/api.md#errors).
const ECHO_CHARS: usize = 256;

/// Why a request does not fit its budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooBroad {
    /// No path of this build answers the filter.
    NoPath,
    /// The next read alone takes more rows than the budget; the estimate is that of the read.
    OverBudget(Estimate),
    /// The next read is under the budget and over what the request has left for it: earlier reads took a part, and a
    /// part is kept for later ones. The estimate is that of the read.
    OverRest(Estimate),
    /// The rows are inside the budget, and at the pace of the first ones the request needs this time for all of them.
    OverTime(Estimate, Duration),
    /// ClickHouse counted a read over the row limit of the user: it refused to estimate the read, or stopped a lookup
    /// (`None`), or it stopped the read, after reads of this estimate.
    RowLimit(Option<Estimate>),
    /// The rows to tell the current versions of the asked coordinates are more than the request has left.
    Versions,
    /// The count has more groups than a document holds.
    Groups,
    /// The time of the request ended, after reads of this estimate; `None` for a lookup, which has no estimate.
    Time(Option<Estimate>),
    /// A read took more than the memory of one query of its ClickHouse user, after reads of this estimate; `None` for a
    /// lookup.
    Memory(Option<Estimate>),
}

impl TooBroad {
    fn estimate(&self) -> Option<Estimate> {
        match *self {
            TooBroad::NoPath | TooBroad::Versions | TooBroad::Groups => None,
            TooBroad::OverBudget(e) | TooBroad::OverRest(e) | TooBroad::OverTime(e, _) => Some(e),
            TooBroad::RowLimit(e) | TooBroad::Time(e) | TooBroad::Memory(e) => e,
        }
    }
}

impl TooBroad {
    /// Whether the time is what did not suffice: a number of rows then says nothing, for it is inside the budget.
    fn is_of_time(&self) -> bool {
        matches!(self, TooBroad::OverTime(..) | TooBroad::Time(_))
    }
}

impl fmt::Display for TooBroad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TooBroad::NoPath => {
                f.write_str("no field of the filter leads to few enough events for one request")
            }
            TooBroad::OverBudget(e) => write!(
                f,
                "to read {} takes about {} rows",
                e.plan.reads(),
                thousands(e.rows)
            ),
            TooBroad::OverRest(e) => write!(
                f,
                "the next read, of {}, takes about {} rows, more than this request has left for it (all the reads of a \
                 request share its budget)",
                e.plan.reads(),
                thousands(e.rows)
            ),
            TooBroad::OverTime(e, needs) => write!(
                f,
                "to read {} would take about {} s",
                e.plan.reads(),
                thousands(u64::try_from(needs.as_millis().div_ceil(1_000)).unwrap_or(u64::MAX))
            ),
            TooBroad::RowLimit(_) => {
                f.write_str("ClickHouse counted more rows for one read than its row limit")
            }
            TooBroad::Versions => f.write_str(
                "to tell which version of each address is current takes more rows than this request has left for it (all \
                 the reads of a request share its budget)",
            ),
            TooBroad::Groups => f.write_str("the count has more than 5,000 groups"),
            TooBroad::Memory(_) => f.write_str(
                "one read, or its answer, took more memory than ClickHouse gives one query of this user",
            ),
            TooBroad::Time(None) => f.write_str("the time of the request ended"),
            TooBroad::Time(Some(e)) => write!(
                f,
                "the time of the request ended while it read {}",
                e.plan.reads()
            ),
        }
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

/// What a caller without a token reads of an id with no event for it (docs/spec/api.md#without-a-token).
pub const NOT_SHOWN: &str = "not stored here, or of a kind that is shown only with a token";

fn with_a_token() -> Vec<String> {
    vec![
        "log in".to_owned(),
        "send Authorization: Bearer <token>".to_owned(),
    ]
}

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
        instead: Instead,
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
        /// The oldest `since` with which the request would be inside the budget, when an estimate says one.
        fits: Option<u64>,
    },
    /// `503 index-incomplete`: a miss in a `locator` that can lack rows, or a list read through it then: the record may
    /// hold what the locator misses.
    IndexIncomplete(Incomplete),
    /// `503 statistics-unavailable`: a table that the question needs has no complete insert day.
    NoStatistics(FirstCount),
    /// `404 not-found`, with every locator complete.
    NotFound { what: Sought },
    /// `404 not-found` for an id, to a caller without a token: nothing has it, or an event of a kind that this caller does
    /// not get; the answer is the same.
    NotShown,
    /// `401 restricted-kind`: a coordinate of a kind that a caller without a token does not get.
    RestrictedKind,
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
    /// The refusal with the `since` that an estimate finds inside the budget.
    pub(crate) fn with_fits(mut self, since: Option<u64>) -> ReadError {
        if let ReadError::QueryTooBroad { fits, .. } = &mut self {
            *fits = since;
        }
        self
    }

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
                instead,
            } => {
                let ask = match available {
                    Some(days) => format!("ask with as_of {}, the newest day", days.to),
                    None => "ask with no as_of: the answer names its cut".to_owned(),
                };
                ProblemDoc::cut_not_kept(as_of.clone(), available.clone(), ask, *instead)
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
                        "bigbrotr export --out ./exports/all".to_owned(),
                        "then sort=arrived_ms with no cursor, and arrived_since = the day after as_of in the \
                         MANIFEST.json of that folder"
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
                fits,
            } => {
                let limits = budget.map_or_else(
                    || {
                        "a scan has the limits of SQL: 600 s and the memory of one query in the profile bb_reader"
                            .to_owned()
                    },
                    |b| {
                        // a read that comes second has what the first one left
                        let time = b.max_time.as_millis().div_ceil(1_000);
                        match cause.is_of_time() {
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
                    estimate: cause.estimate().map(|e| doc::Estimate {
                        rows: e.rows,
                        plan: e.plan.as_str().to_owned(),
                    }),
                    fits: Some(fits.map(|since| doc::Fits {
                        since,
                        estimate: true,
                    })),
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
            ReadError::NoStatistics(first) => ProblemDoc {
                retry_after_s: Some(first.in_s),
                first_count: Some(first.clone()),
                ..ProblemDoc::new(
                    ProblemType::StatisticsUnavailable,
                    match first.failed {
                        Some(_) => "The count of this statistic failed",
                        None => "This statistic is not counted yet",
                    }
                    .to_owned(),
                    first.when(),
                    vec![first.meanwhile.clone()],
                )
            },
            ReadError::RestrictedKind => ProblemDoc::new(
                ProblemType::RestrictedKind,
                "Events of this kind need a token".to_owned(),
                "restricted_kind: events of this kind are shown only with a token".to_owned(),
                with_a_token(),
            ),
            ReadError::NotShown => ProblemDoc::not_found(
                Sought::Event,
                "Not found".to_owned(),
                format!("this id is {NOT_SHOWN}"),
                with_a_token(),
            ),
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
                    Sought::Nip11 => {
                        "this relay never gave a NIP-11 document with this sha256".to_owned()
                    }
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
                vec!["bigbrotr config env && docker compose up -d".to_owned()],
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
            | ReadError::RestrictedKind
            | ReadError::QueryTooBroad { .. } => 2,
            ReadError::NotFound { .. }
            | ReadError::NotShown
            | ReadError::NotInTheGraph { .. }
            | ReadError::NoRelay { .. }
            | ReadError::RelayWaits { .. } => 4,
            ReadError::IndexIncomplete(_)
            | ReadError::SearchBuilding { .. }
            | ReadError::NoStatistics(_)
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
            "set a larger memory in [resources]".to_owned(),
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

/// The first day of the month of `day`, both in days since 1970-01-01.
pub(crate) fn first_of_month(day: u64) -> u64 {
    let of_month: u64 = date(i32::try_from(day).unwrap_or(i32::MAX))
        .rsplit('-')
        .next()
        .and_then(|d| d.parse().ok())
        .unwrap_or(1);
    day + 1 - of_month
}

#[cfg(test)]
mod tests {
    use bigbrotr_store::locator::Locator;
    use serde_json::Value;

    use super::*;
    use crate::{Cursor, Filter};

    /// The JSON answer to `command` in docs/spec/api.md#errors.
    fn example(command: &str) -> &'static str {
        let section = include_str!("../../../docs/spec/api.md")
            .split("<a id=\"errors\"></a>")
            .nth(1)
            .unwrap();
        let answer = section.split(command).nth(1).unwrap();
        answer.split("```").next().unwrap()
    }

    // Property: a wait for an index says how much of it is there and no short time, and one for an event that is being stored
    // is some seconds and names no rebuild. Source of truth: docs/spec/web.md#states, "Lookup table rebuilt"; by hand.
    #[test]
    fn an_index_says_how_long() {
        let answer = |progress| {
            let locator = Locator::IdIndex;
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

    // Property: the problem of a refused filter is the document of the specification, each refused field in `errors`
    // with its name cut at 256 characters, and a problem of another type has no `errors` key. Source of truth: the
    // `invalid-filter` example and the echo rule of docs/spec/api.md#errors.
    #[test]
    fn invalid_filter_errors() {
        let problem = |json: &str| Filter::parse(json.as_bytes(), 0).unwrap_err().problem();
        let documented: ProblemDoc = serde_json::from_str(example(
            "$ curl -s 'http://localhost:7070/v1/events?kinds=70000&limit=501'",
        ))
        .unwrap();
        assert_eq!(
            problem(r#"{"kinds":[70000],"limit":501}"#),
            ProblemDoc {
                request_id: None,
                ..documented
            }
        );

        let long = problem(&format!(r#"{{"{}":1}}"#, "é".repeat(10_000)));
        let (cut, reason) = (
            "é".repeat(256),
            "there is no such field; a tag is # and one letter, written %23 in a URL: %23t=bitcoin",
        );
        assert_eq!(long.detail, format!("{cut}: {reason}"));
        assert_eq!(
            long.errors,
            [ProblemField {
                field: cut,
                reason: reason.to_owned()
            }]
        );

        // the whole filter refused: no name before the reason
        let whole = problem("[]");
        assert_eq!(whole.errors.len(), 1);
        assert_eq!(whole.errors[0].field, "");
        assert_eq!(whole.detail, whole.errors[0].reason);

        let page = Cursor::after(
            &Filter::default(),
            crate::cursor::Key {
                at: 1,
                id: bigbrotr_core::EventId([1; 32]),
            },
        );
        let other = Filter {
            kinds: vec![1],
            ..Filter::default()
        };
        let mismatch = page.key(&other).unwrap_err().problem();
        let broad = ReadError::QueryTooBroad {
            budget: Some(Budget::OPERATOR),
            cause: TooBroad::NoPath,
            fix: vec!["add authors".to_owned()],
            fits: None,
        }
        .problem();
        for (doc, name) in [
            (mismatch, "cursor-filter-mismatch"),
            (broad, "query-too-broad"),
        ] {
            assert_eq!(doc.kind, format!("/docs/problems#{name}"));
            let json: Value = serde_json::to_value(&doc).unwrap();
            assert!(json.get("errors").is_none(), "{json}");
        }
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
    // it names the day asked for, the days that can be asked or `null`, and the recipe or the section, one of the two;
    // its first fix is the newest day. A day before the first insert day and one before a `keep` boundary get the days
    // of the question. Source of truth: the row `cut-not-kept` of docs/spec/api.md#errors, and docs/spec/api.md#cut
    // ("Where it is not": recipe 12 for `authors`).
    #[test]
    fn cut_not_kept_names_the_days() {
        let problem = |as_of: &str, available, instead| {
            let e = ReadError::CutNotKept {
                as_of: as_of.to_owned(),
                available,
                instead,
            };
            assert_eq!(e.exit_code(), 2);
            assert_eq!(e.to_string(), e.problem().detail);
            serde_json::to_value(e.problem()).unwrap()
        };
        let last_state = problem("2026-11-30", None, Instead::Recipe(12));
        assert_eq!(last_state["type"], "/docs/problems#cut-not-kept");
        assert_eq!(last_state["status"], 422);
        assert_eq!(last_state["as_of"], "2026-11-30");
        assert_eq!(last_state.get("available"), Some(&Value::Null));
        assert_eq!(last_state["recipe"], 12);
        assert_eq!(last_state.get("methods"), None);
        assert_eq!(last_state.get("errors"), None);

        let methods = Instead::Methods("replication");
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
            assert_eq!(got["methods"], "/docs/methods#replication");
            assert_eq!(got.get("recipe"), None);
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

    // Property: a refusal says why in one sentence for each cause, true also when its rows are under the budget, with
    // the budget after it; one of the time says the time alone, and no number of rows; the `estimate` of the document is
    // that of the cause. Source of truth: docs/spec/api.md#errors
    // (the `detail` of `query-too-broad`), the texts written by hand.
    #[test]
    fn too_broad_says_why() {
        let e = |rows| Estimate {
            rows,
            plan: Plan::ByAuthor,
        };
        let budget = "the budget is 200,000,000 rows or 10 s";
        let time = "a request has 10 s";
        for (cause, rows, why, budget) in [
            (
                TooBroad::NoPath,
                None,
                "no field of the filter leads to few enough events for one request",
                budget,
            ),
            (
                TooBroad::OverBudget(e(1_900_000_000)),
                Some(1_900_000_000),
                "to read the events of these authors takes about 1,900,000,000 rows",
                budget,
            ),
            (
                TooBroad::OverRest(e(73_728)),
                Some(73_728),
                "the next read, of the events of these authors, takes about 73,728 rows, more than this request has \
                 left for it (all the reads of a request share its budget)",
                budget,
            ),
            (
                TooBroad::OverTime(e(22_063_146), Duration::from_millis(15_200)),
                Some(22_063_146),
                "to read the events of these authors would take about 16 s",
                time,
            ),
            (
                TooBroad::RowLimit(None),
                None,
                "ClickHouse counted more rows for one read than its row limit",
                budget,
            ),
            (
                TooBroad::RowLimit(Some(e(5))),
                Some(5),
                "ClickHouse counted more rows for one read than its row limit",
                budget,
            ),
            (
                TooBroad::Time(Some(e(3_000_000))),
                Some(3_000_000),
                "the time of the request ended while it read the events of these authors",
                time,
            ),
            (
                TooBroad::Versions,
                None,
                "to tell which version of each address is current takes more rows than this request has left for it (all \
                 the reads of a request share its budget)",
                budget,
            ),
            (
                TooBroad::Memory(Some(e(7))),
                Some(7),
                "one read, or its answer, took more memory than ClickHouse gives one query of this user",
                budget,
            ),
        ] {
            let problem = ReadError::QueryTooBroad {
                budget: Some(Budget::OPERATOR),
                cause,
                fix: Vec::new(),
                fits: None,
            }
            .problem();
            assert_eq!(problem.detail, format!("{why}; {budget}"), "{cause:?}");
            assert_eq!(problem.estimate.map(|e| e.rows), rows, "{cause:?}");
        }
    }
}
