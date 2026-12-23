//! The query core (docs/spec/api.md#query-core): every read surface turns its question into one `Filter`, and the
//! core picks the read path, estimates its cost against the `Budget` before it reads, and gives the document of the
//! answer: a page with a cursor bound to the filter, the plan and the time of the data. The adapters hold no query.

mod author;
mod coverage;
pub mod cursor;
pub mod denominator;
mod doors;
mod error;
pub mod filter;
pub mod plan;
mod presence;
mod provenance;
pub mod resolve;
pub mod search;
mod slice;
pub mod stats;
mod walk;
mod windows;

use std::time::Duration;

use bigbrotr_core::doc::{
    CountBasis, CountDoc, CountFormat, EventsDoc, EventsFormat, GroupBy, Missing, MissingWord,
    Page, ProblemField, Sought, Source,
};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::locator::Look;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::migrations::Target;
use bigbrotr_store::pg::rows::marked_day::Locator;
use tokio::sync::Mutex;

pub use bigbrotr_store::lookup::{
    CheckFilter, Collect, EventRelayFilter, RelayFilter, Relays, Requires, Scope, SessionFilter,
    Sort,
};
pub use coverage::{By, CoverageFilter};
pub use cursor::Cursor;
pub use doors::Rest;
pub use error::{Estimate, NoSearch, ReadError, TooBroad};
pub use filter::{EventSort, Filter};
pub use plan::{Path, Plan};

use filter::invalid;
use search::Question;

/// The limits of one request (docs/spec/api.md#budget). ClickHouse holds the same values as hard limits on each
/// statement. Memory is the `max_memory_usage` of the user's profile, which a query cannot lower (`CONST`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub max_rows_to_read: u64,
    pub max_time: Duration,
    /// The most rows with the words of a search that one request reads to rank them (docs/spec/api.md#search).
    pub max_candidates: u64,
}

impl Budget {
    /// The operator: CLI reads of a resource and requests with a token, as `reader` (start values).
    pub const OPERATOR: Budget = Budget {
        max_rows_to_read: 200_000_000,
        max_time: Duration::from_secs(10),
        max_candidates: 25_000,
    };
}

/// The reads of one installation as one ClickHouse user, `reader` for the operator.
pub struct Query {
    store: Store,
    target: Target,
    /// What `[collect]` says of the relays.
    collect: Collect,
    /// The storage level of each kind (`[collect.kinds]`).
    kinds: KindPolicy,
    /// The name of the installation in the cut of a statistic.
    source: Source,
    /// The looks at the locators and the end of the walk by arrival; one connection for every request.
    coordination: Mutex<Coordination>,
}

impl Query {
    /// `store` runs the key reads of `store::lookup`, and its client the other paths: one user, in one database.
    /// `coordination` says which locators are complete and where the walk by arrival ends; `collect` says which relays
    /// the installation collects, `kinds` which kinds it never stores; `source` names it.
    pub async fn new(
        store: Store,
        coordination: Coordination,
        collect: Collect,
        kinds: KindPolicy,
        source: Source,
    ) -> Result<Query, ReadError> {
        let target = Target::of(store.clickhouse()).await?;
        Ok(Query {
            store,
            target,
            collect,
            kinds,
            source,
            coordination: Mutex::new(coordination),
        })
    }

    /// The page of the events of `f` after the cursor `after`, by the cheapest path that `f` allows
    /// (docs/spec/api.md#res-events). Where `budget` ends before the page is full, the page has what was found and a
    /// `next`; it is refused with `422 query-too-broad` only when its position could not move. A page by arrival with
    /// `items` has a `next`, but at the end of a walk that `arrived_until` ends (docs/spec/api.md#arrival). A page of a
    /// filter with `ids` or `coordinates` says which of them are `not_found`.
    pub async fn events(
        &self,
        f: &Filter,
        after: Option<&Cursor>,
        budget: Budget,
    ) -> Result<EventsDoc, ReadError> {
        self.events_by(f, after, None, budget).await
    }

    /// `events` by one of `plan::paths`, or by the cheapest: the page is the same on each.
    pub async fn events_by(
        &self,
        f: &Filter,
        after: Option<&Cursor>,
        path: Option<Path>,
        budget: Budget,
    ) -> Result<EventsDoc, ReadError> {
        let (fixed, page, f) = &self.admit(f, after)?;
        let question = self.question(f).await?;
        let mut doc = EventsDoc {
            format: EventsFormat::V1,
            items: None,
            matching: None,
            skipped_kinds: self.skipped(f),
            not_found: None,
            missing: Missing::default(),
            read_to: None,
            page: Page {
                next: None,
                plan: first_plan(*fixed, f).as_str().to_owned(),
                as_of_ms: self.as_of().await?,
            },
        };
        if is_never_stored(f, &doc.skipped_kinds) {
            doc.missing = not_collected("items");
            return Ok(doc);
        }
        let reads = walk::Reads::new(self, first_plan(*fixed, f), budget, question);
        let page = match fixed {
            Some(Plan::Arrival) => reads.by_arrival(f, *page).await?,
            Some(Plan::Search) => reads.by_rank(f, *page).await?,
            _ => reads.by_created_at(f, *page, path).await?,
        };
        // the other two orders have no `created_at` down to which a page is whole
        if !matches!(page.plan, Plan::Arrival | Plan::Search) {
            doc.read_to = page.next.map(|key| key.at);
        }
        doc.page.plan = page.plan.as_str().to_owned();
        doc.matching = page.matching;
        doc.not_found = page.not_found;
        doc.missing = self.unknown_marks(&page.items);
        doc.items = Some(page.items);
        doc.page.next = page.next.map(|key| Cursor::after(f, key).to_string());
        Ok(doc)
    }

    /// The exact count of the distinct events of `f`, and of each group of `by` (docs/spec/api.md#counts); refused with
    /// `422 query-too-broad` when it cannot be exact inside `budget`. A count has no order: `sort` and `limit` say
    /// nothing here, and the bounds of a walk by arrival are refused.
    pub async fn count(
        &self,
        f: &Filter,
        by: Option<GroupBy>,
        budget: Budget,
    ) -> Result<CountDoc, ReadError> {
        self.count_by(f, by, None, budget).await
    }

    /// `count` by one of `plan::paths`, or by the cheapest: the number is the same on each.
    pub async fn count_by(
        &self,
        f: &Filter,
        by: Option<GroupBy>,
        path: Option<Path>,
        budget: Budget,
    ) -> Result<CountDoc, ReadError> {
        let f = &Filter {
            sort: EventSort::CreatedAt,
            ..f.clone()
        };
        let (fixed, _, _) = self.admit(f, None)?;
        let question = self.question(f).await?;
        let plan = first_plan(fixed, f);
        let mut doc = CountDoc {
            format: CountFormat::V1,
            count: None,
            basis: CountBasis::DistinctIds,
            by,
            items: None,
            complete_to: None,
            cut: None,
            skipped_kinds: self.skipped(f),
            missing: Missing::default(),
            plan: plan.as_str().to_owned(),
            as_of_ms: self.as_of().await?,
        };
        if is_never_stored(f, &doc.skipped_kinds) {
            doc.missing = not_collected("count");
        } else {
            let reads = walk::Reads::new(self, plan, budget, question);
            let counted = reads.count(f, by, path).await?;
            doc.count = Some(counted.count);
            doc.basis = counted.basis;
            doc.items = counted.items;
            doc.plan = counted.plan.as_str().to_owned();
            (doc.complete_to, doc.cut) = counted.cut.unzip();
        }
        Ok(doc)
    }

    /// The one plan of `f` when it has one, the position of `after`, and `f` with the window of its page 1: the checks
    /// that hold before any read.
    fn admit(
        &self,
        f: &Filter,
        after: Option<&Cursor>,
    ) -> Result<(Option<Plan>, Option<cursor::Key>, Filter), ReadError> {
        let page = after.map(|c| c.key(f)).transpose()?;
        let f = after.map_or_else(|| f.clone(), |c| c.window(f));
        f.check()?;
        match walk::refused(&f) {
            Some(e) => Err(e),
            None => Ok((plan::fixed(&f), page, f)),
        }
    }

    /// The search of `f`, when the installation can answer one now.
    async fn question(&self, f: &Filter) -> Result<Option<Question>, ReadError> {
        let Some(text) = &f.search else {
            return Ok(None);
        };
        let question = Question::parse(text)?;
        self.can_search().await?;
        Ok(Some(question))
    }

    /// The kinds of `f` that the installation stores at `skip`.
    fn skipped(&self, f: &Filter) -> Vec<u16> {
        let is_skipped = |k: &u16| self.kinds.level(Kind(*k)) == Level::Skip;
        f.kinds.iter().copied().filter(is_skipped).collect()
    }

    /// W of collect, 0 before its first epoch.
    async fn as_of(&self) -> Result<i64, ReadError> {
        Ok(self.store.w_ms().await?.unwrap_or(0))
    }

    /// The last epoch that a walk by arrival reads now; `None` before the first acknowledged one.
    async fn end_of_walk(&self) -> Result<Option<u64>, ReadError> {
        Ok(self.coordination.lock().await.end_of_walk().await?)
    }

    /// The look at `locator` before a read of it.
    async fn look(&self, locator: Locator) -> Result<Look, ReadError> {
        Ok(self.coordination.lock().await.look(locator).await?)
    }

    /// Whether one of `locators` can still have the rows of events that a prune removed: until maintain has rebuilt it
    /// (docs/spec/data.md#prune).
    async fn has_removed(&self, locators: &[Locator]) -> Result<bool, ReadError> {
        if locators.is_empty() {
            return Ok(false);
        }
        // a prune queues the rebuilds after its deletes, before the end of its row
        let sql = "SELECT count() > 0 FROM bigbrotr.prune_log FINAL WHERE state = 'running'";
        let is_running = self.store.clickhouse().query(&self.target.statement(sql));
        let is_running: bool = is_running.fetch_one().await.map_err(|source| {
            ReadError::Store(bigbrotr_store::Error::ClickHouse {
                at: "read the running prunes".to_owned(),
                source,
            })
        })?;
        Ok(is_running || self.coordination.lock().await.is_queued(locators).await?)
    }

    /// `sql` as the user of the core, with the limits of its request (docs/spec/api.md#budget): the time `left`, and the
    /// `rows` that a read may take, none for an estimate, which reads none. `log` names it in the query log.
    fn statement(
        &self,
        sql: &str,
        left: Duration,
        rows: Option<u64>,
        log: String,
    ) -> clickhouse::query::Query {
        // whole seconds, at least 1: 0 is no limit, and the profile of reader refuses it
        let seconds = left.as_secs_f64().ceil().max(1.0);
        let query = self
            .store
            .clickhouse()
            .query(&self.target.statement(sql))
            .with_setting("max_execution_time", format!("{seconds}"))
            .with_setting("timeout_overflow_mode", "throw")
            .with_setting("log_comment", log);
        match rows {
            Some(rows) => query
                .with_setting("max_rows_to_read", rows.to_string())
                .with_setting("read_overflow_mode", "throw"),
            None => query,
        }
    }

    /// `503 index-incomplete` unless what a read since the look `before` missed in the locator is no stored event.
    async fn missed(&self, before: &Look) -> Result<(), ReadError> {
        Ok(before.proves_miss(&self.look(before.locator).await?)?)
    }
}

/// The plan of a request before its path is chosen.
fn first_plan(fixed: Option<Plan>, f: &Filter) -> Plan {
    fixed.unwrap_or_else(|| {
        let first = plan::paths(f).into_iter().next();
        first.map_or(Plan::ByTime, |path| path.main.plan())
    })
}

/// Whether every kind that `f` asks for is `skipped`: an empty answer would read as "none exist".
fn is_never_stored(f: &Filter, skipped: &[u16]) -> bool {
    !f.kinds.is_empty() && f.kinds.len() == skipped.len()
}

fn not_collected(field: &str) -> Missing {
    Missing(vec![(field.to_owned(), MissingWord::NotCollected)])
}

/// The answer of a lookup of `what` as an error of the core.
fn from_lookup(e: LookupError, what: Sought) -> ReadError {
    match e {
        LookupError::NotFound => ReadError::NotFound { what },
        LookupError::NoRelay => ReadError::NotFound {
            what: Sought::Relay,
        },
        LookupError::NotAnEvent => invalid(vec![ProblemField::new(
            "id",
            "an author reference names no event".to_owned(),
        )]),
        LookupError::Cursor => ReadError::CursorFilterMismatch,
        LookupError::NoCursor => cursor::not_one(),
        LookupError::IndexIncomplete(gap) => gap.into(),
        LookupError::Row { view, detail } => ReadError::Row { view, detail },
        LookupError::Store(e) => ReadError::Store(e),
    }
}
