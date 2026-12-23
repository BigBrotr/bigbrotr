//! The query core (docs/spec/api.md#query-core): every read surface turns its question into one `Filter`, and the
//! core picks the read path, estimates its cost against the `Budget` before it reads, and gives the document of the
//! answer: a page with a cursor bound to the filter, the plan and the time of the data. The adapters hold no query.

pub mod cursor;
mod doors;
mod error;
pub mod filter;
pub mod plan;
mod slice;
mod walk;

use std::time::Duration;

use bigbrotr_core::doc::{
    CountBasis, CountDoc, CountFormat, EventDoc, EventsDoc, EventsFormat, Missing, MissingWord,
    Page, ProblemField, Sought,
};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::Store;
use bigbrotr_store::chain::{Clock, Wall};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::{self, LookupError};
use bigbrotr_store::migrations::Target;
use bigbrotr_store::pg::rows::marked_day::Locator;
use tokio::sync::Mutex;

pub use bigbrotr_store::lookup::{
    CheckFilter, Collect, RelayFilter, Relays, Requires, Scope, SessionFilter, Sort,
};
pub use cursor::Cursor;
pub use error::{Estimate, ReadError, TooBroad};
pub use filter::{Filter, Order};
pub use plan::Plan;

use filter::invalid;

/// The limits of one request (docs/spec/api.md#budget). ClickHouse holds the same values as hard limits on each
/// statement. Memory is the `max_memory_usage` of the user's profile, which a query cannot lower (`CONST`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub max_rows_to_read: u64,
    pub max_time: Duration,
}

impl Budget {
    /// The operator: CLI reads of a resource and requests with a token, as `reader` (start values).
    pub const OPERATOR: Budget = Budget {
        max_rows_to_read: 200_000_000,
        max_time: Duration::from_secs(10),
    };
}

/// The reads of one installation as one ClickHouse user, `reader` for the operator.
pub struct Query {
    store: Store,
    reader: clickhouse::Client,
    target: Target,
    /// What `[collect]` says of the relays.
    collect: Collect,
    /// The storage level of each kind (`[collect.kinds]`).
    kinds: KindPolicy,
    /// The open marks of `marked_day` and the end of the walk by arrival; one connection for every request.
    coordination: Mutex<Coordination>,
}

impl Query {
    /// `store` and `reader` are the same user in the same database: `store` runs the key reads of `store::lookup`,
    /// `reader` the other paths, until the store opens a read door of its own to this crate (the finding on #2113).
    /// `coordination` reads the marks of `marked_day` and the open epochs; `collect` says which relays the installation
    /// collects, `kinds` which kinds it never stores.
    pub async fn new(
        store: Store,
        reader: clickhouse::Client,
        coordination: Coordination,
        collect: Collect,
        kinds: KindPolicy,
    ) -> Result<Query, ReadError> {
        let target = Target::of(&reader).await?;
        Ok(Query {
            store,
            reader,
            target,
            collect,
            kinds,
            coordination: Mutex::new(coordination),
        })
    }

    /// The page of the events of `f` after the cursor `after`, by the first path that `f` allows
    /// (docs/spec/api.md#res-events), refused with `422 query-too-broad` when its estimate is over `budget`. A page by
    /// arrival with `items` always has a `next` (docs/spec/api.md#arrival).
    pub async fn events(
        &self,
        f: &Filter,
        after: Option<&Cursor>,
        budget: Budget,
    ) -> Result<EventsDoc, ReadError> {
        let (plan, page) = self.admit(f, after, budget)?;
        let mut doc = EventsDoc {
            format: EventsFormat::V1,
            items: None,
            skipped_kinds: self.skipped(f),
            missing: Missing::default(),
            page: Page {
                next: None,
                plan: plan.as_str().to_owned(),
                as_of_ms: self.as_of().await?,
            },
        };
        if is_never_stored(f, &doc.skipped_kinds) {
            doc.missing = not_collected("items");
            return Ok(doc);
        }
        let reads = walk::Reads::new(self, plan, budget);
        let (items, next) = match plan {
            Plan::Arrival => reads.by_arrival(f, page).await?,
            _ => reads.by_created_at(f, page).await?,
        };
        doc.items = Some(items);
        doc.page.next = next.map(|key| Cursor::after(f, key).to_string());
        Ok(doc)
    }

    /// The exact count of the distinct events of `f` (docs/spec/api.md#counts), by the path of `events`; refused with
    /// `422 query-too-broad` when it cannot be exact inside `budget`. A count has no order: `order` and `limit` say
    /// nothing here.
    pub async fn count(&self, f: &Filter, budget: Budget) -> Result<CountDoc, ReadError> {
        let f = &Filter {
            order: Order::Created,
            ..f.clone()
        };
        let (plan, _) = self.admit(f, None, budget)?;
        let mut doc = CountDoc {
            format: CountFormat::V1,
            count: None,
            basis: CountBasis::DistinctIds,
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
            doc.count = Some(walk::Reads::new(self, plan, budget).count(f).await?);
        }
        Ok(doc)
    }

    /// One event by id or address (`bigbrotr event`, `GET /v1/events/{id}`): a miss is `404` with every locator
    /// complete and `503 index-incomplete` naming the marked insert days of `id_index` while one is open
    /// (docs/spec/api.md#res-event).
    pub async fn event(&self, input: &Input, budget: Budget) -> Result<EventDoc, ReadError> {
        let door = self.door(budget);
        let what = match input {
            Input::Address(_) => Sought::Coordinate,
            _ => Sought::Event,
        };
        let refused = |e| doors::refused(e, what, Some(budget), vec![doors::USE_SQL.to_owned()]);
        match lookup::event(door, input, None, Wall.now_ms()).await {
            Ok(found) => Ok(found.doc),
            Err(LookupError::IndexIncomplete) => {
                let days = self.marked(Locator::IdIndex).await?;
                if days.is_empty() {
                    // The rebuild ended since the read of the lookup: once more, on a complete index.
                    return lookup::event(door, input, None, Wall.now_ms())
                        .await
                        .map(|found| found.doc)
                        .map_err(refused);
                }
                Err(ReadError::IndexIncomplete {
                    locator: Locator::IdIndex.as_str(),
                    days,
                })
            }
            Err(e) => Err(refused(e)),
        }
    }

    /// The plan of `f` and the position of `after`: the checks that hold before any read.
    fn admit(
        &self,
        f: &Filter,
        after: Option<&Cursor>,
        budget: Budget,
    ) -> Result<(Plan, Option<cursor::Key>), ReadError> {
        f.check()?;
        let page = after.map(|c| c.key(f)).transpose()?;
        let plan = plan::choose(f);
        match walk::refused(plan, f, budget) {
            Some(e) => Err(e),
            None => Ok((plan, page)),
        }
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

    /// The insert days of `locator` marked for a rebuild now.
    async fn marked(&self, locator: Locator) -> Result<Vec<i32>, ReadError> {
        let snapshot = self.coordination.lock().await.snapshot(0).await?;
        Ok(snapshot
            .marked_days
            .into_iter()
            .filter(|m| m.tbl == locator)
            .map(|m| m.ins)
            .collect())
    }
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
        LookupError::IndexIncomplete => ReadError::IndexIncomplete {
            locator: Locator::IdIndex.as_str(),
            days: Vec::new(),
        },
        LookupError::Row { view, detail } => ReadError::Row { view, detail },
        LookupError::Store(e) => ReadError::Store(e),
    }
}
