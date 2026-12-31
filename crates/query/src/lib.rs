//! The query core (docs/spec/api.md#query-core): every read surface turns its question into one `Filter`, and the
//! core picks the read path, estimates its cost against the `Budget` before it reads, and gives the document of the
//! answer: a page with a cursor bound to the filter, the plan and the time of the data. The adapters hold no query.

mod author;
mod complete;
pub mod config;
mod cost;
mod count;
mod coverage;
pub mod cursor;
pub mod denominator;
mod doors;
mod error;
mod failed;
pub mod filter;
mod first_count;
mod hidden;
mod installation;
mod kept;
mod kinds;
pub mod live;
mod marks;
pub mod meta;
pub mod missing;
mod names;
mod party;
pub mod plan;
mod presence;
mod provenance;
mod prunes;
pub mod question;
mod rank;
pub mod resolve;
pub mod search;
mod short;
mod sightings;
mod slice;
mod so_far;
pub mod stats;
pub mod status;
mod texts;
mod untagged;
mod wait;
mod walk;
mod windows;

use std::sync::Arc;
use std::time::Duration;

use crate::cost::costed;
use bigbrotr_core::doc::{
    Cost, EventsDoc, EventsFormat, Missing, MissingWord, NamesRelays, Page, ProblemField, Sought,
    Source,
};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{EventId, Kind, Level, PubKey};
use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::locator::{Later, Locator, Look};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::migrations::Target;
pub use bigbrotr_store::pg::rows::own_events::Publication;
use bigbrotr_store::pg::rows::seen::Acknowledged;
use bigbrotr_store::reading::Read;
use tokio::sync::Mutex;

use crate::error::date;

pub use bigbrotr_store::lookup::{
    CheckFilter, Collect, EventRelayFilter, FirstRelays, RelayFilter, Relays, Scope, SessionFilter,
    Socket, Sort,
};
pub use bigbrotr_store::reading::{RowCount, in_a_slot};
pub use complete::Beside;
pub use count::Number;
pub use coverage::{By, CoverageFilter};
pub use cursor::Cursor;
pub use doors::{Rest, checks_by_hand, country_code};
pub use error::{Estimate, NOT_SHOWN, NoSearch, ReadError, TooBroad};
pub use filter::{EventSort, Filter, MAX_LIMIT_WITH_RELAYS, Newest};
pub use installation::{Frame, Installation, Shown};
pub use kept::LOOK;
pub use kinds::{KindsAsk, kinds};
pub use party::Party;
pub use plan::{Path, Plan};
pub use presence::{FoundEvent, SeenEvent};
pub use prunes::open_prune;
pub use rank::{MOST_ESTIMATED, RankAsk, Walked, Walks, walk};
pub use sightings::sightings;
pub use so_far::KindsSoFar;
pub use untagged::Lacks;
pub use wait::Wait;

use filter::invalid;
use kept::Kept;
use party::{Part, Share};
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

/// One event that a relay serves, whole, as its author signed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServedEvent {
    pub created_at: u64,
    pub id: EventId,
    /// The JSON object of NIP-01; of an own event the bytes that were signed and pushed.
    pub json: String,
}

/// A page of the events that a relay serves.
#[derive(Debug)]
pub struct Served {
    pub events: Vec<ServedEvent>,
    /// `None`: the filter has no more.
    pub next: Option<Cursor>,
}

/// The number of the events that a relay serves for a filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServedCount {
    pub count: u64,
    /// Of a filter with no condition: every event that the record has got, also one that a newer version has replaced or
    /// that has no content here, which a relay does not serve.
    pub is_about: bool,
}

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
    /// The publications whose events, which the installation signs, are among those that a relay serves.
    own: Arc<[Publication]>,
    /// The same reads as `reader`, for a core of `reader_public`, from whom the engine hides the events of the restricted
    /// kinds (docs/spec/security.md#public-mode).
    whole: Option<Arc<Query>>,
    /// The answers that are given a second time; `None`: each question is read.
    kept: Option<Arc<Kept>>,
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
            own: Arc::default(),
            whole: None,
            kept: None,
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
            whole: self.whole.clone(),
            // the answers of another class of callers
            kept: self.kept.as_ref().map(|kept| Arc::new(kept.beside())),
        }
    }

    /// This core, whose ClickHouse user is `reader_public`, for callers without a token: it hides the paths, and it
    /// sends no limit with a statement, because the profile holds them and refuses each setting. `operator` is the core
    /// of `reader`, which has the rows that the engine hides from this one.
    #[must_use]
    pub fn anonymous(self, operator: &Query) -> Query {
        Query {
            limits_in_profile: true,
            hides_paths: true,
            whole: Some(Arc::new(operator.hiding_paths())),
            ..self
        }
    }

    /// The core that reads every row, with the budget of the request in the settings of each statement. For what the
    /// caller may have of the rows that the engine hides from its own user: the events of a proven party, the word for an
    /// id that is hidden, and a statistic over all events, which names nobody.
    fn whole(&self) -> &Query {
        self.whole.as_deref().unwrap_or(self)
    }

    /// This core, for a process that answers many readers: it keeps the answers that rest on closed insert days alone
    /// (`Query::kept`), with a look at the state of the tables that is `look` old at most: `LOOK`; and what says how
    /// complete a count is.
    #[must_use]
    pub fn keeping(self, look: Duration) -> Query {
        Query {
            kept: Some(Arc::new(Kept::new(look))),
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
        let wait = Wait::of(budget);
        let rows = self.rows(f, newest, after, path, budget, &wait);
        let parts = async { (rows.await, self.matching(budget, &wait).await) };
        self.paged(budget, parts).await
    }

    /// The document of a page, from its two reads: `rows` and `matching`, in turn or each in a slot of its own
    /// (`in_a_slot`), side by side.
    pub async fn paged(
        &self,
        budget: Budget,
        parts: impl Future<Output = (Result<EventsDoc, ReadError>, Result<Option<u64>, ReadError>)>,
    ) -> Result<EventsDoc, ReadError> {
        costed(self, budget, async {
            let (rows, matching) = parts.await;
            let rows = rows?;
            Ok(EventsDoc {
                // the page has its rows, and a number that failed is left out as one that took too long
                matching_at_most: matching.unwrap_or(None),
                ..rows
            })
        })
        .await
    }

    /// The rows that the search of a page matches at most (`matching_at_most` of docs/spec/api.md#search), read beside
    /// `rows` with the same `wait`. `None` for a page of no search, where the wait is over, and where the rows are refused.
    pub async fn matching(&self, budget: Budget, wait: &Wait) -> Result<Option<u64>, ReadError> {
        let read = async {
            let Some(f) = wait.filter().await.filter(|f| f.search.is_some()) else {
                return Ok(None);
            };
            let question = f.search.as_deref().map(Question::parse).transpose()?;
            let reads = walk::Reads::new(self, Plan::Search, budget, question);
            reads.matching_at_most(&f).await
        };
        wait.within(Box::pin(read)).await.unwrap_or(Ok(None))
    }

    /// `events` with no `matching_at_most`, for a caller that asks a number beside it: `wait` tells its reads what the page
    /// says.
    pub async fn rows(
        &self,
        f: &Filter,
        newest: Newest,
        after: Option<&Cursor>,
        path: Option<Path>,
        budget: Budget,
        wait: &Wait,
    ) -> Result<EventsDoc, ReadError> {
        let links = f.link(after);
        // a walk goes on as it began: with no end when its `since` was later than the end that a list had then
        let f = &match after {
            Some(after) if after.is_of(f) => f.clone(),
            _ => f.ending(newest),
        };
        let page = costed(self, budget, async {
            let (fixed, page, f) = &self.admit(f, after)?;
            let question = f.search.as_deref().map(Question::parse).transpose()?;
            let part = match question {
                Some(_) => self.built_part(f).await?,
                None => None,
            };
            let searched_from = part.map(|part| part.from);
            // The filter of the document and of its cursor stays the one of the request: a later page can read the months
            // that are built by then.
            // The rows of a kind that this caller does not get would show in the plan and in the cost.
            let is_open = |kind: &u16| !self.hides(Kind(*kind));
            let read = &Filter {
                since: searched_from.or(f.since),
                kinds: f.kinds.iter().copied().filter(is_open).collect(),
                ..f.clone()
            };
            let mut doc = EventsDoc {
                format: EventsFormat::V1,
                items: None,
                matching_at_most: None,
                searched_from,
                skipped_kinds: self.skipped(f),
                untagged_kinds: Vec::new(),
                restricted_kinds: self.left_out(&f.kinds),
                not_found: None,
                restricted: None,
                missing: Missing::default(),
                marks_to: None,
                until: f.until,
                read_to: None,
                fix: None,
                behind_ms: None,
                page: Page {
                    next: None,
                    plan: first_plan(*fixed, f).as_str().to_owned(),
                    cost: Cost::default(),
                    as_of_ms: self.as_of().await?,
                    links,
                },
            };
            if let Some(word) = no_kind_left(f, &doc.skipped_kinds, &doc.restricted_kinds) {
                doc.missing = Missing(vec![("items".to_owned(), word)]);
                return Ok(doc);
            }
            wait.reads(read.clone());
            doc.untagged_kinds = self.untagged(f, Rest::of(budget)).await?;
            let reads = walk::Reads::new(self, first_plan(*fixed, read), budget, question);
            let page = match fixed {
                Some(Plan::Arrival) => reads.by_arrival(read, *page).await?,
                _ => reads.by_created_at(read, *page, path).await?,
            };
            // a page by arrival has no `created_at` down to which it is whole
            if page.plan != Plan::Arrival {
                doc.read_to = page.next.map(|key| key.at);
                let is_cut = page.items.is_empty() && page.next.is_some();
                doc.fix = is_cut.then(|| walk::fix(f));
            } else {
                // not `as_of_ms`: it stands with the chain that holds the walk, while the other lane stores more
                let newest = self.store.newest_epoch().await?.unwrap_or(0);
                // the last epoch can hold more than the page
                let has_more = |key| page.end.is_some_and(|end| key < end);
                doc.behind_ms = page
                    .next
                    .map(|key| newest.saturating_sub(key.at).max(has_more(key).into()));
            }
            doc.page.plan = page.plan.as_str().to_owned();
            if let Some(not_found) = page.not_found {
                let (not_found, restricted) = self.split_hidden(not_found);
                (doc.not_found, doc.restricted) = (Some(not_found), Some(restricted));
            }
            if let Some(marked) = page.marked {
                doc.marks_to = (marked.to > 0).then(|| date(i32::from(marked.to)));
                doc.missing = self.unknown_of(&page.items, marked);
            }
            let is_empty = after.is_none() && page.items.is_empty() && page.next.is_none();
            match is_empty && !doc.untagged_kinds.is_empty() {
                true => {
                    let word = MissingWord::NotMeasured;
                    doc.missing.0.push(("items".to_owned(), word));
                }
                false => doc.items = Some(page.items),
            }
            doc.page.next = page.next.map(|key| Cursor::after(f, key).to_string());
            Ok(self.give(doc))
        });
        wait.page(page).await
    }

    /// The events of `f`, up to `most`: an answer of `most` says that there are at least so many. A page of a list shows it
    /// beside its rows, with what stands behind it (`behind`), where the exact number (`count`) would read every row of
    /// the filter. `None`: this caller gets no kind of `f`.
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
        if no_kind_left(f, &self.skipped(f), &self.left_out(&f.kinds)).is_some() {
            return Ok(None);
        }
        let reads = walk::Reads::new(self, first_plan(fixed, f), budget, question);
        reads.count_to(&self.open_part(f), most).await.map(Some)
    }

    /// The number of the events of `f` where the statistics say it with what arrived since (docs/spec/api.md#counts), of any
    /// size and with no read of the events. `None`: `f` is not whole days of kinds and no more, or the number would not be
    /// the one of now.
    pub async fn count_days(&self, f: &Filter, budget: Budget) -> Result<Option<u64>, ReadError> {
        let (fixed, _, _) = self.admit(f, None)?;
        if no_kind_left(f, &self.skipped(f), &self.left_out(&f.kinds)).is_some() {
            return Ok(None);
        }
        let reads = walk::Reads::new(self, first_plan(fixed, f), budget, None);
        Box::pin(reads.count_of_days(&self.open_part(f))).await
    }

    /// The events of `f` that a relay serves to `party`, after the cursor `after`, newest first: those stored `full` that no
    /// newer version has replaced, and of the restricted kinds those of which it is a party
    /// (docs/spec/api.md#archive-relay). A short page has a `next`, as a page of `events`; one with more than one event has
    /// at most `bytes`.
    pub async fn served(
        &self,
        f: &Filter,
        party: &Party,
        after: Option<&Cursor>,
        bytes: u64,
        budget: Budget,
    ) -> Result<Served, ReadError> {
        let (_, page, f) = &self.admit(f, after)?;
        let (parts, ranks) = self.parts(f, party).await?;
        let reads = self.reads_served(f, budget).await?;
        // the future of a whole read is large, as in `costed`
        let read = reads.served(&parts, ranks.as_ref(), f.limit, *page, bytes);
        let (events, next) = Box::pin(read).await?;
        Ok(Served {
            events,
            next: next.map(|key| Cursor::after(f, key)),
        })
    }

    /// The number of the events that `served` gives to its end; refused with `422 query-too-broad` when it cannot be
    /// exact inside the budget. With no condition it is the number of `count`, and of the restricted kinds the events of
    /// which `party` is a party.
    pub async fn served_count(
        &self,
        f: &Filter,
        party: &Party,
        budget: Budget,
    ) -> Result<ServedCount, ReadError> {
        let rest = doors::Rest::of(budget);
        let (_, _, f) = &self.admit(f, None)?;
        let (mut parts, ranks) = self.parts(f, party).await?;
        let (open, budget) = match f.is_of_all() {
            true => (self.stored(true, rest).await?, rest.left()),
            false => (None, budget),
        };
        if open.is_some() {
            parts.retain(|part| part.share != Share::Open);
        }
        let reads = self.reads_served(f, budget).await?;
        let exact = Box::pin(reads.served_count(&parts, ranks.as_ref())).await?;
        Ok(ServedCount {
            count: open.unwrap_or(0).saturating_add(exact),
            is_about: open.is_some(),
        })
    }

    /// The `created_at` and the id of the same events, in no order; more than `most` when there are more.
    pub async fn served_ids(
        &self,
        f: &Filter,
        party: &Party,
        most: usize,
        budget: Budget,
    ) -> Result<Vec<(u64, EventId)>, ReadError> {
        let (_, _, f) = &self.admit(f, None)?;
        let (parts, ranks) = self.parts(f, party).await?;
        let reads = self.reads_served(f, budget).await?;
        Box::pin(reads.served_ids(&parts, ranks.as_ref(), most)).await
    }

    /// The parts of `f` for `party`, and the filter of its service keys, whose events the table of own events alone has. A
    /// search finds the kinds of the text index, also where it is read by another field.
    async fn parts(
        &self,
        f: &Filter,
        party: &Party,
    ) -> Result<(Vec<Part>, Option<Filter>), ReadError> {
        let keys = self.service_keys(f).await?;
        let others = f.authors.iter().copied().filter(|a| !keys.contains(a));
        let rest = Filter {
            authors: others.collect(),
            ..f.clone()
        };
        let ranks = (!keys.is_empty()).then(|| Filter {
            authors: keys,
            ..f.clone()
        });
        // with no author left the filter would be of everybody
        if ranks.is_some() && rest.authors.is_empty() {
            return Ok((Vec::new(), ranks));
        }
        let mut parts = party.parts(&rest);
        if f.search.is_some() && parts.iter().any(|part| part.share != Share::Open) {
            let index = self.text_index().await?;
            let is_held = |kind: &u16| {
                index
                    .as_ref()
                    .is_some_and(|i| i.kinds.contains(Kind(*kind)))
            };
            for part in parts.iter_mut().filter(|part| part.share != Share::Open) {
                part.filter.kinds.retain(is_held);
            }
            parts.retain(|part| part.share == Share::Open || !part.filter.kinds.is_empty());
        }
        Ok((parts, ranks))
    }

    async fn reads_served(&self, f: &Filter, budget: Budget) -> Result<walk::Reads<'_>, ReadError> {
        let question = self.question(f).await?;
        let plan = first_plan(plan::fixed(f), f);
        Ok(walk::Reads::new(self, plan, budget, question))
    }

    /// Whether the installation stores no kind of `f` in full and signs no event of `f`, so that a relay has nothing to
    /// serve for it.
    pub async fn serves_none(&self, f: &Filter) -> Result<bool, ReadError> {
        Ok(self.stores_none_whole(f) && self.signs_none(f).await?)
    }

    /// Whether the installation stores no kind of `f` in full, by its configuration alone.
    pub fn stores_none_whole(&self, f: &Filter) -> bool {
        let is_full = |k: &u16| self.kinds.level(Kind(*k)) == Level::Full;
        !f.kinds.is_empty() && !f.kinds.iter().any(is_full)
    }

    /// The key that signs the events of the monitor; `None` while there are none to serve.
    pub async fn own_key(&self) -> Result<Option<PubKey>, ReadError> {
        if !self.own.contains(&Publication::Nip66) {
            return Ok(None);
        }
        let signer = self.coordination.lock().await.own_signer().await?;
        Ok(signer.map(PubKey))
    }

    /// Whether there are NIP-85 events of this installation to serve.
    pub async fn serves_ranks(&self) -> Result<bool, ReadError> {
        let ranks = Publication::Nip85;
        Ok(self.own.contains(&ranks) && self.coordination.lock().await.has_own(ranks).await?)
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
        self.skipped_of(&f.kinds)
    }

    /// Those of `kinds` that the installation stores at `skip`.
    pub(crate) fn skipped_of(&self, kinds: &[u16]) -> Vec<u16> {
        let is_skipped = |k: &u16| self.kinds.level(Kind(*k)) == Level::Skip;
        kinds.iter().copied().filter(is_skipped).collect()
    }

    /// The time of the data for a page whose document is of a cut and has no `as_of_ms`: up to when the record is whole,
    /// 0 before the first epoch of collect.
    pub async fn data_time(&self) -> Result<i64, ReadError> {
        self.as_of().await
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

    /// The epochs that collect has acknowledged, with its new events after the insert day `day`.
    async fn acknowledged(&self, day: u16) -> Result<Acknowledged, ReadError> {
        Ok(self.coordination.lock().await.acknowledged(day).await?)
    }

    /// Whether one of `locators` can still have the rows of events that a prune removed: until maintain has rebuilt it
    /// (docs/spec/data.md#prune). `left`: the time of the request.
    async fn has_removed(&self, locators: &[Locator], left: Duration) -> Result<bool, ReadError> {
        if locators.is_empty() {
            return Ok(false);
        }
        // a prune queues the rebuilds after its deletes, before the end of its row
        let sql = "SELECT count() > 0 FROM bigbrotr.prune_log FINAL WHERE state = 'running'";
        let reading = self.store.reading().within(left);
        let is_running = reading.query(&self.target.statement(sql));
        let is_running: bool = is_running.fetch_one().await.map_err(|source| {
            ReadError::Store(bigbrotr_store::Error::ClickHouse {
                at: "read the running prunes".to_owned(),
                source,
            })
        })?;
        Ok(is_running || self.coordination.lock().await.is_queued(locators).await?)
    }

    /// Whether a prune has ever removed events: what the writers have counted then has more than the record.
    async fn has_pruned(&self, left: Duration) -> Result<bool, ReadError> {
        let sql = "SELECT count() > 0 FROM bigbrotr.prune_log FINAL WHERE what != 'level' AND has(tables, 'events')";
        let reading = self.store.reading().within(left);
        let found = reading.query(&self.target.statement(sql));
        found.fetch_one().await.map_err(|source| {
            ReadError::Store(bigbrotr_store::Error::ClickHouse {
                at: "read the prunes".to_owned(),
                source,
            })
        })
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

    /// The `SETTINGS` clause `of` a statement; none for a user whose profile holds the limits, for it refuses a setting.
    fn settings(&self, of: &'static str) -> &'static str {
        if self.limits_in_profile { "" } else { of }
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

/// The plan of a request before its path is chosen.
fn first_plan(fixed: Option<Plan>, f: &Filter) -> Plan {
    fixed.unwrap_or_else(|| {
        let first = plan::paths(f).into_iter().next();
        first.map_or(Plan::ByTime, |path| path.main.plan())
    })
}

/// The word when every kind that `f` asks for is `skipped`, or `restricted` for the caller: an empty answer would read as
/// "none exist".
fn no_kind_left(f: &Filter, skipped: &[u16], restricted: &[u16]) -> Option<MissingWord> {
    let is_out = |kind: &u16| skipped.contains(kind) || restricted.contains(kind);
    if f.kinds.is_empty() || !f.kinds.iter().all(is_out) {
        return None;
    }
    Some(match restricted.is_empty() {
        true => MissingWord::NotCollected,
        false => MissingWord::RestrictedKind,
    })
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
