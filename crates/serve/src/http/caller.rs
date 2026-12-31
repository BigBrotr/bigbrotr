//! The access check (docs/spec/api.md#access). The front layer turns each request into its caller before any route
//! matches, and a handler that reads takes the `Caller`: the query core as the ClickHouse user of this caller, which
//! gives a secret relay path to an `ops` token alone. To take it is to enter the queue of the class of the caller, under
//! its quotas (`share`).

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::{FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{CallerLimits, SearchSurface, StatusDoc};
use bigbrotr_query::live::{Arrivals, Lane, Position};
use bigbrotr_query::{Budget, Filter, Installation, Query, ReadError, RowCount, meta};

use super::client::{Client, Trust};
use super::origins::Operator;
use super::problem::Problem;
use super::share::{Limits, Open, Pass, SecondSlot, Shares, Standing};
use crate::access::{Access, Holder, Ticket};
use crate::metrics::ServeMetrics;
use crate::rank_from::RankFrom;
use crate::relay::{self, Relay};
use crate::settings::Origin;
use crate::tokens::Scope;
use crate::web::Reader;

/// The state of the surfaces: who may ask, and a query core for each class of caller. It gives no core by itself; a
/// handler gets one from its `Caller`.
pub struct App {
    pub access: Access,
    /// As `reader`, with the relay paths as they are.
    ops: Arc<Query>,
    /// As `reader`, without the secret relay paths.
    read: Arc<Query>,
    /// As `reader_public`; `None` in `private` mode, in which nobody asks without a token.
    anonymous: Option<Arc<Query>>,
    /// What this serve is and runs with, for the resources about the installation.
    pub installation: Installation,
    requests: AtomicU64,
    trust: Trust,
    /// `[serve] allowed_origins`.
    origins: Vec<Origin>,
    shares: Arc<Shares>,
    relay: Relay,
    metrics: ServeMetrics,
    pub(crate) rank_from: RankFrom,
}

impl App {
    /// `private` mode. `operator` reads as `reader`.
    pub fn private(access: Access, operator: Query, installation: Installation) -> App {
        let ops = Arc::new(operator);
        App {
            access,
            installation,
            requests: AtomicU64::new(0),
            read: Arc::new(ops.hiding_paths()),
            rank_from: RankFrom::new(Arc::clone(&ops), 0),
            ops,
            anonymous: None,
            trust: Trust::default(),
            origins: Vec::new(),
            shares: Arc::new(Shares::new(Limits::START)),
            relay: Relay::default(),
            metrics: ServeMetrics::default(),
        }
    }

    /// `public` mode. `anonymous` reads as `reader_public`, the user of every request without a token.
    pub fn public(
        access: Access,
        operator: Query,
        anonymous: Query,
        installation: Installation,
    ) -> App {
        App {
            anonymous: Some(Arc::new(anonymous.anonymous(&operator))),
            ..App::private(access, operator, installation)
        }
    }

    /// The requests since the start, also the refused ones.
    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }

    /// `bigbrotr.status/1` of now. With ClickHouse down it has no count of sightings and no open prune, and all the rest.
    pub(crate) async fn status(&self) -> Result<StatusDoc, ReadError> {
        let (status, sightings, prune) = tokio::join!(
            self.installation.status(),
            self.ops.sightings(),
            self.ops.open_prune()
        );
        status.map(|doc| StatusDoc {
            sightings,
            prune,
            ..doc
        })
    }

    pub(super) fn count(&self) {
        self.requests.fetch_add(1, Ordering::Relaxed);
    }

    /// The peers whose forwarded headers count. None without this.
    #[must_use]
    pub fn trusting(self, trust: Trust) -> App {
        App { trust, ..self }
    }

    /// The memory of the graph of `/v1/rank?from=`, in bytes. None without this.
    #[must_use]
    pub fn walking(self, bound: u64) -> App {
        App {
            rank_from: RankFrom::new(Arc::clone(&self.ops), bound),
            ..self
        }
    }

    /// The origins whose pages may send a token or a cookie. None without this.
    #[must_use]
    pub fn allowing(self, origins: Vec<Origin>) -> App {
        App { origins, ..self }
    }

    pub(super) fn lists(&self, origin: &HeaderValue) -> bool {
        self.origins
            .iter()
            .any(|listed| listed.as_str().as_bytes() == origin.as_bytes())
    }

    /// Whether a request with no token is one of an anonymous reader.
    pub(crate) fn is_public(&self) -> bool {
        self.anonymous.is_some()
    }

    /// Other limits than `Limits::START`.
    #[must_use]
    pub fn limited(self, limits: Limits) -> App {
        App {
            shares: Arc::new(Shares::new(limits)),
            ..self
        }
    }

    /// The settings and the limits of the archive relay, in place of the start values with no `url`.
    #[must_use]
    pub fn relaying(self, settings: relay::Settings, limits: relay::Limits) -> App {
        App {
            relay: Relay::new(settings, limits),
            ..self
        }
    }

    pub(crate) fn relay(&self) -> &Relay {
        &self.relay
    }

    /// The metrics of the registry that is served.
    #[must_use]
    pub fn measured(self, metrics: ServeMetrics) -> App {
        App { metrics, ..self }
    }

    pub(crate) fn metrics(&self) -> &ServeMetrics {
        &self.metrics
    }

    /// Ends the connections of the archive relay, at the stop of serve: they are no requests that end by themselves.
    pub async fn stop_relay(&self) {
        self.relay.stop().await;
    }

    /// Whether a relay has nothing to serve for `filter`, whatever is stored later.
    pub(crate) async fn serves_none(&self, filter: &Filter) -> Result<bool, Problem> {
        Ok(self.read.serves_none(filter).await?)
    }

    /// Whether no kind of `filter` is stored in full: then nobody gets an event of it, with any key.
    pub(crate) fn stores_none_whole(&self, filter: &Filter) -> bool {
        self.read.stores_none_whole(filter)
    }

    pub(crate) async fn arrivals_end(&self, lane: Lane) -> Result<Position, Problem> {
        Ok(self.read.arrivals_end(lane).await?)
    }

    /// `Query::arrived`, for the one walker of serve: a read of its own, under no quota of a client.
    pub(crate) async fn arrived(
        &self,
        lane: Lane,
        since: impl FnOnce() -> Option<u64>,
        after: Position,
        bytes: u64,
    ) -> Result<Arrivals, Problem> {
        let read = self
            .read
            .arrived(lane, since, after, bytes, Budget::OPERATOR);
        Ok(read.await?)
    }

    /// The key that signs the own events.
    pub(crate) async fn own_key(&self) -> Result<Option<PubKey>, Problem> {
        Ok(self.read.own_key().await?)
    }

    /// Whether there are NIP-85 events of this installation to serve.
    pub(crate) async fn serves_ranks(&self) -> Result<bool, Problem> {
        Ok(self.read.serves_ranks().await?)
    }

    /// `Query::is_of_floor_set`: by the filter alone, so for every reader the same.
    pub(crate) async fn is_of_floor_set(&self, filter: &Filter) -> Result<bool, Problem> {
        Ok(self.read.is_of_floor_set(filter).await?)
    }

    pub(crate) async fn has_search(&self) -> Result<bool, Problem> {
        Ok(self.read.search_state().await?.surface != SearchSurface::Disabled)
    }

    pub(crate) fn limits(&self) -> Limits {
        self.shares.limits()
    }

    /// The client of a request from `peer`.
    pub(super) fn client(&self, peer: IpAddr, headers: &HeaderMap) -> Client {
        self.trust.client(peer, headers)
    }

    /// One more try at the login from `address`: `429` over its limit.
    pub(crate) fn try_login(&self, address: IpAddr) -> Result<(), Problem> {
        self.shares.log_in(address)
    }

    /// The caller of a request from `address` at `now_s`. `None`: a request without a token in `private` mode, for a path
    /// that `is_open` to everybody.
    pub(super) fn admit(
        &self,
        headers: &HeaderMap,
        is_open: bool,
        address: IpAddr,
        now_s: u64,
    ) -> Result<Option<Caller>, Problem> {
        let holder = self.access.holder(headers, now_s)?;
        match self.caller_of(holder, address) {
            None if !is_open => Err(Problem::token_required()),
            caller => Ok(caller),
        }
    }

    /// The caller of one read of a connection of the archive relay, which showed `ticket` at its start.
    pub(crate) fn caller(
        &self,
        ticket: Option<&Ticket>,
        address: IpAddr,
    ) -> Result<Caller, Problem> {
        let holder = match ticket {
            Some(ticket) => {
                let holder = self.access.renewed(ticket);
                Some(holder.ok_or_else(Problem::token_required)?)
            }
            None => None,
        };
        let caller = self.caller_of(holder, address);
        caller.ok_or_else(Problem::token_required)
    }

    /// The one rule of who asks: a token reads as `reader`, nobody as `reader_public` in `public` mode alone.
    fn caller_of(&self, holder: Option<Holder>, address: IpAddr) -> Option<Caller> {
        let public = self.is_public();
        let visit = Arc::new(Visit {
            shares: Arc::clone(&self.shares),
            address,
            rows: RowCount::new(budget(holder.is_some()).max_rows_to_read),
            pass: Mutex::default(),
            second_slot: SecondSlot::default(),
        });
        let (query, reader) = match (&holder, &self.anonymous) {
            (Some(holder), _) => {
                let ops = holder.scope == Scope::Ops;
                let query = if ops { &self.ops } else { &self.read };
                (query, Reader::Token { public, ops })
            }
            (None, Some(query)) => (query, Reader::Visitor),
            (None, None) => return None,
        };
        Some(Caller {
            query: Arc::clone(query),
            holder,
            reader,
            visit,
        })
    }

    /// The reader of a page for a request that has no caller.
    pub(super) fn nobody(&self) -> Reader {
        if self.is_public() {
            Reader::Visitor
        } else {
            Reader::Stranger
        }
    }
}

/// Who asks, as an extractor: a handler that takes it runs only for a request that may read. In `private` mode that is
/// one with a token.
#[derive(Clone)]
pub struct Caller {
    /// `None`: an anonymous request in `public` mode.
    holder: Option<Holder>,
    query: Arc<Query>,
    reader: Reader,
    visit: Arc<Visit>,
}

/// One request while it is answered. The clones of its `Caller` share it.
struct Visit {
    shares: Arc<Shares>,
    address: IpAddr,
    rows: RowCount,
    pass: Mutex<Option<Pass>>,
    second_slot: SecondSlot,
}

impl Visit {
    fn pass(&self) -> MutexGuard<'_, Option<Pass>> {
        self.pass.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Caller {
    /// The query core for this caller: its ClickHouse user, and the form in which it gets the relay paths.
    pub fn query(&self) -> &Query {
        &self.query
    }

    /// The budget of one request of this caller (docs/spec/api.md#budget).
    pub fn budget(&self) -> Budget {
        self.visit.shares.budget(self.has_token())
    }

    /// The limits that the documents of this caller name; a token has no limit of requests at once.
    pub fn limits(&self) -> CallerLimits {
        let (per_minute, at_once) = match &self.holder {
            Some(holder) => (holder.rows_per_minute, None),
            None => {
                let (rows, open) = self.visit.shares.of_address();
                (Some(rows), u32::try_from(open).ok())
            }
        };
        meta::limits(self.budget(), per_minute, at_once)
    }

    /// The reader of a page for this caller.
    pub fn reader(&self) -> Reader {
        self.reader
    }

    /// Enters the queue of its class, once for a request. The slot is free again when its reads end (`leave`).
    pub(crate) async fn enter(&self) -> Result<(), Problem> {
        if self.visit.pass().is_some() {
            return Ok(());
        }
        let (visit, holder) = (&self.visit, self.holder.as_ref());
        let pass = visit
            .shares
            .enter(holder, visit.address, visit.rows.clone())
            .await?;
        *visit.pass() = Some(pass);
        Ok(())
    }

    /// The results of two reads of this request (`Shares::both`).
    pub(crate) fn both<A, B>(
        &self,
        first: impl Future<Output = A>,
        second: impl Future<Output = B>,
    ) -> impl Future<Output = (A, B)> {
        // on the heap: a page holds both reads
        let (first, second) = (Box::pin(first), Box::pin(second));
        self.visit
            .shares
            .both(self.has_token(), &self.visit.second_slot, first, second)
    }

    /// Takes a place among the requests at once of its address, and no slot (`Unread`).
    fn hold(&self) -> Result<(), Problem> {
        let (visit, holder) = (&self.visit, self.holder.as_ref());
        let pass = visit
            .shares
            .open(holder, visit.address, visit.rows.clone())?;
        *visit.pass() = Some(pass);
        Ok(())
    }

    /// The count of the rows of this request.
    pub(crate) fn rows(&self) -> &RowCount {
        &self.visit.rows
    }

    /// The right of this request to read, for an answer that still reads when its handler is done.
    pub(super) fn take_pass(&self) -> Option<Pass> {
        self.visit.pass().take()
    }

    /// Ends the reads of this request. The quota of its token after them, if it has one, and its place among the
    /// requests of its address, which the answer keeps.
    pub(crate) fn leave(&self) -> (Option<Standing>, Option<Open>) {
        let open = self.visit.pass().take().and_then(Pass::end);
        let holder = self.holder.as_ref();
        (holder.and_then(|h| self.visit.shares.of_token(h)), open)
    }

    fn has_token(&self) -> bool {
        self.holder.is_some()
    }

    /// Whether the token opens the operator resources.
    pub fn is_ops(&self) -> bool {
        self.holder.as_ref().is_some_and(|h| h.scope == Scope::Ops)
    }

    /// The name of the token, for the log.
    pub(super) fn name(&self) -> Option<&str> {
        self.holder.as_ref().map(|h| h.name.as_str())
    }
}

fn budget(has_token: bool) -> Budget {
    if has_token {
        Budget::OPERATOR
    } else {
        Budget::ANONYMOUS
    }
}

impl<S: Sync> FromRequestParts<S> for Caller {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Caller, Problem> {
        let caller = parts.extensions.get::<Caller>().cloned();
        let caller = caller.ok_or_else(Problem::token_required)?;
        caller.enter().await?;
        Ok(caller)
    }
}

/// For a handler with a large answer that reads no table: serve holds the answer until its client has read it, so the
/// request is one of those at once of its address, as one that reads.
pub(crate) struct Unread;

impl<S: Sync> FromRequestParts<S> for Unread {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Unread, Problem> {
        let caller = parts.extensions.get::<Caller>();
        caller.ok_or_else(Problem::token_required)?.hold()?;
        Ok(Unread)
    }
}

/// Around every route that is marked `ops`: a token with that scope, or the problem that says what is missing. Nobody
/// keeps an answer of such a route.
pub(super) async fn ops_only(request: Request, next: Next) -> Response {
    let mut response = match request.extensions().get::<Caller>() {
        Some(caller) if caller.is_ops() => next.run(request).await,
        Some(caller) if caller.has_token() => Problem::token_scope().into_response(),
        _ => Problem::token_required().into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.extensions_mut().insert(Operator);
    response
}
