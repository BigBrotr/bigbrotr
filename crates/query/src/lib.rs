//! The query core (docs/spec/api.md#query-core): every read surface turns its question into one `Filter`, and the
//! core picks the read path, estimates its cost against the `Budget` before it reads, and gives the document of the
//! answer: a page with a cursor bound to the filter, the plan and the time of the data. The adapters hold no query.

mod author;
mod complete;
pub mod config;
mod cost;
mod coverage;
pub mod cursor;
pub mod denominator;
mod doors;
mod error;
pub mod filter;
mod installation;
mod kinds;
mod marks;
pub mod meta;
pub mod missing;
pub mod plan;
mod presence;
mod provenance;
mod rank;
pub mod resolve;
pub mod search;
mod short;
mod slice;
mod so_far;
pub mod stats;
pub mod status;
mod walk;
mod windows;

use std::sync::Arc;
use std::time::Duration;

use crate::cost::costed;
use bigbrotr_core::doc::{
    Cost, CountBasis, CountDoc, CountFormat, Denominator, EventsDoc, EventsFormat, GroupBy,
    Missing, MissingWord, NamesRelays, Page, ProblemField, Sought, Source,
};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::time::at_second;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::locator::Look;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::migrations::Target;
use bigbrotr_store::pg::rows::marked_day::Locator;
use bigbrotr_store::reading::Read;
use tokio::sync::Mutex;

use crate::error::date;

pub use bigbrotr_store::lookup::{
    CheckFilter, Collect, EventRelayFilter, FirstRelays, RelayFilter, Relays, Requires, Scope,
    SessionFilter, Sort,
};
pub use bigbrotr_store::reading::{RowCount, in_a_slot};
pub use coverage::{By, CoverageFilter};
pub use cursor::Cursor;
pub use doors::{Rest, country_code};
pub use error::{Estimate, NoSearch, ReadError, TooBroad};
pub use filter::{EventSort, Filter, MAX_LIMIT_WITH_RELAYS, Newest};
pub use installation::{Frame, Installation};
pub use kinds::{KindsAsk, kinds};
pub use plan::{Path, Plan};
pub use presence::{FoundEvent, SeenEvent};
pub use rank::{MOST_ESTIMATED, RankAsk, Walked, Walks, walk};
pub use so_far::KindsSoFar;

use filter::invalid;
use search::Question;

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
    /// The storage level of each kind (`[collect.kinds]`).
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
            store: Arc::new(store),
            target,
            collect,
            kinds,
            source,
            ranks: false,
            coordination: Arc::new(Mutex::new(coordination)),
            limits_in_profile: false,
            hides_paths: false,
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

    /// `doc` as the callers of this core get it.
    fn give<D: NamesRelays>(&self, mut doc: D) -> D {
        if self.hides_paths {
            doc.hide_paths();
        }
        doc
    }

    /// The URL of the registry `url` as the callers of this core read it.
    fn shown(&self, url: &str) -> String {
        match canonical(url) {
            Ok(relay) if self.hides_paths => relay.shown(),
            _ => url.to_owned(),
        }
    }

    /// The page of the events of `f` after the cursor `after`, by the cheapest path that `f` allows
    /// (docs/spec/api.md#res-events). Where `budget` ends before the page is full, the page has what was found and a
    /// `next`; it is refused with `422 query-too-broad` only when its position could not move. A page by arrival with
    /// `items` has a `next`, but at the end of a walk that `arrived_until` ends (docs/spec/api.md#arrival). A page of a
    /// filter with `ids` or `coordinates` says which of them are `not_found`. `newest`: which events a list with no `until`
    /// begins with.
    pub async fn events(
        &self,
        f: &Filter,
        newest: Newest,
        after: Option<&Cursor>,
        budget: Budget,
    ) -> Result<EventsDoc, ReadError> {
        self.events_by(f, newest, after, None, budget).await
    }

    /// `events` by one of `plan::paths`, or by the cheapest: the page is the same on each.
    pub async fn events_by(
        &self,
        f: &Filter,
        newest: Newest,
        after: Option<&Cursor>,
        path: Option<Path>,
        budget: Budget,
    ) -> Result<EventsDoc, ReadError> {
        // a walk goes on as it began: with no end when its `since` was later than the end that a list had then
        let f = &match after {
            Some(after) if after.is_of(f) => f.clone(),
            _ => f.ending(newest),
        };
        costed(budget, async {
            let (fixed, page, f) = &self.admit(f, after)?;
            let question = self.question(f).await?;
            let mut doc = EventsDoc {
                format: EventsFormat::V1,
                items: None,
                matching_at_most: None,
                skipped_kinds: self.skipped(f),
                not_found: None,
                missing: Missing::default(),
                marks_to: None,
                until: f.until,
                read_to: None,
                behind_ms: None,
                page: Page {
                    next: None,
                    plan: first_plan(*fixed, f).as_str().to_owned(),
                    cost: Cost::default(),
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
                _ => reads.by_created_at(f, *page, path).await?,
            };
            // a page by arrival has no `created_at` down to which it is whole
            if page.plan != Plan::Arrival {
                doc.read_to = page.next.map(|key| key.at);
            } else {
                let as_of = u64::try_from(doc.page.as_of_ms).unwrap_or(0);
                // an epoch can be newer than `as_of_ms`, and hold more than the page
                let has_more = |key| page.end.is_some_and(|end| key < end);
                doc.behind_ms = page
                    .next
                    .map(|key| as_of.saturating_sub(key.at).max(has_more(key).into()));
            }
            doc.page.plan = page.plan.as_str().to_owned();
            doc.matching_at_most = page.matching_at_most;
            doc.not_found = page.not_found;
            if let Some(asked) = page.asked {
                doc.marks_to = (asked.to > 0).then(|| date(i32::from(asked.to)));
                doc.missing = self.unknown_of(&page.items, asked);
            }
            doc.items = Some(page.items);
            doc.page.next = page.next.map(|key| Cursor::after(f, key).to_string());
            Ok(self.give(doc))
        })
        .await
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

    /// The events of `f`, up to `most`: an answer of `most` says that there are at least so many. A page of a list shows it
    /// beside its rows, with what stands behind it (`behind`), where the exact number (`count`) would read every row of
    /// the filter. `None`: no kind of `f` is stored.
    pub async fn count_to(
        &self,
        f: &Filter,
        most: u64,
        budget: Budget,
    ) -> Result<Option<u64>, ReadError> {
        let f = &Filter {
            sort: EventSort::CreatedAt,
            ..f.clone()
        };
        let (fixed, _, _) = self.admit(f, None)?;
        let question = self.question(f).await?;
        if is_never_stored(f, &self.skipped(f)) {
            return Ok(None);
        }
        let reads = walk::Reads::new(self, first_plan(fixed, f), budget, question);
        reads.count_to(f, most).await.map(Some)
    }

    /// `count` by one of `plan::paths`, or by the cheapest: the number is the same on each.
    pub async fn count_by(
        &self,
        f: &Filter,
        by: Option<GroupBy>,
        path: Option<Path>,
        budget: Budget,
    ) -> Result<CountDoc, ReadError> {
        costed(budget, async {
            if f.with_relays {
                let reason = "a count has no items".to_owned();
                return Err(invalid(vec![ProblemField::new("with", reason)]));
            }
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
                coverage: None,
                complete_to: None,
                cut: None,
                cite: None,
                skipped_kinds: self.skipped(f),
                missing: Missing::default(),
                plan: plan.as_str().to_owned(),
                cost: Cost::default(),
                as_of_ms: self.as_of().await?,
            };
            if is_never_stored(f, &doc.skipped_kinds) {
                doc.missing = not_collected("count");
            } else {
                let reads = walk::Reads::new(self, plan, budget, question);
                let rest = Rest::of(budget);
                // In turn, as a request has one slot. The cut costs a few milliseconds, and how complete the count is has
                // the time that the count leaves, so no number is refused for what stands beside it.
                let now = self.cut_of_now(doc.as_of_ms, rest).await?;
                let counted = reads.count(f, by, path).await?;
                let behind = self.behind_in(f, rest).await?;
                doc.count = Some(counted.count);
                doc.basis = counted.basis;
                doc.items = counted.items;
                doc.plan = counted.plan.as_str().to_owned();
                doc.coverage = behind.0.ok();
                if let Err(Some(word)) = behind.0 {
                    doc.missing.0.push(("coverage".to_owned(), word));
                }
                let denominator =
                    doc.coverage
                        .map_or(Denominator::None, |c| Denominator::Covered {
                            covered: c.relays_covered,
                            collected: c.relays_collected,
                        });
                let (at, cut) = match &counted.cut {
                    Some((day, cut)) => (format!("insert day {day}"), cut),
                    // no epoch is acknowledged
                    None if doc.as_of_ms == 0 => ("the start of this record".to_owned(), &now),
                    None => (at_second(doc.as_of_ms), &now),
                };
                doc.cite = Some(cut.cite_count(&f.words(), &at, denominator, &f.command(by)));
                (doc.complete_to, doc.cut) = counted.cut.unzip();
            }
            Ok(doc)
        })
        .await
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
        self.can_search(f).await?;
        Ok(Some(question))
    }

    /// The kinds of `f` that the installation stores at `skip`.
    fn skipped(&self, f: &Filter) -> Vec<u16> {
        let is_skipped = |k: &u16| self.kinds.level(Kind(*k)) == Level::Skip;
        f.kinds.iter().copied().filter(is_skipped).collect()
    }

    /// The time of the data for a page whose document is of a cut and has no `as_of_ms`: W of collect, 0 before its
    /// first epoch.
    pub async fn data_time(&self) -> Result<i64, ReadError> {
        self.as_of().await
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
        let is_running = self.store.reading().query(&self.target.statement(sql));
        let is_running: bool = is_running.fetch_one().await.map_err(|source| {
            ReadError::Store(bigbrotr_store::Error::ClickHouse {
                at: "read the running prunes".to_owned(),
                source,
            })
        })?;
        Ok(is_running || self.coordination.lock().await.is_queued(locators).await?)
    }

    /// `sql` as the user of the core, with the limits of its request (docs/spec/api.md#budget): the time `left`, and the
    /// `rows` that a read may take, none for an estimate, which reads none. `log` names it in the query log. A user whose
    /// profile holds the limits gets the bare statement.
    fn statement(&self, sql: &str, left: Duration, rows: Option<u64>, log: String) -> Read {
        let (reading, sql) = (self.store.reading(), self.target.statement(sql));
        if self.limits_in_profile {
            return reading.query(&sql);
        }
        let query = reading.limited(left, rows).query(&sql);
        query.with_setting("log_comment", log)
    }

    /// The `SETTINGS` clause `of` a statement; none for a user whose profile holds the limits, for it refuses a setting.
    fn settings(&self, of: &'static str) -> &'static str {
        if self.limits_in_profile { "" } else { of }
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
