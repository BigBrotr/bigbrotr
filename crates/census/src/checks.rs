//! The checks of a round (docs/spec/census.md#checks, #cadence, #pace): `open` + `read`, the `nip11` checks that go with
//! them, and the checks of a 6 h cadence (`periodic`): which relays are due, the budget that the census shares with
//! collect (docs/spec/collect.md#limits) and its own part of it (`part`), the pause of a refused answer, and the check
//! itself on a fresh connection. A round holds its rows until it ends; `cycle` stores them with the round.
//!
//! Budget, before each dial, in the turn of the host (`Net::turn`), so the facts are those of the dial, not those of a
//! wait before it: the budget and the pause of the host from `Coordination::host`, read anew, so the connections of
//! collect count; the budget of the relay from its `relay_status` row; then `Coordination::count_connection`, the
//! instant of the check (`at`). A host or relay whose budget is spent waits: the check is late, the relay is due again
//! in the next round, and no row is written. So is a check whose dial the table of the process would hold
//! (`Turn::open`). A paused host gets `skip` `monitor` rows. A refused answer pauses the host in the table of the
//! process and in PostgreSQL, for both roles.
//!
//! The `nip11` check of a relay is a connection of its own, in a turn `HOST_GAP` after the open of the relay's check,
//! with the same budget at its own time. So is each redirect of it, in a turn of the host that it leads to. A `GET` or
//! a redirect with no budget left waits for the next check of the relay.
//!
//! A check starts at its own point of the round (`Checks::round`), so the census opens no crowd of connections, and two
//! installations do not check one relay in the same second (`installation`). On a host with many relays the points are
//! of the host, and the relay with the oldest check stands first in its line (docs/spec/census.md#host-part).
//!
//! A check runs in the round of its `at`: one that would start at or after the end of its round does not start in it.
//! It is late, as with a spent budget, so the evidence of a round never holds a time of the next one. A `GET` goes with the
//! check that it follows, also past that end: it is no evidence. Its redirects and a handshake have until `REDIRECT_MS`
//! after it.
//!
//! The day counters of the relay (docs/spec/collect.md#limits, the refusal measure): each `REQ` that a check sends
//! counts as a request, each refused answer as a refusal by its answer, in memory until the next tick
//! (`Net::write_asks`). The subscriptions of the discovery and the comparisons of the alias test count there too.
//!
//! Hostile relays: an open, a read, a `GET` and a handshake each end at their timeout (10 s), a resolution at its own
//! (5 s), a message is read up to `MESSAGE_MAX` and a document up to `DOCUMENT_MAX`, and a relay text never enters a
//! log.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::poll_fn;
use std::net::{IpAddr, Ipv6Addr};
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::pace::{
    self, HOST_CONNS, HostPlan, LIVE_OPEN_READ_MS, OPEN_READ_MS, OPEN_READ_S, OwnHosts, RELAY_CONNS,
};
use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::retry;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{RelayId, unix_ms};
use bigbrotr_net::addr::{
    Clock, Counting, Kind, LIVE_ONLY, LIVE_PER_HOST, LIVE_PER_RELAY, Part, RequestSlot, Table,
};
use bigbrotr_net::dial::{self, Guard, Kept, Resolve, Socket};
use bigbrotr_net::fetch::{DOCUMENT_MAX, Fail, Fetch, Fetched, HttpUrl, NIP11, NotFollowed, Step};
use bigbrotr_net::msg::{ClientMsg, Filter};
use bigbrotr_net::validate::READ_TIMEOUT;
use bigbrotr_store::Store;
use bigbrotr_store::census_reads::{CensusRelay, DocVersion, Periodic};
use bigbrotr_store::chain;
use bigbrotr_store::coordination::{Coordination, RelayLookup, UrlRow};
use bigbrotr_store::pg::rows::relay_status::{RelayStatus, Socket as SocketState};
use bigbrotr_store::writer::{CertRow, CheckKind, CheckRow};
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, SinkExt, StreamExt};
use tokio::sync::{Semaphore, SemaphorePermit, watch};
use tokio::task::unconstrained;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::Error;
use crate::canary;
use crate::cycle::SLICE_MS;
use crate::documents::{Documents, Found};
use crate::epochs::Contents;
use crate::hold::{self, Content, Ended, Hold, Waited};
use crate::installation::Installation;
use crate::monitor::{self, Check, Document, NoDocument, Open, Read, ReadEnd, Reader, Subject};
use crate::nip11::{self, Bad};
use crate::offset::Offsets;
use crate::own::Monitor;
use crate::pacer::Pacer;
use crate::part::{Parts, Share, Unit, Use};
use crate::places::{Editions, Looked, Places};
use crate::probe::Probes;

mod periodic;
use periodic::OfHost;

/// A `dormant` relay with no `recheck_at`: once a day (docs/spec/census.md#cadence).
pub const DORMANT_MS: i64 = 86_400_000;
/// Parallel checks on clearnet (start value, docs/spec/census.md#pace, rule 5).
pub const PARALLEL: usize = 200;
/// Parallel connections to Tor relays (start value, the same rule), of all the passes of the run together: they share
/// one proxy.
pub const TOR_PARALLEL: usize = 20;
/// The `GET`s among them (start value). The turns of the pace go in no order, so more of them would hold up the `open`s
/// of the round, which are late once it ends.
pub const GETS: usize = 20;
/// Between two connection starts of the census on one host (start value, docs/spec/census.md#pace, rule 2), whatever
/// starts them: a check of a round, a probe of the canary, a validation attempt or a test of step 1 of the alias test,
/// in one pass or in two. Each takes the turn of its host (`Net::turn`), which counts the gap from the end of the open
/// before: the start of a connection is inside its open, after the waits of the table.
pub const HOST_GAP: Duration = Duration::from_secs(20);
/// The same gap in the CLI, for all but the `GET` of a NIP-11 document.
pub const CLI_GAP: Duration = Duration::from_secs(1);
/// A redirect of a `GET` and a handshake start less than this after the end of the round (start value,
/// docs/spec/census.md#pace, rule 2). A check that starts at that end needs up to 100 s for its open and three redirects; past it a host to which
/// many relays redirect would hold the round for the turns of all of them.
const REDIRECT_MS: i64 = 120_000;
/// The close frame at the end waits this long at most: a relay that reads nothing does not hold the check.
pub(crate) const CLOSE_WAIT: Duration = Duration::from_secs(1);
/// The send of the `REQ` waits this long at most.
pub(crate) const SEND_WAIT: Duration = Duration::from_secs(10);
/// The relay of a check by hand of a URL on a host with no relay: no row counts its connections, its requests and its
/// refusals (docs/spec/collect.md#limits). The registry numbers its relays from 1.
pub(crate) const NO_ROW: RelayId = RelayId(0);
/// The last checks of the runs before that a run reads: twice the longest interval of a host of 1,000 relays.
const PAST_MS: i64 = 16 * 86_400_000;

/// What the checks of a round, the probes of the canary, the validation attempts and the alias tests dial with: the one guard, resolver and per-address table of the process, its clock (the waits between
/// two starts on a host), the coordination rows of the shared budget, and the turns of the hosts (`Net::turn`), which
/// all the passes of the run share.
pub struct Net<R> {
    pub(crate) guard: Guard,
    pub(crate) resolver: R,
    pub(crate) table: Table,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) coordination: Coordination,
    probe: Option<Signer>,
    pub(crate) monitor: Option<Monitor>,
    /// The relays of the assertions that maintain signs; `None`: that publication is off.
    pub(crate) ranks: Option<Vec<RelayUrl>>,
    /// Between two opens on a host: `HOST_GAP` in the role, `CLI_GAP` in the CLI.
    gap: Duration,
    /// The check of one relay by hand (`Net::by_hand`).
    by_hand: bool,
    /// The row that counts it.
    counts: Option<Counts>,
    /// The refused answer of its relay when no row counts it (`NO_ROW`), so no pause of the shared budget says it.
    refused: Mutex<Option<(Refusal, Option<u32>)>>,
    pub(crate) parts: Parts,
    /// collect runs beside the census: a dial leaves the live sockets of the relays their part.
    pub(crate) beside_live: bool,
    /// The URL of each connection that the budget counted and that reached nothing, for `Net::write_asks`.
    back: Arc<Mutex<Vec<RelayUrl>>>,
    /// What the role asked since the last write (`Net::write_asks`).
    pub(crate) asks: Asks,
    turns: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<Duration>>>>>,
    /// The hosts of the relays whose NIP-11 document changed in a stored round since the alias tests took them: their
    /// tests move forward (docs/spec/census.md#alias-retest).
    pub(crate) changed: Mutex<HashSet<u32>>,
    /// The places of the connections to Tor relays (`Net::tor_place`).
    tor: Semaphore,
    /// The times that the hosts of the `nip11` checks say.
    offsets: Offsets,
    /// Learns the pace of the installation; `None`: the pace of the table stays as it is.
    pub(crate) pacer: Option<Pacer>,
    /// The comparisons of the alias test that open their two sockets now: one fewer than the sockets of the census on
    /// an address. As many as the sockets could each hold one and wait for the other without end.
    pub(crate) pairs: Semaphore,
}

/// The relay whose row counts the connections of a check by hand: that of the check, or for a URL that is no relay the
/// one that `Coordination::url_host` names. A person asked for it, so it is checked in any state, also `blocked`.
#[derive(Clone, Copy, Debug)]
pub struct Counts {
    pub relay: RelayId,
    pub host: u32,
    /// It is `active`: where collect runs, its last connections are for its live socket.
    pub live: bool,
}

/// The turn of a host for one open of the census, to `urls`, one URL or the two of a comparison of the alias test: no
/// other open of the census to the host starts while it is held, nor the gap of the host after its open ends. A turn with no
/// open leaves no gap.
pub(crate) struct Turn {
    /// `None`: it waits for no other open to the host, and none waits for it (`Net::turn_at_once`).
    last: Option<tokio::sync::OwnedMutexGuard<Option<Duration>>>,
    clock: Arc<dyn Clock>,
    table: Table,
    urls: Vec<RelayUrl>,
    back: Arc<Mutex<Vec<RelayUrl>>>,
    /// Its dial waits for the pace no longer than to here on `clock`.
    until: Option<Duration>,
    opened: bool,
}

/// Why a dial of a turn went no more (`Turn::open`), in the words of the log.
const NO_BUDGET: &str = "its connection would wait for the budget";
const NO_PACE: &str = "its connection would wait for the pace";

impl Turn {
    /// A dial of the turn that still waits for the pace after `wait` goes no more. For a check of a round: at a low pace
    /// the last of `PARALLEL` checks would wait a quarter of an hour, and the round with them, with the probe at its end
    /// that says whether the pace can rise.
    pub(crate) fn paced_within(mut self, wait: Duration) -> Turn {
        self.until = Some(self.clock.now().saturating_add(wait));
        self
    }

    /// The budget counted a connection to `url`, and the turn dials nothing: it is given back.
    pub(crate) fn undialled(&self, url: &RelayUrl) {
        let mut back = self.back.lock().unwrap_or_else(PoisonError::into_inner);
        back.push(url.clone());
    }

    /// Runs `open`, the one open of the turn, whose dials are to the URLs of the turn, and ends the turn with it.
    /// `NO_BUDGET`: the dial came to wait for a new connection (`Table::holding`). The table of the process has none
    /// left for the URL or for its host, which the budget rows do not always say: no row counts a dial to a host with no relay. The open
    /// ends there, with no connection, and the turn leaves no gap: a dial that waited in the turn would hold every other
    /// open of the census to the host, and so each round, until one comes back. The count of the dial stays in the
    /// budget rows, which were behind the table. `NO_PACE`: the dial waits for the pace after its time
    /// (`paced_within`). An open that ended gives back the count of each URL that it did not reach, also one that failed
    /// before the table counted it: a name with no address, an address that the guard refuses; so does one that the pace
    /// held.
    pub(crate) async fn open<T>(
        mut self,
        open: impl Future<Output = T>,
    ) -> Result<T, &'static str> {
        self.opened = true;
        let counting = self.urls.iter().map(|url| self.table.counting(url));
        let counting: Vec<Counting> = counting.collect();
        let mut late = None;
        let any =
            |waits: fn(&Table, &RelayUrl) -> bool| self.urls.iter().any(|u| waits(&self.table, u));
        let done = {
            // It ends with this block: until then the table counts the connection of a dial that waits.
            let mut open = pin!(open);
            // The table marks the wait in the poll in which the dial comes to it.
            poll_fn(|cx| {
                if let Poll::Ready(done) = open.as_mut().poll(cx) {
                    return Poll::Ready(Ok(done));
                }
                if any(Table::holding) {
                    return Poll::Ready(Err(NO_BUDGET));
                }
                let Some(until) = self.until.filter(|_| any(Table::in_line)) else {
                    return Poll::Pending;
                };
                let left = || self.clock.sleep(until.saturating_sub(self.clock.now()));
                let late = late.get_or_insert_with(left).as_mut().poll(cx);
                late.map(|()| Err(NO_PACE))
            })
            .await
        };
        if !matches!(done, Err(NO_BUDGET)) {
            let urls = self.urls.iter().zip(&counting);
            let lost = urls.filter(|(_, counting)| !counting.reached());
            let mut back = self.back.lock().unwrap_or_else(PoisonError::into_inner);
            back.extend(lost.map(|(url, _)| url.clone()));
        }
        self.opened = done.is_ok();
        done
    }
}

/// The end of a turn that opened, also of one whose open is dropped before its end (a stop, a pause of the run), is the
/// last start of the host.
impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(last) = self.last.as_mut().filter(|_| self.opened) {
            **last = Some(self.clock.now());
        }
    }
}

impl<R> Net<R> {
    /// The new connections that a dial to a relay which is not `dormant` leaves for its live socket alone.
    pub(crate) fn for_live(&self) -> usize {
        if self.beside_live { LIVE_ONLY } else { 0 }
    }

    /// `for_live` for a dial to `r`. The relay of a check by hand has no state here (`Checks::by_hand`): its row says
    /// whether it has a live socket.
    pub(crate) fn for_live_of(&self, r: &CensusRelay) -> usize {
        match (r.state, self.counts) {
            (RelayState::Dormant, _) => 0,
            (_, Some(counts)) if counts.relay == r.id && !counts.live => 0,
            _ => self.for_live(),
        }
    }

    /// The new connections that a probe of the canary leaves each relay of its pool of `pool`, beside those of live: one
    /// of a check by hand leaves the census its next probe, which has no other relay to ask.
    pub(crate) fn for_census(&self, pool: usize) -> usize {
        match self.by_hand {
            true => canary::kept(pool),
            false => 0,
        }
    }

    /// Whether a relay that no row counts may be asked: the rounds of the census bound its connections. Nothing bounds
    /// those of the checks by hand, each a process of its own, nor keeps a pause for the next one.
    pub(crate) fn asks_uncounted(&self) -> bool {
        !self.by_hand
    }

    /// The refused answer of the relay of a check by hand that no row counts, with its own wait in seconds.
    pub(crate) fn refused_unseen(&self) -> Option<(Refusal, Option<u32>)> {
        *self.refused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The dialer of a census run, with `table` paced at `gap`, the census part of `[resources]
    /// new_connections_per_second` (docs/spec/census.md#pace, rule 6): every open of a check or of a validation
    /// attempt waits for its turn, one every `gap` over all addresses. The table is paced here, before any dial, and
    /// every dial path of the census takes this `Net`. The wait for a turn is outside the open timeout and `ms`
    /// (`net::dial::dial`), so a check that waits is late, never failed; its `at` stays the start of the check, the
    /// instant of its count. A zero gap paces nothing: the role passes the gap of `config check`, never zero. Here too
    /// the table takes the census part of the shared limits (`Part::CENSUS`, rules 2 and 3): 4 check sockets on an
    /// address, 2 requests to a host in any minute; a socket or a request beyond waits for its place.
    pub fn new(
        guard: Guard,
        resolver: R,
        table: Table,
        clock: Arc<dyn Clock>,
        coordination: Coordination,
        gap: Duration,
    ) -> Net<R> {
        table.pace(gap);
        table.part(Part::CENSUS);
        Net {
            back: Arc::default(),
            guard,
            resolver,
            table,
            clock,
            coordination,
            probe: None,
            monitor: None,
            ranks: None,
            gap: CLI_GAP,
            by_hand: false,
            counts: None,
            refused: Mutex::default(),
            parts: Parts::new(pace::HOST_CONNS.size.try_into().unwrap_or(u32::MAX)),
            beside_live: false,
            asks: Asks::default(),
            turns: std::sync::Mutex::default(),
            changed: Mutex::default(),
            tor: Semaphore::new(TOR_PARALLEL),
            offsets: Offsets::default(),
            pacer: None,
            pairs: Semaphore::new(Part::CENSUS.other_sockets - 1),
        }
    }

    /// Whether `url` is the archive relay of this installation, which nothing here dials.
    pub fn is_own(&self, url: &RelayUrl) -> bool {
        self.guard.is_own(url)
    }

    /// The dialer of the census role: `HOST_GAP` between two opens on a host, and the part of the census in the new
    /// connections of a host (docs/spec/census.md#host-part). `collects`: collect runs in this installation.
    pub fn in_role(mut self, collects: bool) -> Net<R> {
        self.gap = HOST_GAP;
        self.parts = Parts::new(pace::host_part(collects));
        self.beside_live(collects)
    }

    /// Where collect runs (`collects`), a dial leaves the live sockets of the relays their part: of a census and of a
    /// command.
    pub fn beside_live(mut self, collects: bool) -> Net<R> {
        self.beside_live = collects;
        self
    }

    /// The dialer of a run that holds no limit of a host at the hosts `own` of the user
    /// (docs/spec/collect.md#own-hosts). After `in_role`, which sets the part.
    pub fn with_own_hosts(mut self, own: OwnHosts) -> Net<R> {
        self.table.own_hosts(own.clone());
        self.parts = self.parts.with_own(own);
        self
    }

    /// The dialer of a run that learns the pace of the installation under the key `[resources]
    /// new_connections_per_second` (docs/spec/collect.md#learned-pace). After `in_role`, which says whether collect runs.
    pub fn with_learned_pace(mut self, key: u32) -> Net<R> {
        self.pacer = Some(Pacer::new(key, self.beside_live));
        self
    }

    /// The dialer of a run whose rounds make the write probe (`probe::Probes`) with the key of `signer`; `None`: they
    /// make none.
    pub fn with_probe(mut self, signer: Option<Signer>) -> Net<R> {
        self.probe = signer;
        self
    }

    /// The dialer of a run that publishes with `monitor`; `None`: it signs nothing and sends no own event.
    pub fn with_publication(mut self, monitor: Option<Monitor>) -> Net<R> {
        self.monitor = monitor;
        self
    }

    /// The dialer of a run that sends the NIP-85 assertions of maintain to `relays`; `None`: it sends none.
    pub fn with_ranks(mut self, relays: Option<Vec<RelayUrl>>) -> Net<R> {
        self.ranks = relays;
        self
    }

    /// One of the `TOR_PARALLEL` places, for a connection to a relay of `network` and what it does there; `None` on
    /// clearnet, where each pass has places of its own. A caller takes the turn of the host first: who waited for a
    /// turn with a place could wait for one who holds that turn and waits for a place.
    pub(crate) async fn tor_place(&self, network: Network) -> Option<SemaphorePermit<'_>> {
        match network {
            // Never closed, so a permit always comes.
            Network::Tor => self.tor.acquire().await.ok(),
            _ => None,
        }
    }

    /// How far the clock of this host is ahead, in seconds; `None`: not known (docs/spec/census.md#clock).
    pub fn clock_offset_s(&self) -> Option<i64> {
        self.offsets.seconds(self.clock.now())
    }

    /// The clock of this host was set back: its offset is not known until enough hosts say a time again.
    pub(crate) fn clock_set_back(&self) {
        self.offsets.clear();
    }

    /// The key of the write probe, when it is on.
    pub(crate) fn probe_key(&self) -> Option<&Signer> {
        self.probe.as_ref()
    }

    /// Writes what the role asked since the last write, and how the relays refused, into the day counters of their
    /// rows, and gives back the connections whose dial never reached a relay. The run calls it at each tick and at its
    /// clean stop. Asks not written: the next call writes them. A connection not given back comes back by itself.
    pub async fn write_asks(&self) {
        let back = std::mem::take(&mut *self.back.lock().unwrap_or_else(PoisonError::into_inner));
        for url in back {
            if let Err(e) = self.coordination.give_back(&url).await {
                tracing::warn!(error = %e, "a connection that reached no relay is not given back");
            }
        }
        let asked = self.asks.take();
        let at = system_time(self.clock.unix_ms());
        if let Err(e) = self.coordination.add_asked(at, &asked).await {
            tracing::warn!(error = %e, "the requests of the census are not counted; the next tick counts them");
            self.asks.give_back(asked);
        }
    }

    /// Waits for the room of one request to the host of `url` (`Table::request_room`), then for the turn of the host.
    /// The caller then reads what its dial must obey (the budget, the pause, the sockets of the host), which can change
    /// in these waits, and dials in `Turn::open`. The room comes before the open, its slot after it: a socket does not
    /// wait idle for the slot, which a relay or a proxy can close. It comes before the turn too: a wait of a minute for
    /// room holds no turn. A turn that comes once another open took the room is given back.
    pub(crate) async fn turn(&self, url: &RelayUrl) -> Turn {
        loop {
            self.table.request_room(url).await;
            let turn = self.host_turn(url).await;
            if self.table.request_room(url).now_or_never().is_some() {
                return turn;
            }
        }
    }

    /// As `turn`, for the two URLs of a comparison of the alias test, on one host: room for the two requests that go
    /// out together, and one turn for the two opens.
    pub(crate) async fn pair_turn(&self, urls: [&RelayUrl; 2]) -> Turn {
        let [url, other] = urls;
        loop {
            self.table.requests_room(url, 2).await;
            let mut turn = self.host_turn(url).await;
            if self.table.requests_room(url, 2).now_or_never().is_some() {
                turn.urls.push(other.clone());
                return turn;
            }
        }
    }

    /// Waits for the turn of the host of `url` (docs/spec/census.md#pace, rule 2): until no open of the census to the
    /// host is held, and the gap has passed since the end of the last one; the opens that wait go in the order they
    /// came. The turn holds from before the waits of the table to the end of the open, so the gap between two real
    /// starts is at least that whatever those waits were. Host names are those of the URL rules. It asks for no request
    /// room. A host of the user has turns and no gap: its relays can be more than the gaps of an hour.
    pub(crate) async fn host_turn(&self, url: &RelayUrl) -> Turn {
        self.turn_after(url, self.gap).await
    }

    /// The turn of the host of `url` for a `GET` or a handshake, `HOST_GAP` after the open before in the CLI too, but in
    /// a check by hand: it is no request (docs/spec/collect.md#limits).
    pub(crate) async fn get_turn(&self, url: &RelayUrl) -> Turn {
        let gap = match self.by_hand {
            true => CLI_GAP,
            false => HOST_GAP,
        };
        self.turn_after(url, gap).await
    }

    /// The dialer of the check of one relay by hand, whose connections the row of `counts` counts; `None`: no row does. A
    /// person waits for them, so the `GET` and the handshake come `CLI_GAP` after the open before, as the opens do.
    #[must_use]
    pub fn by_hand(self, counts: Option<Counts>) -> Net<R> {
        Net {
            by_hand: true,
            counts,
            ..self
        }
    }

    async fn turn_after(&self, url: &RelayUrl, gap: Duration) -> Turn {
        let gap = match self.table.is_own_host(url) {
            true => Duration::ZERO,
            false => gap,
        };
        let host = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            // A host that nobody holds or waits for, and whose gap has passed, has nothing left to keep.
            let now = self.clock.now();
            turns.retain(|_, t| {
                Arc::strong_count(t) > 1
                    || t.try_lock()
                        .is_ok_and(|last| last.is_some_and(|l| now < l + HOST_GAP))
            });
            Arc::clone(turns.entry(url.host().to_owned()).or_default())
        };
        let last = host.lock_owned().await;
        if let Some(free) = last.map(|l| l + gap) {
            let now = self.clock.now();
            if free > now {
                self.clock.sleep(free - now).await;
            }
        }
        let mut turn = self.turn_at_once(url);
        turn.last = Some(last);
        turn
    }

    /// The turn of an open to `url` that waits for no other one, nor for the gap of its host: the checks that wait for
    /// the pace hold the turns of their hosts meanwhile.
    pub(crate) fn turn_at_once(&self, url: &RelayUrl) -> Turn {
        Turn {
            last: None,
            clock: Arc::clone(&self.clock),
            table: self.table.clone(),
            urls: vec![url.clone()],
            back: Arc::clone(&self.back),
            until: None,
            opened: false,
        }
    }
}

/// The rows of the checks of one round, and what `Checks::stored` keeps of them once the round is stored.
#[derive(Debug, Default)]
pub struct Checked {
    pub rows: Vec<CheckRow>,
    /// The relays of which the round checked the host alone: its rows cite the copies that `OpenRound::copies` gives.
    pub through: Vec<RelayId>,
    /// The `nip11` checks that got a document: `Checks::settle` makes their rows.
    pub documents: Vec<Found>,
    /// The certificates of the `ssl` checks, also those that are stored.
    pub certs: Vec<CertRow>,
    pub seen: Seen,
}

/// What checks side by side share.
struct Shared<'h> {
    checks: Semaphore,
    /// The places of the `GET`s among them.
    gets: Semaphore,
    hold: &'h Hold<'h>,
}

impl<'h> Shared<'h> {
    fn new(hold: &'h Hold<'h>) -> Shared<'h> {
        Shared {
            checks: Semaphore::new(PARALLEL),
            gets: Semaphore::new(GETS),
            hold,
        }
    }
}

impl Checked {
    /// Adds the rows of the checks of one relay.
    fn add(&mut self, made: Made) {
        let Made {
            rows,
            http,
            nip11,
            host,
        } = made;
        self.rows.extend(rows.into_iter().flatten());
        self.rows.extend(http);
        self.rows.extend(host.rows);
        self.rows.extend(nip11);
    }

    /// Adds what the round holds at its end, and the rows of the checks that found no room, which it gives.
    fn hold(&mut self, hold: Hold<'_>) -> Vec<Periodic> {
        let Ended { kept, out } = hold.end();
        for content in kept {
            match content {
                Content::Document(found) => self.documents.push(found),
                Content::Certificate(row, cert) => {
                    self.rows.push(row);
                    self.certs.push(cert);
                }
            }
        }
        self.no_room(out)
    }

    fn no_room(&mut self, out: Vec<(Option<Periodic>, CheckRow)>) -> Vec<Periodic> {
        let (what, rows): (Vec<_>, Vec<_>) = out.into_iter().unzip();
        self.rows.extend(rows);
        what.into_iter().flatten().collect()
    }
}

/// The checks of a round that count only in a stored round: a round that is not stored checked none of these relays,
/// so they stay due.
#[derive(Debug, Default)]
pub struct Seen {
    /// Each `dormant` relay checked, with the time of its check.
    pub dormant: Vec<(RelayId, i64)>,
    /// Each `active` `unknown` relay checked: its first round has come.
    pub first: Vec<RelayId>,
    // docs/spec/census.md#canary, "Checks taken back".
    /// Each relay whose failure a failed probe took back.
    pub again: HashSet<RelayId>,
    /// The start of the round, and each relay with a `live` row in it.
    pub live: (i64, HashSet<RelayId>),
    /// The version of each document (`Checks::settle`).
    pub versions: Vec<(RelayId, DocVersion)>,
    /// The hosts of the relays whose document is another version than before (`Checks::settle`).
    pub changed: Vec<u32>,
    /// Each check that took the turn of its interval, with its time (`Checks::settle`).
    pub periodic: Vec<(Periodic, i64)>,
    /// Each address that has its `net` or its `geo` row now (`Checks::settle`).
    pub addresses: Vec<(CheckKind, Ipv6Addr)>,
}

impl Seen {
    /// Keeps only the `dormant` and the new relays of `counts`: the others are still due.
    pub fn keep(&mut self, counts: impl Fn(RelayId) -> bool) {
        self.dormant.retain(|(relay, _)| counts(*relay));
        self.first.retain(|relay| counts(*relay));
    }
}

/// The checks of a census run on the dialer of the run: the relays that the run measures, the relays that waited in
/// the last round, those that the last probe checked, those that a failed probe leaves due, the last check of each
/// `dormant` relay and the `active` `unknown` relays checked in a stored round of this run, since when the socket of
/// collect to each relay delivers, the version of each NIP-11 document, the last check of each interval, and the address
/// databases.
pub struct Checks<'n, R> {
    net: &'n Net<R>,
    of: Installation,
    /// The URLs of `[collect] relays = [list]`, read at the start of the run; `None` for `"discovered"`.
    listed: Option<HashSet<RelayUrl>>,
    late: HashSet<RelayId>,
    /// The relays that the probe at the start of the open round checked.
    probed: HashMap<RelayId, Probed>,
    /// The canary pool: a `GET` leaves room for its probes (`canary::kept`).
    pool: Vec<RelayUrl>,
    /// `Seen::again` of the stored rounds, until a probe passes; then `retried`, until a round is stored.
    again: HashSet<RelayId>,
    retried: HashSet<RelayId>,
    dormant_checked: HashMap<RelayId, i64>,
    first_done: HashSet<RelayId>,
    /// The start of the first round of the unbroken run of stored rounds in which the relay has a `live` row.
    live_since: HashMap<RelayId, i64>,
    /// The stored checks of the runs before were read into `periodic` (at the first round).
    before_read: bool,
    documents: Documents,
    /// The most bytes of documents and certificates that a round holds (`hold`).
    hold: usize,
    waited: Waited,
    periodic: HashMap<Periodic, i64>,
    places: Places,
    probes: Probes,
    /// How often an open round looks for the relays that a user unblocks (`Checks::with_unblocked`).
    unblocked_every: Option<Duration>,
}

/// What a probe of the canary knows of a relay.
struct Probed {
    answered: bool,
    http: Option<CheckRow>,
}

/// A relay to check in a round, from `at` on.
struct Due {
    at: i64,
    relay: CensusRelay,
    /// Its last check, when it has one.
    last: Option<i64>,
    /// The relay itself is not checked, only its host.
    host_only: bool,
    /// The interval of its `nip11` check.
    get_ms: i64,
}

/// An `active` relay in the line of its host.
struct Standing {
    relay: CensusRelay,
    /// Its last check, when it has one.
    last: Option<i64>,
    /// It is not checked before its last check is this old.
    step: i64,
    get_ms: i64,
}

/// The checks of one relay.
struct Made {
    /// The `open` and the `read` row; `None` when the probe has them.
    rows: Option<[CheckRow; 2]>,
    http: Option<CheckRow>,
    /// None also of a document that the round holds.
    nip11: Option<CheckRow>,
    host: OfHost,
}

/// How the check of one relay ended.
enum Done {
    Rows(Box<Made>),
    /// The checks of its host alone.
    Host(Box<OfHost>),
    /// The host or the relay has no new connection left, in the budget rows or in the table of the process, the count
    /// failed, or the round ended before the check started: no connection, no row.
    Late,
    /// The relay became an alias or was blocked after the round began: no connection, no row.
    Left,
}

/// The room for one connection to a relay, which the shared budget counted: the row of the relay before it and the
/// sockets to its host.
pub(crate) struct Room {
    status: Option<Box<RelayStatus>>,
    host_sockets: u16,
}

/// Why the shared budget lets no connection go out.
pub(crate) enum Held {
    /// The host is paused after a refused answer.
    Paused,
    Late,
    Left,
}

impl<'n, R: Resolve + Sync> Checks<'n, R> {
    /// The checks of a run of the installation `of` on `net`. With `listed`, the list of `[collect] relays`, a round
    /// checks only the relays of the list; with `None` (`"discovered"`), every relay of the registry
    /// (docs/spec/census.md#scope).
    pub fn new(net: &'n Net<R>, of: Installation, listed: Option<&[RelayUrl]>) -> Checks<'n, R> {
        Checks {
            net,
            of,
            listed: listed.map(|l| l.iter().cloned().collect()),
            late: HashSet::new(),
            probed: HashMap::new(),
            pool: Vec::new(),
            again: HashSet::new(),
            retried: HashSet::new(),
            dormant_checked: HashMap::new(),
            first_done: HashSet::new(),
            live_since: HashMap::new(),
            before_read: false,
            documents: Documents::default(),
            hold: hold::MOST,
            waited: Waited::new(),
            periodic: HashMap::new(),
            places: Places::default(),
            probes: Probes::new(of),
            unblocked_every: None,
        }
    }

    /// A round stays open to its end, looks `every` so often for the relays that a user unblocked since it began, and
    /// checks each at once (`Checks::unblocked`).
    pub fn with_unblocked(mut self, every: Duration) -> Checks<'n, R> {
        self.unblocked_every = Some(every);
        self
    }

    /// The checks with the address databases and the vantage of `places`; without it there is no database.
    pub fn with_places(mut self, places: Places) -> Checks<'n, R> {
        self.places = places;
        self
    }

    /// The checks whose round holds at most `bytes` of what relays send, in place of `hold::MOST`.
    pub fn with_hold(mut self, bytes: usize) -> Checks<'n, R> {
        self.hold = bytes;
        self
    }

    /// The dialer of the run.
    pub fn net(&self) -> &'n Net<R> {
        self.net
    }

    /// The installation of the run.
    pub fn installation(&self) -> Installation {
        self.of
    }

    /// The checks of the round `[started, finished)`: each due relay of `Store::census_relays` that the run measures
    /// (`Checks::new`), on a fresh connection, the relays of one host one after the other, at most `PARALLEL` checks at
    /// once. The time of each check is the time of `clock` at its start; a check whose time would be `finished` or
    /// later is late, so each `open` and `read` row is inside the round. A relay that the probe at its start checked
    /// (`Checks::probed`) gets no second check, only the `nip11`, `http` and host checks that go with it. Due
    /// (docs/spec/census.md#cadence): an `active` relay at its offset in 30 min, or in 2 h while the socket of collect
    /// delivers (`delivers`); an `active` `unknown` relay at once, until a stored round of this run checked it; an
    /// `active` `down` relay that collect does not read at its offset in the step of the retry ladder (`down_ms`), by the
    /// age of the newest row of its state log; of one that collect reads only the host, at the offset of an `up` relay,
    /// when a check of it is due (`periodic`): an expired certificate is a reason why collect cannot connect; a `dormant`
    /// relay at its `recheck_at`, else once a day; a relay that waited in the last round, or that a failed probe left due
    /// (`Checks::retry`), at once. On a host whose plan has a longer interval the `active` relays stand in its line in
    /// place of their offsets (`line`).
    ///
    /// Each check starts at its point of the round (docs/spec/census.md#pace, rule 1). A call that comes after
    /// `started`, as the judgement of the round before takes the first minute, spreads the points in their order over
    /// the time that is left: at their own times those of that minute would all start with the call.
    pub async fn round(
        &mut self,
        store: &Store,
        clock: &dyn chain::Clock,
        started: i64,
        finished: i64,
    ) -> Result<Checked, Error> {
        if !self.before_read {
            self.read_before(store, started).await?;
        }
        let read_ms = clock.now_ms();
        let registry = store.census_relays().await.map_err(Error::Store)?;
        // Those that the read has already are due in this round as any other.
        let unblocked = registry.relays.iter();
        let unblocked = unblocked.filter(|r| unix_ms(r.state_at) >= read_ms);
        let unblocked: HashSet<RelayId> = unblocked.map(|r| r.id).collect();
        let statuses: HashMap<String, RelayStatus> = self
            .net
            .coordination
            .relay_statuses()
            .await
            .map_err(Error::Store)?
            .into_iter()
            .map(|l| (l.url, l.row))
            .collect();
        let status = |r: &CensusRelay| statuses.get(r.url.as_str());
        // A relay that left `active` `unknown` gets its first round at once again when it comes back to it.
        let unknown: HashSet<RelayId> = registry
            .relays
            .iter()
            .filter(|r| (r.state, r.health) == (RelayState::Active, Health::Unknown))
            .map(|r| r.id)
            .collect();
        self.first_done.retain(|id| unknown.contains(id));
        let down: Vec<RelayId> = registry
            .relays
            .iter()
            .filter(|r| {
                (r.state, r.health) == (RelayState::Active, Health::Down)
                    && self.net.guard.dials(r.network)
                    && !collect_reads(status(r))
                    && self.listed.as_ref().is_none_or(|l| l.contains(&r.url))
            })
            .map(|r| r.id)
            .collect();
        // The newest change of each such relay: its run of failures is at least as old (`down_ms`).
        let changed: HashMap<RelayId, i64> = match down.is_empty() {
            true => HashMap::new(),
            false => store
                .state_log_heads(&down)
                .await
                .map_err(Error::Store)?
                .into_iter()
                .filter_map(|h| Some((h.relay, unix_ms(h.newest?.at))))
                .collect(),
        };
        let active_on = active_on(&registry.relays);
        let parts = &self.net.parts;
        let names = registry.relays.iter();
        let names = names.filter_map(|r| Some((r.url.host(), *active_on.get(&r.host)?)));
        parts.planned(&names.collect(), started);
        let measured = |r: &CensusRelay| self.listed.as_ref().is_none_or(|l| l.contains(&r.url));
        let to_probe: Vec<CensusRelay> = match self.net.probe_key() {
            Some(_) => registry
                .relays
                .iter()
                .filter(|r| measured(r))
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        let probed = std::mem::take(&mut self.probed);
        let begins = clock.now_ms().max(started);
        let of = self.of;
        // The time in the round of the check whose point is `point`.
        let in_round = |point: i64| {
            let left = finished.saturating_sub(begins).max(0);
            begins + (point - started) * left / (finished - started)
        };
        let at_offset = |relay, period| Some(in_round(of.point(relay, period, started, finished)?));
        // Owned by host: a stream of borrowed relays would make the future of the round `Send` for one lifetime only,
        // and the loop of rounds runs on a task of its own.
        let mut by_host: BTreeMap<u32, Vec<Due>> = BTreeMap::new();
        let mut lines: HashMap<u32, (HostPlan, Vec<Standing>)> = HashMap::new();
        let plan = |r: &CensusRelay| {
            parts.plan(r.url.host(), active_on.get(&r.host).copied().unwrap_or(1))
        };
        for r in registry.relays {
            let plan = plan(&r);
            let interval = i64::from(plan.interval_s) * 1_000;
            let get_ms = i64::from(plan.get_s) * 1_000;
            let last = self.last_open(r.id, begins);
            let mut stands = |r: CensusRelay, step| {
                let (_, line) = lines.entry(r.host).or_insert((plan, Vec::new()));
                line.push(Standing {
                    relay: r,
                    last,
                    step,
                    get_ms,
                });
            };
            let lined = plan.interval_s > OPEN_READ_S;
            let mut host_only = false;
            let due = match (r.state, r.health) {
                // With a list, only its relays (docs/spec/census.md#scope).
                _ if self.listed.as_ref().is_some_and(|l| !l.contains(&r.url)) => None,
                _ if self.late.contains(&r.id) || self.retried.contains(&r.id) => Some(begins),
                // A network that the guard of this run does not dial: the rows of its checks say so.
                (RelayState::Active, _) if !self.net.guard.dials(r.network) => {
                    at_offset(r.id, interval)
                }
                (RelayState::Dormant, _) if !self.net.guard.dials(r.network) => {
                    at_offset(r.id, DORMANT_MS)
                }
                (RelayState::Active, Health::Down) if collect_reads(status(&r)) => {
                    host_only = true;
                    at_offset(r.id, interval).filter(|_| self.host_due(&r, begins))
                }
                (RelayState::Active, Health::Down) => {
                    let since = changed.get(&r.id).copied();
                    let since = since.unwrap_or_else(|| unix_ms(r.state_at));
                    let step = down_ms(started - since);
                    if lined {
                        stands(r, step);
                        continue;
                    }
                    at_offset(r.id, step)
                }
                (RelayState::Active, _) if lined => {
                    let step = if self.delivers(&r, last) {
                        LIVE_OPEN_READ_MS
                    } else {
                        0
                    };
                    stands(r, step);
                    continue;
                }
                // A relay that a user unblocked meanwhile is a new one again.
                (RelayState::Active, Health::Unknown)
                    if !self.first_done.contains(&r.id)
                        || last.is_some_and(|last| last < unix_ms(r.state_at)) =>
                {
                    Some(begins)
                }
                (RelayState::Active, _) if self.delivers(&r, last) => {
                    at_offset(r.id, LIVE_OPEN_READ_MS)
                }
                (RelayState::Active, _) => at_offset(r.id, OPEN_READ_MS),
                (RelayState::Dormant, _) => match r.recheck_at.map(unix_ms) {
                    Some(at) => {
                        let done = self.dormant_checked.get(&r.id).is_some_and(|c| *c >= at);
                        (at < finished && !done).then_some(at.max(begins))
                    }
                    None => at_offset(r.id, DORMANT_MS),
                },
                _ => None,
            };
            if let Some(at) = due {
                by_host.entry(r.host).or_default().push(Due {
                    at,
                    relay: r,
                    last,
                    host_only,
                    get_ms,
                });
            }
        }
        for (host, (plan, line)) in lines {
            let count =
                i64::try_from(active_on.get(&host).copied().unwrap_or(1)).unwrap_or(i64::MAX);
            let every = (i64::from(plan.interval_s) * 1_000 / count).max(1);
            let first = of.point(RelayId(host), every, started, finished);
            let points = std::iter::successors(first, |p| Some(p + every));
            let points = points.take_while(|p| *p < finished);
            for (point, s) in line_up(line, points) {
                by_host.entry(host).or_default().push(Due {
                    at: in_round(point),
                    relay: s.relay,
                    last: s.last,
                    host_only: false,
                    get_ms: s.get_ms,
                });
            }
        }
        let hold = Hold::new(self.hold, &self.waited);
        let (made, is_made) = watch::channel(false);
        let due = async {
            let due = tokio::join!(
                self.hosts(by_host, &probed, clock, finished, &hold),
                self.probes
                    .round(self.net, store, clock, to_probe, started, finished)
            );
            made.send_replace(true);
            due
        };
        let ((mut hosts, probes), back) = tokio::join!(
            due,
            self.unblocked(
                store,
                clock,
                (read_ms, finished),
                unblocked,
                plan,
                (is_made, &hold),
            )
        );
        hosts.extend(back);
        self.late.clear();
        let mut out = Checked {
            rows: probes,
            ..Checked::default()
        };
        for (r, done) in hosts {
            match done {
                Done::Left => {}
                Done::Late => {
                    self.late.insert(r.id);
                }
                Done::Host(host) => {
                    if host.is_made() {
                        out.through.push(r.id);
                    }
                    out.rows.extend(host.rows);
                }
                Done::Rows(made) => {
                    let (rows, host) = (&made.rows, &made.host);
                    // A check that a pause skipped is no check of the relay.
                    let open = rows.as_ref().map(|[open, _]| open);
                    if open.is_none_or(|o| o.status != CheckStatus::Skip) {
                        match (open, r.state, r.health) {
                            (Some(o), RelayState::Dormant, _) => {
                                out.seen.dormant.push((r.id, o.at_ms));
                            }
                            (Some(_), RelayState::Active, Health::Unknown) => {
                                out.seen.first.push(r.id);
                            }
                            _ => {}
                        }
                    }
                    if rows.is_none() && host.is_made() {
                        out.through.push(r.id);
                    }
                    out.add(*made);
                }
            }
        }
        let wait = out.hold(hold);
        self.wait(wait);
        Ok(out)
    }

    /// The checks `what` found no room in their round: each weighs less in the next one.
    fn wait(&mut self, what: Vec<Periodic>) {
        let checks = what.len();
        let longest = what.into_iter().map(|w| {
            let waited = self.waited.entry(w).or_insert(0);
            *waited = waited.saturating_add(1);
            *waited
        });
        if let Some(longest) = longest.max() {
            tracing::warn!(
                "{checks} nip11 and ssl checks had no room in the {} KiB of documents and certificates that a round holds: \
                 the next check of the relay makes each again, and the longest wait is of {longest} checks",
                self.hold >> 10
            );
        }
    }

    /// The checks of the relays that a user unblocked from `from` on and that are not `known`, until the round ends at
    /// `finished`: a person waits for them, and the next round can be 5 min away. The end of the round is asked of the
    /// clock once the due checks are made (`is_made`).
    async fn unblocked(
        &self,
        store: &Store,
        clock: &dyn chain::Clock,
        (from, finished): (i64, i64),
        mut known: HashSet<RelayId>,
        plan: impl Fn(&CensusRelay) -> HostPlan,
        (is_made, hold): (watch::Receiver<bool>, &Hold<'_>),
    ) -> Vec<(CensusRelay, Done)> {
        let mut out = Vec::new();
        let Some(every) = self.unblocked_every else {
            return out;
        };
        loop {
            let mut is_made = is_made.clone();
            let end = async {
                // The round holds the sender until it is made.
                let _ = is_made.wait_for(|made| *made).await;
                clock.until(finished).await;
            };
            tokio::select! {
                biased;
                () = end => return out,
                () = tokio::time::sleep(every) => {}
            }
            let relays = match store.unblocked_relays(system_time(from)).await {
                Ok(relays) => relays,
                Err(e) => {
                    tracing::warn!(error = %e, "the relays that a user unblocked are not read: read again");
                    continue;
                }
            };
            let mut by_host: BTreeMap<u32, Vec<Due>> = BTreeMap::new();
            for relay in relays {
                let is_listed = self.listed.as_ref().is_none_or(|l| l.contains(&relay.url));
                if is_listed && self.net.guard.dials(relay.network) && known.insert(relay.id) {
                    let get_ms = i64::from(plan(&relay).get_s) * 1_000;
                    by_host.entry(relay.host).or_default().push(Due {
                        at: clock.now_ms(),
                        relay,
                        last: None,
                        host_only: false,
                        get_ms,
                    });
                }
            }
            if !by_host.is_empty() {
                out.extend(
                    self.hosts(by_host, &HashMap::new(), clock, finished, hold)
                        .await,
                );
            }
        }
    }

    /// Completes `checked`, the checks of a judged round, once every round before is stored: the rows of the documents
    /// that they found (`documents`) and of the addresses that they saw (`places`), and what `stored` keeps of both and
    /// of the 6 h cadence. Returns the contents that the round stores before its rows.
    pub async fn settle(
        &mut self,
        store: &Store,
        checked: &mut Checked,
    ) -> Result<Contents, Error> {
        let documents = std::mem::take(&mut checked.documents);
        let room = (self.hold, &self.waited);
        let settled = self.documents.settle(store, documents, room).await?;
        checked.rows.extend(settled.rows);
        let wait = checked.no_room(settled.out);
        self.wait(wait);
        checked.seen.versions = settled.versions;
        checked.seen.changed = settled.changed;
        let looked = self
            .places
            .look(Some(store), &self.net.table, &checked.rows)
            .await?;
        checked.rows.extend(looked.rows);
        checked.seen.addresses = looked.known;
        let turns = checked.rows.iter();
        checked.seen.periodic = turns
            .filter_map(|r| Some((Periodic::of(r)?, r.at_ms)))
            .collect();
        let mut certs = std::mem::take(&mut checked.certs);
        certs.sort_by_key(|c| c.fingerprint);
        certs.dedup_by_key(|c| c.fingerprint);
        let keys: Vec<[u8; 32]> = certs.iter().map(|c| c.fingerprint).collect();
        let stored = store.stored_certs(&keys).await.map_err(Error::Store)?;
        certs.retain(|c| !stored.contains(&c.fingerprint));
        Ok(Contents {
            docs: settled.docs,
            certs,
            ip_info: looked.infos,
        })
    }

    /// The `vantage` and the `vantage_asn` of the round that `probe` ended (docs/spec/nip66.md#announcement). An
    /// address that is not public, behind NAT, says no place. The address goes no further than this.
    pub(crate) fn vantage(&self, probe: &canary::Probe) -> (String, Option<u32>) {
        let public = probe.egress().filter(|ip| self.net.guard.public(*ip));
        self.places.vantage(public)
    }

    /// The editions of the address databases, as the last round read them.
    pub(crate) fn editions(&self) -> Editions {
        self.places.editions()
    }

    /// Reads what the checks of the runs before say of this one: into `periodic` the last check of each relay, of the last
    /// `PAST_MS`, and the checks of the interval of 6 h that is open.
    async fn read_before(&mut self, store: &Store, started: i64) -> Result<(), Error> {
        let past = system_time(started.saturating_sub(PAST_MS));
        self.periodic
            .extend(store.periodic_checks(past).await.map_err(Error::Store)?);
        self.before_read = true;
        Ok(())
    }

    /// Keeps the checks of a stored round (`Checked::seen`): a `dormant` relay with a `recheck_at` is due again only
    /// once its `recheck_at` is after its last check, an `active` `unknown` relay checked has had its first round, the
    /// relays that a failed probe left due wait for `retry`, a check of an interval has had its turn, and an address its
    /// rows; and a round with no `live` row of a relay ends the run of those with one.
    pub fn stored(&mut self, seen: Seen) {
        let (started, live) = seen.live;
        self.live_since.retain(|relay, _| live.contains(relay));
        for relay in live {
            self.live_since.entry(relay).or_insert(started);
        }
        self.documents.stored(seen.versions);
        let changed = &self.net.changed;
        changed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(seen.changed);
        for (what, at_ms) in seen.periodic {
            self.waited.remove(&what);
            self.periodic.insert(what, at_ms);
        }
        self.places.stored(seen.addresses);
        self.dormant_checked.extend(seen.dormant);
        self.first_done.extend(seen.first);
        self.retried.clear();
        self.again.extend(seen.again);
    }

    /// The clock of this host was set back to `now_ms`: what has a later time is not known any more.
    pub(crate) fn clock_set_back(&mut self, now_ms: i64) {
        self.net.clock_set_back();
        self.live_since.clear();
        self.periodic.retain(|_, at| *at <= now_ms);
    }

    /// The last `open` + `read` check of `relay` before `now_ms`, in this run or in the stored checks before it.
    fn last_open(&self, relay: RelayId, now_ms: i64) -> Option<i64> {
        let last = self.periodic.get(&Periodic::Open(relay.0)).copied();
        last.filter(|at| *at <= now_ms)
    }

    /// Whether each round since the check of `r` at `last`, that of the check included, has a `live` row of it
    /// (docs/spec/census.md#cadence): its state rests on the socket of collect, and a check only measures.
    fn delivers(&self, r: &CensusRelay, last: Option<i64>) -> bool {
        let since = self.live_since.get(&r.id);
        r.health == Health::Up && since.zip(last).is_some_and(|(since, last)| *since <= last)
    }

    /// The last probe passed: the relays that a failed probe left due are due in the next round.
    pub fn retry(&mut self) {
        self.retried.extend(self.again.drain());
    }

    /// `rows` are the checks of the probe at the start of the next round, and rows of it: a relay with a result there
    /// gets no second `open` in that round. A failure that says nothing of the relay (`unknown`) is no result, nor
    /// is the `open` `ok` before it: a relay that takes the `REQ` and never answers is still to be judged. The `http`
    /// rows leave `rows`: the round takes the one of a relay when it is due (`periodic`).
    ///
    /// A probe can ask a relay twice, the second time over the other address family (`canary`): an answer over one is
    /// an answer, and the `http` row is the best of the two, of two alike the first.
    pub fn probed(&mut self, rows: &mut Vec<CheckRow>) {
        let rank = |r: &CheckRow| match r.status {
            CheckStatus::Ok => 0,
            CheckStatus::Fail => 1,
            CheckStatus::Unknown | CheckStatus::Skip => 2,
        };
        let mut https: HashMap<u32, CheckRow> = HashMap::new();
        for row in rows.extract_if(.., |r| r.kind == CheckKind::Http) {
            if https
                .get(&row.relay)
                .is_none_or(|had| rank(&row) < rank(had))
            {
                https.insert(row.relay, row);
            }
        }
        self.probed.clear();
        for r in rows.iter().filter(|r| match r.status {
            CheckStatus::Fail => true,
            CheckStatus::Ok => r.kind == CheckKind::Read,
            CheckStatus::Unknown | CheckStatus::Skip => false,
        }) {
            let probed = self
                .probed
                .entry(RelayId(r.relay))
                .or_insert_with(|| Probed {
                    answered: false,
                    http: https.remove(&r.relay),
                });
            probed.answered |= r.kind == CheckKind::Read
                && monitor::answered(r.status, r.reason, r.auth_challenge);
        }
    }

    /// `pool` is the canary pool from now on.
    pub fn pool(&mut self, pool: &[RelayUrl]) {
        if self.pool != pool {
            self.pool = pool.to_vec();
        }
    }

    /// The checks of a round, each with its start: the relays of one host one after the other, the hosts side by side,
    /// at most `PARALLEL` checks at once, and `TOR_PARALLEL` of Tor relays.
    async fn hosts(
        &self,
        by_host: BTreeMap<u32, Vec<Due>>,
        probed: &HashMap<RelayId, Probed>,
        clock: &dyn chain::Clock,
        finished: i64,
        hold: &Hold<'_>,
    ) -> Vec<(CensusRelay, Done)> {
        let shared = &Shared::new(hold);
        let starts: BTreeSet<i64> = by_host.values().flatten().map(|d| d.at).collect();
        // One wait on the clock for the whole round, which every host follows. What is due now waits for nothing: the
        // hosts take their places in their order.
        let (reached, time) = watch::channel(clock.now_ms());
        // Of those due at once the oldest check goes first, on a host and between the hosts. By id, a host with more
        // `dormant` relays than its rest takes in a day would never ask the last ones, and at a pace that is lower than
        // the checks need the last hosts would never have a turn.
        let mut hosts: Vec<Vec<Due>> = by_host.into_values().collect();
        for relays in &mut hosts {
            relays.sort_by_key(|d| (d.at, d.last));
        }
        hosts.sort_by_key(|relays| relays.first().map(|d| (d.at, d.last)));
        let mut running: FuturesUnordered<_> = hosts
            .into_iter()
            .map(|relays| {
                let mut time = time.clone();
                async move {
                    let mut done = Vec::with_capacity(relays.len());
                    // The checks of the host that a relay of it made in this round.
                    let mut made = Vec::new();
                    for due in relays {
                        // The round holds the sender, and never closes the places.
                        let _ = time.wait_for(|t| *t >= due.at).await;
                        let r = due.relay;
                        let d = if due.host_only {
                            let mut host = self.dns(&r, clock, shared, &mut made).await;
                            self.ssl(&r, clock, finished, shared, &mut made, &mut host)
                                .await;
                            Done::Host(Box::new(host))
                        } else {
                            let probe = probed.get(&r.id);
                            let when = (finished, due.get_ms);
                            self.relay(&r, probe, clock, when, shared, &mut made).await
                        };
                        done.push((r, d));
                    }
                    done
                }
            })
            .collect();
        let mut out = Vec::new();
        let mut starts = starts.into_iter();
        let mut next = starts.next();
        loop {
            // The budget of tokio for one poll ends after some 60 hosts, and it wakes the others in the reverse order.
            let ended = unconstrained(running.next());
            tokio::select! {
                // The checks of a start go on before the clock is asked for the next one.
                biased;
                done = ended => match done {
                    Some(done) => out.extend(done),
                    None => return out,
                },
                () = clock.until(next.unwrap_or_default()), if next.is_some() => {
                    reached.send_replace(next.unwrap_or_default());
                    next = starts.next();
                }
            }
        }
    }

    /// The check of one relay in the round that ends at `finished`: the `open` and the `read`, which `probe` replaces,
    /// with the `http` row that the `open` gives, then the `dns` check of its host, its `nip11` check and the `ssl`
    /// check of its host, each when it is due. It holds one of
    /// the places of `shared` while it can have a connection, and of those of the `GET`s too for one. The turn of the host
    /// comes before the place: a check that waited with a place for the turn of a redirect, which waits for a place,
    /// could hold the round for ever.
    async fn relay(
        &self,
        r: &CensusRelay,
        probe: Option<&Probed>,
        clock: &dyn chain::Clock,
        (finished, get_ms): (i64, i64),
        shared: &Shared<'_>,
        made: &mut Vec<Periodic>,
    ) -> Done {
        let dialled = self.net.guard.dials(r.network);
        // The unit of the rest of the host that the check of a `dormant` relay takes, to the end of its `GET`.
        let mut unit = None;
        let (rows, http) = match probe {
            _ if !dialled => {
                let s = of_relay(r, clock.now_ms());
                let row = |kind| Check::NotApplicable(kind).row(s);
                let rows = [row(CheckKind::Open), row(CheckKind::Read)];
                (Some(rows), Some(row(CheckKind::Http)))
            }
            Some(probe) => (None, probe.http.clone()),
            None => match self
                .open_read(r, clock, finished, &shared.checks, &mut unit)
                .await
            {
                Ok((rows, http)) => (Some(rows), Some(http)),
                Err(done) => return done,
            },
        };
        let http = http.filter(|h| self.turn(Periodic::Http(r.id.0), periodic::PERIOD_MS, h.at_ms));
        let answered = match (probe, &rows) {
            (Some(probe), _) => probe.answered,
            (None, Some([_, read])) => {
                monitor::answered(read.status, read.reason, read.auth_challenge)
            }
            (None, None) => false,
        };
        let mut host = self.dns(r, clock, shared, made).await;
        let nip11 = match (self.nip11_due(r, answered, get_ms, clock.now_ms()), &rows) {
            (false, _) => None,
            // The pause that skipped the check skips its `GET`.
            (true, Some([open, _])) if open.status == CheckStatus::Skip => {
                let why = match dialled {
                    true => Check::Paused(CheckKind::Nip11),
                    false => Check::NotApplicable(CheckKind::Nip11),
                };
                Some(why.row(of_relay(r, open.at_ms)))
            }
            (true, _) => self.nip11(r, clock, finished, shared).await,
        };
        drop(unit);
        self.ssl(r, clock, finished, shared, made, &mut host).await;
        Done::Rows(Box::new(Made {
            rows,
            http,
            nip11,
            host,
        }))
    }

    /// Every check of `r` now, whatever its times (`by_hand`).
    pub(crate) async fn every(&self, r: &CensusRelay, clock: &dyn chain::Clock) -> Checked {
        let whenever = (i64::MAX, periodic::PERIOD_MS);
        let hold = Hold::new(self.hold, &self.waited);
        let shared = Shared::new(&hold);
        let done = self
            .relay(r, None, clock, whenever, &shared, &mut Vec::new())
            .await;
        let mut out = Checked::default();
        // `Late` and `Left`: the budget let no connection go, and no check ran.
        if let Done::Rows(made) = done {
            out.add(*made);
        }
        out.hold(hold);
        out
    }

    /// The `net` and `geo` rows of `rows`, also of an address that has them stored (`by_hand`).
    pub(crate) async fn look_all(&mut self, rows: &[CheckRow]) -> Result<Looked, Error> {
        self.places.look(None, &self.net.table, rows).await
    }

    /// The place of a connection of the round to `url`: one of `places`, or on Tor one of the run (`Net::tor_place`).
    async fn place<'p>(
        &'p self,
        url: &RelayUrl,
        places: &'p Semaphore,
    ) -> Option<SemaphorePermit<'p>> {
        match self.net.tor_place(url.network()).await {
            None => places.acquire().await.ok(),
            tor => tor,
        }
    }

    /// Whether a check of `r` at `at_ms` has a `nip11` check (docs/spec/census.md#cadence): the first one in each
    /// interval of `get_ms`, also when the `open` failed; for a `down` or a `dormant` relay only one that it `answered`.
    fn nip11_due(&self, r: &CensusRelay, answered: bool, get_ms: i64, at_ms: i64) -> bool {
        match (r.state, r.health) {
            (RelayState::Active, Health::Down) | (RelayState::Dormant, _) => answered,
            _ => self.turn(Periodic::Nip11(r.id.0), get_ms, at_ms),
        }
    }

    /// The shared budget of a redirect of the `GET` of `r` to `url` at `at_ms`, read in the turn of its host, and its
    /// count. On the host of `r` a URL that is no relay counts in the row of `r`, every other one in the row that
    /// `Coordination::url_host` gives. On another host that row keeps the part of live, and so does the host: hostile
    /// relays that redirect to a relay must not take from it the connections of its live socket. It takes a unit of the
    /// rest of its host, to hold as long as the connection, but where the check of a `dormant` relay has one open there.
    /// `Err`: the redirect is not followed, whatever the budget.
    async fn redirect_budget(
        &self,
        r: &CensusRelay,
        url: &RelayUrl,
        at_ms: i64,
    ) -> Result<Result<Option<Unit>, Held>, NotFollowed> {
        let near = url.host() == r.url.host();
        let at = system_time(at_ms);
        let coordination = &self.net.coordination;
        let found = match coordination.url_host(url, at).await {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(relay_id = r.id.0, error = %e, "the budget of a redirect is not read: the check waits");
                return Ok(Err(Held::Late));
            }
        };
        let own = |row: &UrlRow| row.url == url.as_str();
        let unit = match near && r.state == RelayState::Dormant {
            true => None,
            false => match self.net.parts.unit(url.host(), Use::Redirect, at_ms) {
                None => return Ok(Err(Held::Late)),
                unit => unit,
            },
        };
        match &found {
            Some((row, _)) if near && (*url == r.url || !own(row)) => {
                let kept = self.kept(r.url.as_str()) + self.net.for_live_of(r);
                let budget = self.net.budget(r, at_ms, kept, Share::Unit).await;
                return Ok(budget.map(|_| unit));
            }
            Some((row, _))
                if own(row) && !matches!(row.state, RelayState::Active | RelayState::Dormant) =>
            {
                return Err(NotFollowed::Barred);
            }
            _ => {}
        }
        let refused = found.as_ref().and_then(|(_, host)| host.refused_until);
        if refused.is_some_and(|u| u > at) || self.net.table.paused(url).is_some() {
            return Ok(Err(Held::Paused));
        }
        let count = || self.net.parts.count(url.host(), Share::Unit, at_ms);
        let Some((row, host)) = found else {
            count();
            return Ok(Ok(unit));
        };
        let kept = self.kept(&row.url);
        let (of_relay, of_host) = match near {
            true => (kept + self.net.for_live(), 0),
            false => (kept.max(LIVE_PER_RELAY), LIVE_PER_HOST),
        };
        let host_spent = HOST_CONNS.room_at(host.conns_full, at, of_host).is_err();
        if RELAY_CONNS.room_at(row.conns_full, at, of_relay).is_err()
            || (host_spent && !self.net.table.is_own_host(url))
        {
            return Ok(Err(Held::Late));
        }
        count();
        Ok(coordination.count_url(url, at).await.map(|_| unit).map_err(|e| {
            tracing::warn!(relay_id = r.id.0, error = %e, "a connection is not counted: the check waits");
            Held::Late
        }))
    }

    /// The new connections that a `GET` leaves the relay `url` for the probes of the canary.
    fn kept(&self, url: &str) -> usize {
        match self.pool.iter().any(|p| p.as_str() == url) {
            true => canary::kept(self.pool.len()),
            false => 0,
        }
    }

    /// The `open` and the `read` of `r` in the round that ends at `finished`, from the turn of its host on: the budget,
    /// the connection, then the pause of a refused answer; and the `http` row of the `open`. The check of a `dormant`
    /// relay opens `unit`. `Err`: no row.
    async fn open_read(
        &self,
        r: &CensusRelay,
        clock: &dyn chain::Clock,
        finished: i64,
        places: &Semaphore,
        unit: &mut Option<Unit>,
    ) -> Result<([CheckRow; 2], CheckRow), Done> {
        // A round that has ended waits for no turn: another pass can hold it for a whole attempt.
        if clock.now_ms() >= finished {
            return Err(Done::Late);
        }
        let turn = self.net.turn(&r.url).await;
        let _place = self.place(&r.url, places).await;
        let at_ms = clock.now_ms();
        if at_ms >= finished {
            return Err(Done::Late);
        }
        let turn = turn.paced_within(left(at_ms, finished));
        let s = of_relay(r, at_ms);
        if r.state == RelayState::Dormant {
            *unit = self.net.parts.unit(r.url.host(), Use::Dormant, at_ms);
            if unit.is_none() {
                return Err(Done::Late);
            }
        }
        // It leaves live nothing: a check with no room holds the line of its host, and a live socket that drops again and
        // again can take each connection that comes back.
        let Room {
            status,
            host_sockets,
        } = match self.net.budget(r, at_ms, 0, share(r)).await {
            Ok(room) => room,
            Err(Held::Paused) => {
                let paused = |kind| Check::Paused(kind).row(s);
                let rows = [paused(CheckKind::Open), paused(CheckKind::Read)];
                return Ok((rows, paused(CheckKind::Http)));
            }
            Err(Held::Late) => return Err(Done::Late),
            Err(Held::Left) => return Err(Done::Left),
        };
        let of = (&r.url, Some((r.id, at_ms)));
        let Some((open, read)) = self.net.open_read(turn, of, host_sockets).await else {
            return Err(Done::Late);
        };
        if r.health == Health::Up {
            self.net.table.fresh(&r.url, open.failure);
        }
        self.net
            .ended(s, &r.url, status.as_deref(), (&open, read.as_ref()))
            .await;
        let http = Check::http(&open).row(s);
        Ok(([Check::Open(open).row(s), Check::Read(read).row(s)], http))
    }

    /// The `GET` of the NIP-11 document of `r` in the round that ends at `finished`, in a turn of its host `HOST_GAP`
    /// after the open before (docs/spec/census.md#pace, rule 2), and each redirect of it in a turn of the host that it
    /// leads to: collect counts on one connection a turn. An answer pauses no host: the `refused` class is of an upgrade
    /// and of a request (docs/spec/census.md#refused). `None`: the round holds its document, or a connection of it was
    /// late, or the relay left, and the log says which; then the next check of the relay makes the `GET` again.
    async fn nip11(
        &self,
        r: &CensusRelay,
        clock: &dyn chain::Clock,
        finished: i64,
        shared: &Shared<'_>,
    ) -> Option<CheckRow> {
        let none = |why: &'static str| {
            tracing::debug!(
                relay_id = r.id.0,
                why,
                "a relay has no NIP-11 row in this check"
            );
            None
        };
        let mut get = Fetch::new(HttpUrl::nip11(&r.url), NIP11, DOCUMENT_MAX);
        let mut start = None;
        // The status of the redirect that leads to the next connection.
        let mut redirect = None;
        let (s, fetched) = loop {
            let url = get.url().relay().clone();
            let turn = self.net.get_turn(&url).await;
            let _get = shared.gets.acquire().await;
            let _place = self.place(&url, &shared.checks).await;
            let now = clock.now_ms();
            let turn = turn.paced_within(left(now, finished.saturating_add(REDIRECT_MS)));
            let s = of_relay(r, *start.get_or_insert(now));
            let budget = match redirect {
                None => {
                    let kept = self.kept(r.url.as_str()) + self.net.for_live_of(r);
                    let budget = self.net.budget(r, now, kept, share(r)).await;
                    budget.map(|_| None)
                }
                Some(_) if now >= finished.saturating_add(REDIRECT_MS) => {
                    return none("the turn of its redirect came too long after the round");
                }
                Some(status) => match self.redirect_budget(r, &url, now).await {
                    Ok(budget) => budget,
                    Err(why) => break (s, Err(Fail::Redirect { status, why })),
                },
            };
            let _unit = match budget {
                Ok(unit) => unit,
                Err(Held::Paused) => {
                    return Some(Check::Paused(CheckKind::Nip11).row(s));
                }
                Err(Held::Late) => return none("the budget let no connection of it go"),
                Err(Held::Left) => return none("it is an alias or blocked now"),
            };
            let step = get.step(&self.net.guard, &self.net.resolver, &self.net.table);
            match turn.open(step).await {
                Ok(Ok(Step::Redirect { status, to })) => {
                    redirect = Some(status);
                    get = to;
                }
                Ok(Ok(Step::Done(got))) => {
                    if let Some(said) = &got.date {
                        let (now_ms, now) = (clock.now_ms(), self.net.clock.now());
                        self.net.offsets.heard(url.host(), said, now_ms, now);
                    }
                    break (s, Ok(got));
                }
                Ok(Err(e)) => break (s, Err(e)),
                Err(why) => return none(why),
            }
        };
        match document(fetched) {
            Ok((document, body)) => {
                let norm = document.doc_norm;
                let row = Check::Nip11(Ok(document)).row(s);
                let found = self.documents.found(row, norm, body);
                shared.hold.take(Content::Document(found));
                None
            }
            Err(why) => Some(Check::Nip11(Err(why)).row(s)),
        }
    }
}

impl<R: Resolve + Sync> Net<R> {
    /// What a check of `url`, the relay of `s`, leaves once it has ended (`Net::open_read`), of a round or of a probe of
    /// the canary: its refused answer in the day counters of the relay, the pause of the host for both roles after it, and
    /// the time of an answer. `status`: the row of the relay before the check.
    pub(crate) async fn ended(
        &self,
        s: Subject,
        url: &RelayUrl,
        status: Option<&RelayStatus>,
        (open, read): (&Open, Option<&Read>),
    ) {
        let table = &self.table;
        let refused = monitor::refusal(open, read, s.at_ms);
        // The first answer that is no flat no after the 403 rule ends the run of refusals of the host, and a refusal
        // among them is the first of a new run (docs/spec/collect.md#backoff, rule 7).
        let ruled = status.is_some_and(|s| s.refused_daily);
        if ruled && !refused.is_some_and(|(refusal, _)| refusal.is_no()) {
            table.end_refusals(url);
        }
        if let Some((refusal, own)) = refused {
            let spread = rand::random_range(
                -bigbrotr_core::refusal::SPREAD_PERMILLE..=bigbrotr_core::refusal::SPREAD_PERMILLE,
            );
            let pause = table.refused(url, refusal, own, spread);
            if s.relay == NO_ROW {
                *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = Some((refusal, own));
            }
            self.refusal(s.relay, s.at_ms, pause, refusal).await;
        } else if read.is_some_and(|r| matches!(r.end, ReadEnd::Eose | ReadEnd::Event)) {
            table.on_success(url);
        }
    }

    /// The shared budget of one connection to `r` at `at_ms`, read in the turn of its host, and its count, there and in
    /// the part of the census with `share`; it leaves the relay `kept` connections. Its rows of PostgreSQL are those of
    /// this time: the round began up to a slice before.
    pub(crate) async fn budget(
        &self,
        r: &CensusRelay,
        at_ms: i64,
        kept: usize,
        share: Share,
    ) -> Result<Room, Held> {
        if r.id == NO_ROW {
            return match self.table.paused(&r.url) {
                Some(_) => Err(Held::Paused),
                None => Ok(Room {
                    status: None,
                    host_sockets: u16::try_from(self.table.host_sockets(&r.url))
                        .unwrap_or(u16::MAX),
                }),
            };
        }
        let at = system_time(at_ms);
        let coordination = &self.coordination;
        let read = async {
            let relay = match self.counts.is_some_and(|c| c.relay == r.id) {
                true => coordination.in_any_state(r.id).await?,
                false => coordination.measured(r.id).await?,
            };
            Ok::<_, bigbrotr_store::Error>((relay, coordination.host(r.host, at).await?))
        };
        let (status, host) = match read.await {
            Ok((RelayLookup::NoRelay, _)) => return Err(Held::Left),
            Ok((RelayLookup::NoRow, host)) => (None, host),
            Ok((RelayLookup::Row(row), host)) => (Some(row), host),
            Err(e) => {
                tracing::warn!(relay_id = r.id.0, error = %e, "the budget of a host is not read: the check waits");
                return Err(Held::Late);
            }
        };
        if host.refused_until.is_some_and(|u| u > at) || self.table.paused(&r.url).is_some() {
            return Err(Held::Paused);
        }
        let conns_full = status.as_deref().and_then(|s| s.conns_full);
        let host_spent = HOST_CONNS.room_at(host.conns_full, at, 0).is_err();
        if (host_spent && !self.table.is_own_host(&r.url))
            || RELAY_CONNS.room_at(conns_full, at, kept).is_err()
            || !self.parts.count(r.url.host(), share, at_ms)
        {
            return Err(Held::Late);
        }
        if let Err(e) = coordination.count_connection(r.id, at).await {
            tracing::warn!(relay_id = r.id.0, error = %e, "a connection is not counted: the check waits");
            return Err(Held::Late);
        }
        let host_sockets = u16::try_from(host.sockets)
            .unwrap_or(u16::MAX)
            .saturating_add(u16::try_from(self.table.host_sockets(&r.url)).unwrap_or(u16::MAX));
        Ok(Room {
            status,
            host_sockets,
        })
    }

    /// Tells both roles of `refusal`, the answer of `relay` at `url` to a check of `at_ms`: `pause`, the pause of its
    /// host in the table, and its count in the day of the relay.
    pub(crate) async fn refusal(&self, relay: RelayId, at_ms: i64, pause: Pause, refusal: Refusal) {
        if relay == NO_ROW {
            return;
        }
        let wait = i32::try_from(pause.wait_s).unwrap_or(i32::MAX);
        let (at, until) = (system_time(at_ms), system_time(pause.until_ms));
        if let Err(e) = self.coordination.pause_host(relay, at, until, wait).await {
            tracing::warn!(relay_id = relay.0, error = %e, "the pause of a host is not written");
        }
        self.asks.refusal(relay, at_ms, refusal);
    }

    /// The `open` on a fresh connection to `url`, in the `turn` of its host, and, when it opened, the `read` on its
    /// socket: the check of a relay, and the random path of step 1 of the alias test (`alias`). `of`: the URL, and the
    /// relay whose day counts the `REQ`, at that time; it counts as it goes out, so also when the read has no end here (a
    /// stop). The turn ends with the open: the read holds no other open back. `host_sockets` goes into the `open` row
    /// only. `None`: no connection, as the dial would wait for one (`Turn::open`).
    pub(crate) async fn open_read(
        &self,
        turn: Turn,
        of: (&RelayUrl, Option<(RelayId, i64)>),
        host_sockets: u16,
    ) -> Option<(Open, Option<Read>)> {
        self.open_read_on(turn, (&self.resolver, &self.table), of, host_sockets)
            .await
    }

    /// `open_read` on the addresses that `resolver` gives, through `table`, that of the process.
    pub(crate) async fn open_read_on(
        &self,
        turn: Turn,
        (resolver, table): (&impl Resolve, &Table),
        (url, counts): (&RelayUrl, Option<(RelayId, i64)>),
        host_sockets: u16,
    ) -> Option<(Open, Option<Read>)> {
        let net = self;
        let sent = || {
            if let Some((relay, at_ms)) = counts.filter(|(relay, _)| *relay != NO_ROW) {
                net.asks.request(relay, at_ms);
            }
        };
        let dialed = turn.open(dial::dial(
            url,
            &net.guard,
            resolver,
            table,
            Kind::Other,
            monitor::MESSAGE_MAX,
        ));
        Some(match dialed.await.ok()? {
            Err(failed) => {
                let failed = *failed;
                let peer = failed.peer.map(|p| p.ip());
                let open = Open {
                    failure: Some(failed.reason),
                    phases: failed.phases,
                    families: failed.families.settled().await,
                    peer,
                    local: None,
                    kept: failed.kept,
                    cdn: peer.and_then(|ip| net.table.cdn(ip)).map(str::to_owned),
                    host_sockets,
                };
                (open, None)
            }
            Ok(dialed) => {
                let peer: Option<IpAddr> = dialed.socket.peer.map(|p| p.ip());
                let mut socket = dialed.socket;
                let (read, families) = tokio::join!(
                    read(&mut socket, &net.table, url, sent),
                    dialed.families.settled()
                );
                let _ = tokio::time::timeout(CLOSE_WAIT, socket.ws.close(None)).await;
                let open = Open {
                    failure: None,
                    phases: dialed.phases,
                    families,
                    peer,
                    local: dialed.local,
                    kept: Kept {
                        server: dialed.server,
                        ..Kept::default()
                    },
                    cdn: peer.and_then(|ip| net.table.cdn(ip)).map(str::to_owned),
                    host_sockets,
                };
                (open, Some(read))
            }
        })
    }
}

/// The time from `now_ms` to `end_ms`.
pub(crate) fn left(now_ms: i64, end_ms: i64) -> Duration {
    Duration::from_millis(u64::try_from(end_ms.saturating_sub(now_ms)).unwrap_or(0))
}

/// A check of the relay `r` at `at_ms`.
fn of_relay(r: &CensusRelay, at_ms: i64) -> Subject {
    Subject {
        relay: r.id,
        host: r.host,
        at_ms,
    }
}

/// How a connection to `r` counts in the part of its host.
fn share(r: &CensusRelay) -> Share {
    match r.state {
        RelayState::Active => Share::Plan,
        _ => Share::Unit,
    }
}

/// The relay for each of `points` from the line of a host: of those that may be checked then, the one whose last check
/// is the oldest, and one with no check first of all (docs/spec/census.md#host-part). A step ends in the round in which
/// it passes, so a start some seconds after its point does not move the next one.
fn line_up(mut line: Vec<Standing>, points: impl Iterator<Item = i64>) -> Vec<(i64, Standing)> {
    line.sort_by_key(|s| (s.last, s.relay.id));
    let mut out = Vec::new();
    for point in points {
        let stands = |s: &Standing| s.last.is_none_or(|l| point + SLICE_MS - l > s.step);
        if let Some(i) = line.iter().position(stands) {
            out.push((point, line.remove(i)));
        }
    }
    out
}

/// The `active` relays of each host, listed or not, as `relay show` counts them (docs/spec/api.md#res-relay,
/// `host_active_relays`).
pub(crate) fn active_on(relays: &[CensusRelay]) -> HashMap<u32, u64> {
    let mut on = HashMap::new();
    for r in relays.iter().filter(|r| r.state == RelayState::Active) {
        *on.entry(r.host).or_default() += 1;
    }
    on
}

/// The NIP-11 document of an answer, with its body (docs/spec/census.md#checks, row `nip11`).
pub(crate) fn document(fetched: Result<Fetched, Fail>) -> Result<(Document, String), NoDocument> {
    let answer = fetched.map_err(NoDocument::Fetch)?;
    let cors = answer.headers.contains_key("access-control-allow-origin");
    let body = String::from_utf8(answer.body).map_err(|_| NoDocument::Body(Bad::Json))?;
    let doc = nip11::parse(&body).map_err(NoDocument::Body)?;
    let document = Document {
        ms: answer.ms,
        doc_norm: nip11::doc_norm(&doc),
        conformance: nip11::conformance(&doc, cors),
    };
    Ok((document, body))
}

/// The `REQ` of `Filter::newest(1)` with a request slot of the host, then its answer until `READ_TIMEOUT` after the send.
/// `sent` runs once the `REQ` went out.
async fn read(socket: &mut Socket, table: &Table, url: &RelayUrl, sent: impl FnOnce()) -> Read {
    let mut reader = Reader::default();
    let Ok(slot) = table.request(url).await else {
        return reader.read(ReadEnd::Paused);
    };
    ask(socket, slot, Filter::newest(1), &mut reader, sent).await
}

/// The `REQ` of `filter` with the request `slot`, then its answer until `READ_TIMEOUT` after the send, through `reader`.
/// `went_out` runs once the `REQ` went out.
pub(crate) async fn ask(
    socket: &mut Socket,
    slot: RequestSlot,
    filter: Filter,
    reader: &mut Reader,
    went_out: impl FnOnce(),
) -> Read {
    let req = ClientMsg::Req {
        sub: reader.sub().to_owned(),
        filter,
    };
    let sent = tokio::time::timeout(SEND_WAIT, socket.ws.send(Message::text(req.encode()))).await;
    drop(slot);
    if !matches!(sent, Ok(Ok(()))) {
        return reader.read(ReadEnd::Broken);
    }
    went_out();
    let start = Instant::now();
    let deadline = start + READ_TIMEOUT;
    loop {
        let end = match tokio::time::timeout_at(deadline, socket.ws.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let ms = u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX);
                match reader.frame(text.as_bytes(), ms) {
                    Some(end) => end,
                    None => continue,
                }
            }
            // A close frame ends the socket at the next read; a binary message marks a message above the limit or
            // no NIP-01 message; tungstenite answers a ping.
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(_)) | None) => reader.broken(),
            Err(_) => reader.timed_out(),
        };
        return reader.read(end);
    }
}

/// Collect reads a relay when its socket state is `connected`, `backoff` or `spent`: its live socket, or its own
/// connection attempts, are the rounds of the relay (docs/spec/census.md#cadence, `active` · down).
fn collect_reads(status: Option<&RelayStatus>) -> bool {
    use SocketState::{Backoff, Connected, Spent};
    status.is_some_and(|s| matches!(s.tick.socket, Connected | Backoff | Spent))
}

/// The step of the retry ladder of an `active` `down` relay that collect does not read, when the newest change of the
/// relay is `age_ms` old (docs/spec/census.md#cadence; docs/spec/collect.md#backoff, `retry::failure`): the largest
/// wait of the stage of the ladder at that age, 15 min in the first hour, 1 h to 24 h, then 6 h. A relay has at most
/// one check in a round, so a wait of the first hour under one round is one check a round at most; the step of 15 min
/// keeps the relay at its fixed offset (#pace, rule 1). The run of failures is at least as old as that change: the
/// change into `down`, or a later change of the round outcome. So the step is never one of a later stage than the
/// ladder's.
pub fn down_ms(age_ms: i64) -> i64 {
    let age = Duration::from_millis(u64::try_from(age_ms).unwrap_or(0));
    // A count past every doubling of the first hour: its largest wait.
    let step = retry::failure(u32::MAX, age, 0);
    i64::try_from(step.as_millis()).unwrap_or(i64::MAX)
}

pub(crate) fn system_time(ms: i64) -> SystemTime {
    let d = Duration::from_millis(ms.unsigned_abs());
    if ms >= 0 {
        UNIX_EPOCH + d
    } else {
        UNIX_EPOCH - d
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use bigbrotr_core::pace::OPEN_READ_MS;
    use bigbrotr_net::addr::TokioClock;
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_store::testkit::{Manual, TempDb};

    use super::*;

    // Property: a dial that waits for the pace goes no more at the time of its turn: no connection, its count given back,
    // and it is in no line; one that got its turn before that time goes on to its end, and one with no such time waits.
    // Source of truth: docs/spec/census.md#pace, rule 6; the times on the paused tokio clock.
    #[tokio::test(start_paused = true)]
    async fn the_pace_holds_no_check_past_its_round() {
        const HOUR: Duration = Duration::from_secs(3_600);
        let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
        let table = Table::new(Arc::clone(&clock), &NetMetrics::default());
        table.pace(HOUR);
        let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
        let url = bigbrotr_core::url::canonical("wss://r.example.com").unwrap();
        let back = Arc::new(Mutex::new(Vec::new()));
        let turn = || Turn {
            last: None,
            clock: Arc::clone(&clock),
            table: table.clone(),
            urls: vec![url.clone()],
            back: Arc::clone(&back),
            until: None,
            opened: false,
        };
        // An open that ends 20 s after its turn.
        let dial = async || {
            table.open(&url, ip, Kind::Other).await;
            clock.sleep(Duration::from_secs(20)).await;
        };
        let of_round = || turn().paced_within(Duration::from_secs(10));
        assert_eq!(of_round().open(dial()).await, Ok(()), "the first turn");
        let given = || std::mem::take(&mut *back.lock().unwrap());
        given();
        let from = clock.now();
        assert_eq!(of_round().open(dial()).await, Err(NO_PACE));
        assert_eq!(clock.now() - from, Duration::from_secs(10));
        assert_eq!(given(), std::slice::from_ref(&url));
        assert!(!table.in_line(&url));
        assert_eq!(turn().open(dial()).await, Ok(()));
        assert_eq!(clock.now(), HOUR + Duration::from_secs(20));
    }

    /// A resolver that nobody asks.
    struct Unasked;

    impl Resolve for Unasked {
        async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, dial::Dns> {
            panic!("asked for {host}");
        }
    }

    // Property: of the relays that are due at once, each on a host of its own, the ones whose last check is the oldest take
    // their places first, and one with no check before them all, whatever the ids of their hosts; one that is due later
    // comes after them. So at a pace that carries fewer checks than are due no host is left out for good. Source of
    // truth: docs/spec/census.md#pace, rule 6, the times written here; relays on Tor, which this guard does not dial, so
    // each check ends in its turn.
    #[tokio::test]
    async fn the_oldest_checks_go_first() {
        const RELAYS: u32 = 300;
        const T0: i64 = 1_796_853_600_000;
        let db = TempDb::postgres_only().await;
        let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
        let net = Net::new(
            Guard::default(),
            Unasked,
            Table::new(Arc::clone(&clock), &NetMetrics::default()),
            clock,
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            Duration::ZERO,
        );
        let checks = Checks::new(&net, Installation::new(1), None);
        // 7 and 300 have no common factor: each relay has another last check, in no order of the ids.
        let last = |id: u32| (id != 41).then(|| T0 - i64::from(id * 7 % RELAYS) * 1_000 - 1);
        let due = |id: u32| {
            let name = format!("{id:0>56}").replace(['0', '1', '8', '9'], "a");
            let url = bigbrotr_core::url::canonical(&format!("ws://{name}.onion")).unwrap();
            let relay = CensusRelay {
                id: RelayId(id),
                network: url.network(),
                url,
                host: id,
                state: RelayState::Active,
                health: Health::Up,
                state_at: UNIX_EPOCH,
                recheck_at: None,
                refused_since: None,
            };
            Due {
                at: if id == 7 { T0 + 1 } else { T0 },
                relay,
                last: last(id),
                host_only: false,
                get_ms: 0,
            }
        };
        let by_host = (1..=RELAYS).map(|id| (id, vec![due(id)])).collect();
        let time = Manual::new(T0);
        let rows = HashMap::new();
        let none = Waited::new();
        let hold = Hold::new(hold::MOST, &none);
        let (done, ()) = tokio::join!(
            checks.hosts(by_host, &rows, &time, T0 + SLICE_MS, &hold),
            async {
                tokio::task::yield_now().await;
                time.set(T0 + 1);
            }
        );
        let ids: Vec<u32> = done.iter().map(|(r, _)| r.id.0).collect();
        let mut want: Vec<u32> = (1..=RELAYS).filter(|id| *id != 7).collect();
        want.sort_by_key(|id| last(*id));
        want.push(7);
        assert_eq!(ids, want);
    }

    // Property: the step of a `down` relay is the largest wait of the stage of the failure ladder at its age: 15 min in
    // the first hour (also for an age below 0, a clock set back), 1 h from 1 h to 24 h, 6 h from 24 h on. Source of
    // truth: the failure ladder table of docs/spec/collect.md#backoff ("2 s, doubling up to 15 min"; 1 h; 6 h).
    #[test]
    fn down_steps() {
        let min = 60_000;
        for (age, step) in [
            (-min, 15),
            (0, 15),
            (59 * min, 15),
            (60 * min, 60),
            (24 * 60 * min - 1, 60),
            (24 * 60 * min, 360),
            (30 * 24 * 60 * min, 360),
        ] {
            assert_eq!(down_ms(age), step * min, "{age}");
        }
    }

    // Property: the offsets of 1,000 relays in the 30 min of two installations are within 1 s of each other for fewer
    // than 10 relays (by chance: about 2 of 1,800 s, 1.1 relays), and one installation has the same offsets again.
    // Source of truth: docs/spec/census.md#pace, rule 1. The two values are `system_identifier`s of two clusters.
    #[test]
    fn offset_takes_installation() {
        let offsets = |value| -> Vec<i64> {
            let of = Installation::new(value);
            (1..=1_000)
                .map(|id| of.offset(RelayId(id), OPEN_READ_MS))
                .collect()
        };
        let (a, b) = (
            offsets(7_584_037_126_512_345_111),
            offsets(7_584_037_126_512_345_112),
        );
        let near = a
            .iter()
            .zip(&b)
            .filter(|(a, b)| {
                let apart = (*a - *b).rem_euclid(OPEN_READ_MS);
                apart.min(OPEN_READ_MS - apart) <= 1_000
            })
            .count();
        assert!(near < 10, "{near}");
        assert_eq!(a, offsets(7_584_037_126_512_345_111));
        assert!(a.iter().all(|o| (0..OPEN_READ_MS).contains(o)));
    }

    // Property: over any run of whole periods cut into 5-min rounds that tile the time, each relay is due in exactly
    // one round per period, at the same offset in each period; and the offsets of 1,000 relays spread over the period
    // (no 5-min slice of a 30-min period holds more than a third of them). Source of truth: docs/spec/census.md#pace,
    // rule 1; docs/spec/census.md#canary ("Round": a slice of 5 min); the counts worked out here.
    #[test]
    fn spread_and_once_per_period() {
        let slice = 300_000;
        let t0 = 1_796_854_500_000;
        let of = Installation::new(1);
        let due = |id, period, from| of.point(RelayId(id), period, from, from + slice).is_some();
        let mut per_slice = [0usize; 6];
        for id in 1..=1_000u32 {
            for period in [OPEN_READ_MS, 2 * OPEN_READ_MS, down_ms(7_200_000)] {
                let rounds: Vec<i64> = (0..(2 * period / slice))
                    .map(|k| t0 + k * slice)
                    .filter(|s| due(id, period, *s))
                    .collect();
                assert_eq!(rounds.len(), 2, "{id} {period}");
                assert_eq!(rounds[1] - rounds[0], period, "{id} {period}");
            }
            let first = (0..6)
                .find(|k| due(id, OPEN_READ_MS, t0 + k * slice))
                .unwrap_or(0);
            per_slice[usize::try_from(first).unwrap_or(0)] += 1;
        }
        assert!(per_slice.iter().all(|n| *n < 334), "{per_slice:?}");
    }
}
