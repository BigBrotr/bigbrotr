//! The archive relay (docs/spec/api.md#archive-relay): a read-only Nostr relay at one path of the listener of serve,
//! over the same query core and the same access check as HTTP. `connect` is the route: the upgrade, the NIP-11 document
//! (`nip11`), and the places of the connections. `session` runs one connection, `frame` holds its messages, `history` the
//! stored events of a `REQ`, `sync` the sessions of NIP-77 and `auth` the proof of NIP-42.

mod auth;
mod frame;
mod history;
mod nip11;
mod session;
mod sync;
mod tail;

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_net::neg::{Caps, RECORD, ServerSet};
use bigbrotr_query::{Budget, Filter, Party, Query, ReadError};
use hyper_util::rt::TokioIo;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;

use crate::access::Ticket;
use crate::http::{App, Client, Open, Pages, Peer, Problem};
use frame::{Reason, reason};

/// The path of the relay interface.
pub(crate) const PATH: &str = "/relay";
/// A client whose address holds all its connections tries again after this (start value).
const PLACES_RETRY_S: u32 = 60;

/// `pages` with the relay beside them.
pub(crate) fn mount(pages: Pages) -> Pages {
    pages.public(PATH, any(connect))
}

/// The limits of the relay interface (start values, docs/spec/config.md#constants).
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The connections of one client address.
    pub per_address: usize,
    /// Those of all clients: fewer than the listener takes, so the pages answer beside a full relay.
    pub connections: usize,
    /// The subscriptions of one connection, with the reads that wait.
    pub subscriptions: usize,
    /// The sessions of NIP-77, and the records of one.
    pub sessions: Caps,
    /// The sessions of one client address.
    pub sessions_per_address: usize,
    /// The reads at once that take a whole floor set (docs/spec/nip85.md#serve), and how long one waits for its place.
    pub floor_sets: usize,
    pub floor_set_wait: Duration,
    /// Such an answer ends when its client has not taken a page of it in this time: it holds one of few places.
    pub floor_set_page: Duration,
    /// A connection to a `private` installation that has proven nothing ends after this: a person may have to allow it.
    pub auth_time: Duration,
}

impl Limits {
    /// `START` with `bytes` of memory for the records of the NIP-77 sessions.
    pub fn with_sessions_in(bytes: u64) -> Limits {
        let records = usize::try_from(bytes).unwrap_or(usize::MAX) / RECORD;
        let sessions = Caps {
            in_memory: records,
            ..Caps::START
        };
        Limits {
            sessions,
            ..Limits::START
        }
    }

    pub const START: Limits = Limits {
        per_address: 8,
        connections: 256,
        subscriptions: 20,
        sessions: Caps::START,
        sessions_per_address: 4,
        floor_sets: 2,
        floor_set_wait: Duration::from_secs(10),
        floor_set_page: Duration::from_secs(30),
        auth_time: Duration::from_secs(120),
    };
}

/// What the configuration says of the relay interface.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// `[serve] url`: where clients reach it.
    pub url: Option<RelayUrl>,
}

/// The relay interface of one serve.
pub(crate) struct Relay {
    settings: Settings,
    limits: Limits,
    places: Places,
    syncs: ServerSet,
    sync_places: Places,
    floor_sets: Arc<Semaphore>,
    /// The connections so far, for the number of each.
    conns: AtomicU64,
    document: nip11::Kept,
    tail: tail::Tail,
    /// Turns true at the stop of serve. Each session holds a receiver to its end.
    stop: watch::Sender<bool>,
}

impl Default for Relay {
    fn default() -> Relay {
        Relay::new(Settings::default(), Limits::START)
    }
}

impl Relay {
    pub(crate) fn new(settings: Settings, limits: Limits) -> Relay {
        Relay {
            settings,
            places: Places::default(),
            syncs: ServerSet::new(limits.sessions),
            sync_places: Places::default(),
            floor_sets: Arc::new(Semaphore::new(limits.floor_sets)),
            conns: AtomicU64::new(0),
            limits,
            document: nip11::Kept::default(),
            tail: tail::Tail::default(),
            stop: watch::Sender::new(false),
        }
    }

    /// Where clients reach it, when the file says so.
    fn url(&self) -> Option<&RelayUrl> {
        self.settings.url.as_ref()
    }

    /// Ends every connection with a close, and waits for them.
    pub(crate) async fn stop(&self) {
        self.stop.send_replace(true);
        self.stop.closed().await;
    }
}

/// What each client address holds of something of which it gets a few.
#[derive(Clone, Default)]
struct Places(Arc<Mutex<HashMap<IpAddr, usize>>>);

/// One of them, until it drops.
struct Place {
    of: IpAddr,
    places: Places,
}

impl Places {
    fn of(&self) -> MutexGuard<'_, HashMap<IpAddr, usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn all(&self) -> usize {
        self.of().values().sum()
    }

    /// One more for `address`, which gets at most `most`.
    fn take(&self, address: IpAddr, most: usize) -> Option<Place> {
        let mut of = self.of();
        let held = of.get(&address).copied().unwrap_or(0);
        if held >= most {
            return None;
        }
        of.insert(address, held + 1);
        Some(Place {
            of: address,
            places: self.clone(),
        })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut of = self.places.of();
        if let Some(n) = of.get_mut(&self.of) {
            *n -= 1;
            if *n == 0 {
                of.remove(&self.of);
            }
        }
    }
}

/// Who a connection reads as, and where it comes from.
#[derive(Clone)]
struct Reader {
    app: Arc<App>,
    /// `None`: nobody, who reads in `public` mode alone.
    ticket: Option<Ticket>,
    /// The keys that the connection has proven: the events of a restricted kind go to a party of them.
    party: Party,
    address: IpAddr,
}

impl Reader {
    /// Refuses a client that has to prove a key first.
    fn is_known(&self) -> Result<(), Reason> {
        let caller = self.app.caller(self.ticket.as_ref(), self.address);
        caller.map(drop).map_err(|e| reason(&e))
    }

    /// Refuses, by the words of `filters` alone and before any read, what no answer may be about yet: everything until the
    /// client is known, and a message that names a restricted kind until it has proven a key. A refusal that looked at the
    /// record would say what is there. A filter whose kinds are all stored without their content needs no key: `admit`
    /// refuses it for everybody.
    fn may_ask(&self, filters: &[Filter]) -> Result<(), Reason> {
        self.is_known()?;
        let mut kinds: Vec<u16> = filters
            .iter()
            .filter(|filter| !self.app.stores_none_whole(filter))
            .flat_map(|filter| self.party.withheld(filter))
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        if kinds.is_empty() {
            return Ok(());
        }
        let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
        Err(Reason::new(&format!(
            "auth-required: an event of kind {} goes only to its author and to the keys of its p tags; answer the AUTH \
             challenge of this connection and ask again",
            kinds.join(", ")
        )))
    }

    /// Refuses a filter whose every kind the installation keeps without its content.
    async fn admit(&self, filters: impl Iterator<Item = &Filter>) -> Result<(), Reason> {
        for filter in filters {
            if self.app.serves_none(filter).await.map_err(|e| reason(&e))? {
                return Err(Reason::new("unsupported: not stored in full here"));
            }
        }
        Ok(())
    }

    /// A place among the reads of a whole floor set, until it drops.
    async fn floor_set(&self) -> Result<OwnedSemaphorePermit, Reason> {
        let relay = self.app.relay();
        let wait = relay.limits.floor_set_wait;
        let place = Arc::clone(&relay.floor_sets).acquire_owned();
        // the semaphore is never closed, so the one failure is the time
        let place = timeout(wait, place).await.ok().and_then(Result::ok);
        place.ok_or_else(|| Reason {
            wait_ms: Some(u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)),
            ..Reason::new("rate-limited: floor set busy")
        })
    }

    /// The place of a read that has every event of `filters`, whatever their `limit`: a `COUNT` or a set of NIP-77.
    async fn floor_set_of(
        &self,
        filters: &[Filter],
    ) -> Result<Option<OwnedSemaphorePermit>, Reason> {
        for filter in filters {
            let reads = self.app.floor_set(filter).await.map_err(|e| reason(&e))?;
            if reads.is_some() {
                return self.floor_set().await.map(Some);
            }
        }
        Ok(None)
    }

    /// One read as one request of HTTP: with the token as it stands now, in the queue of its class, under its quotas and
    /// its budget. The place among the requests at once of its address goes with the answer, to the client.
    async fn ask<T>(
        &self,
        read: impl AsyncFnOnce(&Query, Budget) -> Result<T, ReadError>,
    ) -> Result<(T, Option<Open>), Problem> {
        let caller = self.app.caller(self.ticket.as_ref(), self.address)?;
        caller.enter().await?;
        let read = read(caller.query(), caller.budget());
        let answer = caller.rows().over(read).await;
        let (_, open) = caller.leave();
        Ok((answer?, open))
    }

    /// The same for a work over `records` in memory that takes a core for some time: it has a slot of its class, and the
    /// records count as rows.
    async fn work<T: Send + 'static>(
        &self,
        records: u64,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<(T, Option<Open>), Problem> {
        let caller = self.app.caller(self.ticket.as_ref(), self.address)?;
        caller.enter().await?;
        caller.rows().add(records);
        let done = tokio::task::spawn_blocking(work).await;
        let (_, open) = caller.leave();
        Ok((done.map_err(|_| Problem::internal())?, open))
    }
}

/// The route: a WebSocket, the NIP-11 document, or what this address is. The front layer has refused a wrong token and
/// lets a client with none through, for it can prove a key later (NIP-42).
async fn connect(State(app): State<Arc<App>>, mut request: Request) -> Response {
    if request.method() == Method::OPTIONS {
        return nip11::share(StatusCode::NO_CONTENT.into_response());
    }
    let Some(key) = asked_key(request.method(), request.headers()) else {
        if nip11::is_asked(request.headers()) {
            return match nip11::document(&app).await {
                Ok(document) => nip11::share(document),
                Err(problem) => nip11::share(problem.into_response()),
            };
        }
        let what = "this is a Nostr relay: open it with a Nostr client, over WebSocket";
        let mut response = Problem::http(StatusCode::UPGRADE_REQUIRED, what).into_response();
        let websocket = HeaderValue::from_static("websocket");
        response.headers_mut().insert(header::UPGRADE, websocket);
        return response;
    };
    let extensions = request.extensions();
    let (client, peer) = (extensions.get::<Client>(), extensions.get::<Peer>());
    let Some((client, peer)) = client.copied().zip(peer.cloned()) else {
        return Problem::internal().into_response();
    };
    let relay = app.relay();
    if relay.places.all() >= relay.limits.connections {
        return Problem::busy().into_response();
    }
    let most = relay.limits.per_address;
    let Some(place) = relay.places.take(client.address, most) else {
        return Problem::connections_of_address(most, PLACES_RETRY_S).into_response();
    };
    let reader = Reader {
        ticket: app.access.ticket(request.headers()),
        party: Party::default(),
        address: client.address,
        app: Arc::clone(&app),
    };
    let upgrade = hyper::upgrade::on(&mut request);
    let stop = relay.stop.subscribe();
    let conn = relay.conns.fetch_add(1, Ordering::Relaxed);
    tokio::spawn(async move {
        // The connection has no deadline of its own while serve works on it, and the session has one.
        let (_place, _answering) = (place, peer.answering());
        if let Ok(upgraded) = upgrade.await {
            session::run(TokioIo::new(upgraded), reader, conn, stop).await;
        }
    });
    let headers = [
        (header::CONNECTION, HeaderValue::from_static("upgrade")),
        (header::UPGRADE, HeaderValue::from_static("websocket")),
    ];
    let accept = [(header::SEC_WEBSOCKET_ACCEPT, derive_accept_key(&key))];
    (StatusCode::SWITCHING_PROTOCOLS, headers, accept).into_response()
}

/// The key of a request that asks for a WebSocket (RFC 6455, 4.2.1); `None` for any other.
fn asked_key(method: &Method, headers: &HeaderMap) -> Option<Vec<u8>> {
    let names = |name: header::HeaderName, value: &str| {
        let lines = headers.get_all(name).iter();
        let mut parts = lines
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','));
        parts.any(|part| part.trim().eq_ignore_ascii_case(value))
    };
    let is_asked = method == Method::GET
        && names(header::UPGRADE, "websocket")
        && names(header::CONNECTION, "upgrade")
        && names(header::SEC_WEBSOCKET_VERSION, "13");
    let key = headers.get(header::SEC_WEBSOCKET_KEY)?.as_bytes();
    // 16 bytes in base64
    (is_asked && key.len() == 24).then(|| key.to_vec())
}
