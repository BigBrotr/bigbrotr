//! The query core (docs/spec/api.md#query-core): every read surface turns its question into one `Filter`, and the
//! core picks the read path, estimates its cost against the `Budget` before it reads, and gives the document of the
//! answer: a page with a cursor bound to the filter, the plan and the time of the data. The adapters hold no query.

mod changes;
mod compare;
pub mod config;
mod cost;
mod counted;
mod coverage;
mod cursor;
mod data;
mod doors;
mod error;
mod event;
mod events;
pub mod export;
mod failed;
mod first_count;
mod follow;
mod groups;
mod installation;
mod kind;
mod latest;
mod lists;
pub mod live;
mod looked_for;
pub mod meta;
pub mod missing;
mod overview;
mod prunes;
mod pubkey;
mod pubkeys;
mod rank;
mod reader;
mod relay;
mod relays;
pub mod search;
mod served;
mod shared;
mod short;
mod sightings;
mod standing;
mod statistics;
pub mod status;
mod stored;
mod tag;
mod tags;
mod this_installation;
mod untagged;
mod windows;
mod words;

use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::doc::{NamesRelays, Sought, Source};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::locator::{Later, Locator, Look};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::migrations::Target;
pub use bigbrotr_store::pg::rows::own_events::{Publication, Signer};
use bigbrotr_store::reading::Read;
use tokio::sync::Mutex;

pub use bigbrotr_store::lookup::{
    CheckFilter, Collect, ReadingFilter, RelayFilter, Relays, Scope, Socket, Sort,
};
pub use bigbrotr_store::reading::RowCount;
pub use coverage::{By, CoverageFilter};
pub use doors::{Rest, checks_by_hand, country_code};
pub use error::{NoSearch, ReadError, TooBroad, invalid};
pub use event::EventAsked;
pub use follow::Came;
pub use installation::{Installation, Shown};
pub use lists::{Found, Page, Place};
pub use prunes::open_prune;
pub use pubkey::PubkeyAsked;
pub use rank::{MOST_ESTIMATED, RankAsk, Walked, Walks, walk};
pub use relay::{Address, CHECK_LIVE_MS, RelayAsked};
pub use served::ServedCount;
pub use sightings::sightings;
pub use stored::{Conditions, Kept, Stored};
pub use untagged::Lacks;

use shared::Shared;

// docs/spec/api.md#budget.
/// The limits of one request. ClickHouse holds the same values as hard limits on each statement. Memory is the
/// `max_memory_usage` of the user's profile, which a query cannot lower (`CONST`).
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

    /// A request without a token in `public` mode, as `reader_public`: the values of its profile `bb_public`.
    pub const ANONYMOUS: Budget = Budget {
        max_rows_to_read: 20_000_000,
        max_time: Duration::from_secs(5),
    };
}

/// The bytes that one statement of `reader_public` may take, by the same profile. The core sends no such limit.
pub const ANONYMOUS_MEMORY: u64 = 1_000_000_000;

/// The reads of one installation as one ClickHouse user, `reader` for the operator.
pub struct Query {
    store: Arc<Store>,
    target: Target,
    /// What `[collect]` says of the relays.
    collect: Collect,
    /// The storage level of each kind (`kinds` in `[keep]`).
    kinds: KindPolicy,
    /// The name of the installation in the cut of a statistic.
    source: Source,
    /// `[rank] seeds` holds a key.
    ranks: bool,
    /// The looks at the locators and the end of the walk by arrival; one connection for every request.
    coordination: Arc<Mutex<Coordination>>,
    /// The profile of the user holds the limits of a statement and takes no setting (`readonly = 1`).
    limits_in_profile: bool,
    /// Whether the callers see no secret path of a relay (docs/spec/api.md#access).
    hides_paths: bool,
    /// The publications whose events, which the installation signs, are among those that a relay serves.
    own: Arc<[Publication]>,
    /// A list with more events is counted by its index, and the answer says `approximate`.
    exact: u64,
    /// What the callers of this core share; `None`: each question is read.
    shared: Option<Arc<Shared>>,
}

impl Query {
    /// `store` runs the key reads of `store::lookup`, and its client the other paths: one user, in one database.
    /// `coordination` says which locators are complete and where the walk by arrival ends; `collect` says which relays
    /// the installation collects, `kinds` which kinds it never stores; `source` names it. ClickHouse is not asked here,
    /// unless the URL of `store` names no database.
    pub async fn new(
        store: Store,
        coordination: Coordination,
        collect: Collect,
        kinds: KindPolicy,
        source: Source,
    ) -> Result<Query, ReadError> {
        let database = store.database().await?.to_owned();
        Ok(Query {
            store: Arc::new(store),
            target: Target { database },
            collect,
            kinds,
            source,
            ranks: false,
            coordination: Arc::new(Mutex::new(coordination)),
            limits_in_profile: false,
            hides_paths: false,
            own: Arc::default(),
            exact: lists::EXACT,
            shared: None,
        })
    }

    /// This core of an installation whose file has `[rank] seeds`, or none (`ranks`): with none a ranking of an earlier
    /// file is not shown.
    #[must_use]
    pub fn ranking(self, ranks: bool) -> Query {
        Query { ranks, ..self }
    }

    /// This core, on the same connections, for callers who see no secret path of a relay (docs/spec/api.md#access): a
    /// document names such a relay in its `/…` form, no cursor and no order tells more of it, and it is not found by
    /// its URL.
    #[must_use]
    pub fn hiding_paths(&self) -> Query {
        Query {
            store: Arc::clone(&self.store),
            target: self.target.clone(),
            collect: self.collect.clone(),
            kinds: self.kinds.clone(),
            source: self.source.clone(),
            ranks: self.ranks,
            coordination: Arc::clone(&self.coordination),
            limits_in_profile: self.limits_in_profile,
            hides_paths: true,
            own: Arc::clone(&self.own),
            exact: self.exact,
            // another class of callers
            shared: self.shared.as_ref().map(|_| Arc::default()),
        }
    }

    /// This core, whose ClickHouse user is `reader_public`, for callers without a token: it hides the paths, and it
    /// sends no limit with a statement, because the profile holds them and refuses each setting.
    #[must_use]
    pub fn anonymous(self) -> Query {
        Query {
            limits_in_profile: true,
            hides_paths: true,
            ..self
        }
    }

    /// This core, for a process that answers many callers: equal questions share a read (`shared`).
    #[must_use]
    pub fn sharing(self) -> Query {
        Query {
            shared: Some(Arc::default()),
            ..self
        }
    }

    /// This core, for an installation that signs events for the network: a relay serves those of `publications` too.
    #[must_use]
    pub fn with_own_events(self, publications: &[Publication]) -> Query {
        Query {
            own: publications.into(),
            ..self
        }
    }

    /// This core, which counts a list of up to `exact` events one by one.
    #[must_use]
    pub fn exact_to(self, exact: u64) -> Query {
        Query { exact, ..self }
    }

    /// The installation that the answers are of.
    pub fn source(&self) -> &Source {
        &self.source
    }

    /// `doc` as the callers of this core get it.
    fn give<D: NamesRelays>(&self, mut doc: D) -> D {
        if self.hides_paths {
            doc.hide_paths();
        }
        doc
    }

    /// Those of `kinds` that the installation stores at `skip`.
    pub(crate) fn skipped_of(&self, kinds: &[u16]) -> Vec<u16> {
        let is_skipped = |k: &u16| self.kinds.level(Kind(*k)) == Level::Skip;
        kinds.iter().copied().filter(is_skipped).collect()
    }

    /// Up to when the record is whole, 0 before the first epoch of collect.
    async fn as_of(&self) -> Result<i64, ReadError> {
        Ok(self.store.as_of_ms().await?.unwrap_or(0))
    }

    /// The last epoch that a walk by arrival reads now; `None` before the first acknowledged one.
    async fn end_of_walk(&self) -> Result<Option<u64>, ReadError> {
        Ok(self.coordination.lock().await.end_of_walk().await?)
    }

    /// The look at `locator` before a read of it.
    async fn look(&self, locator: Locator) -> Result<Look, ReadError> {
        Ok(self.coordination.lock().await.look(locator).await?)
    }

    /// `sql` as the user of the core, with the limits of its request (docs/spec/api.md#budget): the time `left`, and the
    /// `rows` that a read may take, none for an estimate, which reads none. `log` names it in the query log. A user whose
    /// profile holds the limits gets the bare statement.
    fn statement(&self, sql: &str, left: Duration, rows: Option<u64>, log: String) -> Read {
        let (reading, sql) = (self.store.reading(), self.target.statement(sql));
        if self.limits_in_profile {
            return reading.within(left).query(&sql);
        }
        let query = reading.limited(left, rows).query(&sql);
        query.with_setting("log_comment", log)
    }

    /// `503 index-incomplete` unless what a read since the look `before` missed in the locator is no event of an
    /// acknowledged epoch.
    async fn missed(&self, before: &Look) -> Result<(), ReadError> {
        Ok(before.proves_miss(&self.look(before.locator).await?)?)
    }

    /// `missed`, for an answer that says that the record has none of `of`, a condition over the columns of `by_arrival`: an
    /// epoch that is not acknowledged can have stored one.
    async fn lacks(&self, before: &Look, of: &str, rest: Rest) -> Result<(), LookupError> {
        let sql = before.unfinished(of);
        let found: Vec<bool> = self.read(&sql, "epochs that are not done", rest).await?;
        let later = self.look_again(before.locator).await?;
        Ok(before.proves_absence(&later, found.contains(&true))?)
    }

    async fn look_again(&self, locator: Locator) -> Result<Later, bigbrotr_store::Error> {
        self.coordination.lock().await.look_again(locator).await
    }
}

/// The answer of a lookup of `what` as an error of the core.
fn from_lookup(e: LookupError, what: Sought) -> ReadError {
    match e {
        LookupError::NotFound => ReadError::NotFound { what },
        LookupError::NoRelay => ReadError::NotFound {
            what: Sought::Relay,
        },
        LookupError::Cursor => ReadError::CursorFilterMismatch,
        LookupError::NoCursor => cursor::not_one(),
        LookupError::IndexIncomplete(gap) => gap.into(),
        LookupError::Row { view, detail } => ReadError::Row { view, detail },
        LookupError::Store(e) => ReadError::Store(e),
    }
}
