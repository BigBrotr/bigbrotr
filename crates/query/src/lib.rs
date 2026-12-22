//! The query core (docs/spec/api.md#query-core): every read surface turns its question into one `Filter`, and the
//! core picks the read path, estimates its cost against the `Budget` before it reads, and gives one `Page` with a
//! cursor bound to the filter, the plan and the time of the data. The adapters hold no query.

pub mod cursor;
mod doors;
mod error;
pub mod filter;
pub mod plan;
mod slice;
mod walk;

use std::time::Duration;

use bigbrotr_core::doc::{EventBody, EventDoc, ProblemField, Sought, Stored};
use bigbrotr_core::nip19::Input;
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

/// One page of a list (docs/spec/api.md#pagination).
#[derive(Clone, Debug, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// The cursor of the next page; `None` on the last page of a walk by `created_at`.
    pub next: Option<Cursor>,
    pub plan: Plan,
    /// W of collect: every row received before it is in the answer.
    pub as_of_ms: i64,
}

/// One event of a page as the record holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub event: EventBody,
    pub level: Stored,
}

/// An exact count of the distinct events of a filter (docs/spec/api.md#counts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Count {
    pub count: u64,
    pub plan: Plan,
    pub as_of_ms: i64,
}

/// The reads of one installation as one ClickHouse user, `reader` for the operator.
pub struct Query {
    store: Store,
    reader: clickhouse::Client,
    target: Target,
    /// What `[collect]` says of the relays.
    collect: Collect,
    /// The open marks of `marked_day`; one connection for every request.
    coordination: Mutex<Coordination>,
}

impl Query {
    /// `store` and `reader` are the same user in the same database: `store` runs the key reads of `store::lookup`,
    /// `reader` the other paths, until the store opens a read door of its own to this crate (the finding on #2113).
    /// `coordination` reads the marks of `marked_day`; `collect` says which relays the installation collects.
    pub async fn new(
        store: Store,
        reader: clickhouse::Client,
        coordination: Coordination,
        collect: Collect,
    ) -> Result<Query, ReadError> {
        let target = Target::of(&reader).await?;
        Ok(Query {
            store,
            reader,
            target,
            collect,
            coordination: Mutex::new(coordination),
        })
    }

    /// The page of the events of `f` after the cursor `after`, by the first path that `f` allows, refused with
    /// `422 query-too-broad` when its estimate is over `budget`.
    pub async fn events(
        &self,
        f: &Filter,
        after: Option<&Cursor>,
        budget: Budget,
    ) -> Result<Page<Event>, ReadError> {
        let (plan, page) = self.admit(f, after, budget)?;
        let as_of_ms = self.as_of().await?;
        let limit = usize::from(f.limit);
        let mut items: Vec<walk::Body> = Vec::new();
        if limit > 0 {
            // one row more than the page shows whether a next page is there
            items = walk::Reads::new(self, plan, budget)
                .page(f, page, limit + 1)
                .await?;
        }
        let next = match items.get(limit.wrapping_sub(1)) {
            Some(last) if items.len() > limit => Some(Cursor::after(f, last.key()?)),
            _ => None,
        };
        items.truncate(limit);
        Ok(Page {
            items: items
                .into_iter()
                .map(walk::Body::event)
                .collect::<Result<_, _>>()?,
            next,
            plan,
            as_of_ms,
        })
    }

    /// The exact count of the distinct events of `f`, by the path of `events`; refused with `422 query-too-broad`
    /// when it cannot be exact inside `budget`.
    pub async fn count(&self, f: &Filter, budget: Budget) -> Result<Count, ReadError> {
        let (plan, _) = self.admit(f, None, budget)?;
        let as_of_ms = self.as_of().await?;
        Ok(Count {
            count: walk::Reads::new(self, plan, budget).count(f).await?,
            plan,
            as_of_ms,
        })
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

    /// W of collect, 0 before its first epoch.
    async fn as_of(&self) -> Result<i64, ReadError> {
        Ok(self.store.w_ms().await?.unwrap_or(0))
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
