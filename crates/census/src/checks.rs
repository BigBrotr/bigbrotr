//! The `open` + `read` checks of a round and their `nip11` checks (docs/spec/census.md#checks, #cadence, #pace): which
//! relays are due, the budget that the census shares with collect (docs/spec/collect.md#limits), the pause of a refused
//! answer, and the check itself on a fresh connection. A round holds its rows until it ends; `cycle` stores them with
//! the round.
//!
//! Budget, before each dial, in the turn of the host (`Net::turn`), so the facts are those of the dial, not those of a
//! wait before it: the counts and the pause of the host from `Coordination::host`, read anew, so the connections of
//! collect count; the count of the relay from its `relay_status` row; then `Coordination::count_connection`, the
//! instant of the check (`at`). A host or relay at its hourly ceiling waits: the check is late, the relay is due again
//! in the next round, and no row is written. So is a check whose dial the table of the process would hold to the next
//! hour (`Turn::open`). A paused host gets `skip` `monitor` rows. A refused answer pauses the host in the table of the
//! process and in PostgreSQL, for both roles.
//!
//! The `nip11` check of a relay is a connection of its own, in a turn `GET_GAP` after the open of the relay's check,
//! with the same budget at its own time. So is each redirect of it, in a turn of the host that it leads to. A `GET` or
//! a redirect with no budget left waits for the next check of the relay.
//!
//! A check starts at its own point of the round (`Checks::round`), so the census opens no crowd of connections, and two
//! installations do not check one relay in the same second (`installation`).
//!
//! A check runs in the round of its `at`: one that would start at or after the end of its round does not start in it.
//! It is late, as at the ceiling, so the evidence of a round never holds a time of the next one. A `GET` goes with the
//! check that it follows, also past that end: it is no evidence. Its redirects have until `REDIRECT_MS` after it.
//!
//! The day counters of the relay (docs/spec/collect.md#limits, the refusal measure): each `REQ` that a check sends
//! counts as a request, each refused answer as a refusal by its answer; a refused upgrade within 24 h after a success of
//! the relay counts as refused after a success.
//!
//! Hostile relays: an open, a read and a `GET` each end at their timeout (10 s), a message is read up to `MESSAGE_MAX`
//! and a document up to `DOCUMENT_MAX`, and a relay text never enters a log.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::poll_fn;
use std::net::IpAddr;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::pace::host_interval_s;
use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::relay_state::Writer;
use bigbrotr_core::retry;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::{RelayId, unix_ms};
use bigbrotr_net::addr::{
    CONNECTIONS_PER_HOST, CONNECTIONS_PER_RELAY, Clock, Kind, LIVE_PER_HOST, LIVE_PER_RELAY, Part,
    Table,
};
use bigbrotr_net::dial::{self, DialError, Guard, Resolve, Socket};
use bigbrotr_net::fetch::{DOCUMENT_MAX, Fail, Fetch, Fetched, HttpUrl, NIP11, NotFollowed, Step};
use bigbrotr_net::msg::{ClientMsg, Filter};
use bigbrotr_net::validate::READ_TIMEOUT;
use bigbrotr_store::Store;
use bigbrotr_store::census_reads::{CensusRelay, Check as StoredCheck, DocVersion};
use bigbrotr_store::chain;
use bigbrotr_store::coordination::{Coordination, RelayLookup, UrlRow};
use bigbrotr_store::pg::rows::relay_status::{
    Outcome as Last, Refusal as Counted, RelayStatus, Socket as SocketState,
};
use bigbrotr_store::writer::{CheckKind, CheckRow};
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, SinkExt, StreamExt};
use tokio::sync::{Semaphore, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::Error;
use crate::canary;
use crate::documents::{Documents, Found, Settled};
use crate::installation::Installation;
use crate::monitor::{self, Check, Document, NoDocument, Open, Read, ReadEnd, Reader, Subject};
use crate::nip11::{self, Bad};
use crate::probe::Probes;

/// A `dormant` relay with no `recheck_at`: once a day (docs/spec/census.md#cadence).
pub const DORMANT_MS: i64 = 86_400_000;
/// Parallel checks on clearnet (start value, docs/spec/census.md#pace, rule 5).
pub const PARALLEL: usize = 200;
/// The `GET`s among them (start value). The turns of the pace go in no order, so more of them would hold up the `open`s
/// of the round, which are late once it ends.
pub const GETS: usize = 20;
/// Between two connection starts of the census on one host (start value, docs/spec/census.md#pace, rule 2), whatever
/// starts them: a check of a round, a probe of the canary, a validation attempt or a test of step 1 of the alias test,
/// in one pass or in two. Each takes the turn of its host (`Net::turn`), which counts the gap from the end of the open
/// before: the start of a connection is inside its open, after the waits of the table.
pub const HOST_GAP: Duration = Duration::from_secs(1);
/// From the end of the open before on a host to the `GET` of a NIP-11 document (start value,
/// docs/spec/census.md#pace, rule 2).
pub const GET_GAP: Duration = Duration::from_secs(20);
/// A redirect of a `GET` starts less than this after the end of the round (start value, docs/spec/census.md#pace,
/// rule 2). A check that starts at that end needs up to 100 s for its open and three redirects; past it a host to which
/// many relays redirect would hold the round for the turns of all of them.
const REDIRECT_MS: i64 = 120_000;
/// The close frame at the end waits this long at most: a relay that reads nothing does not hold the check.
const CLOSE_WAIT: Duration = Duration::from_secs(1);
/// The send of the `REQ` waits this long at most.
const SEND_WAIT: Duration = Duration::from_secs(10);
const HOUR_MS: i64 = 3_600_000;
/// A refused upgrade at most this long after a success of the relay is refused after a success
/// (docs/spec/collect.md#limits, the refusal measure).
const SUCCESS_MS: i64 = 86_400_000;

/// What the checks of a round, the probes of the canary, the validation attempts and step 1 of the alias test
/// (`catch_all`) dial with: the one guard, resolver and per-address table of the process, its clock (the waits between
/// two starts on a host), the coordination rows of the shared budget, and the turns of the hosts (`Net::turn`), which
/// all the passes of the run share.
pub struct Net<R> {
    pub(crate) guard: Guard,
    pub(crate) resolver: R,
    pub(crate) table: Table,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) coordination: Coordination,
    probe: Option<Signer>,
    turns: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<Duration>>>>>,
}

/// The turn of a host for one open of the census, to `url`: no other open of the census to the host starts while it is
/// held, nor `HOST_GAP` after its open ends. A turn with no open leaves no gap.
pub(crate) struct Turn {
    last: tokio::sync::OwnedMutexGuard<Option<Duration>>,
    clock: Arc<dyn Clock>,
    table: Table,
    url: RelayUrl,
    opened: bool,
}

impl Turn {
    /// Runs `open`, the one open of the turn, whose dial is to the URL of the turn, and ends the turn with it. `None`:
    /// the dial came to wait for the next hour (`Table::holding`). The table of the process has no new connection left
    /// for the URL or for its host in this hour, which the budget rows do not always say: no row counts a dial to a
    /// host with no relay. The open ends there, with no connection, and the turn leaves no gap: a dial that waited in
    /// the turn would hold every other open of the census to the host, and so each round, until the hour ends. The
    /// count of the dial stays in the budget rows, which were behind the table.
    pub(crate) async fn open<T>(mut self, open: impl Future<Output = T>) -> Option<T> {
        self.opened = true;
        let mut open = pin!(open);
        // The table marks the wait in the poll in which the dial comes to it.
        let done = poll_fn(|cx| match open.as_mut().poll(cx) {
            Poll::Ready(done) => Poll::Ready(Some(done)),
            Poll::Pending if self.table.holding(&self.url) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        })
        .await;
        self.opened = done.is_some();
        done
    }
}

/// The end of a turn that opened, also of one whose open is dropped before its end (a stop, a pause of the run), is the
/// last start of the host.
impl Drop for Turn {
    fn drop(&mut self) {
        if self.opened {
            *self.last = Some(self.clock.now());
        }
    }
}

impl<R> Net<R> {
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
            guard,
            resolver,
            table,
            clock,
            coordination,
            probe: None,
            turns: std::sync::Mutex::default(),
        }
    }

    /// The dialer of a run whose rounds make the write probe (`probe::Probes`) with the key of `signer`; `None`: they
    /// make none.
    pub fn with_probe(mut self, signer: Option<Signer>) -> Net<R> {
        self.probe = signer;
        self
    }

    /// The key of the write probe, when it is on.
    pub(crate) fn probe_key(&self) -> Option<&Signer> {
        self.probe.as_ref()
    }

    /// Waits for the room of one request to the host of `url` (`Table::request_room`), then for the turn of the host.
    /// The caller then reads what its dial must obey (the budget, the pause, the sockets of the host), which can change
    /// in these waits, and dials in `Turn::open`. The room comes before the open, its slot after it: a socket does not
    /// wait idle for the slot, which a relay or a proxy can close. It comes before the turn too: a wait of a minute for
    /// room holds no turn. A turn that comes once another open took the room is given back.
    pub(crate) async fn turn(&self, url: &RelayUrl) -> Turn {
        loop {
            self.table.request_room(url).await;
            let turn = self.host_turn(url, HOST_GAP).await;
            if self.table.request_room(url).now_or_never().is_some() {
                return turn;
            }
        }
    }

    /// Waits for the turn of the host of `url` (docs/spec/census.md#pace, rule 2): until no open of the census to the
    /// host is held, and `gap` has passed since the end of the last one; the opens that wait go in the order they
    /// came. The turn holds from before the waits of the table to the end of the open, so the gap between two real
    /// starts is at least `gap` whatever those waits were. Host names are those of the URL rules. It asks for no
    /// request room: a `GET` is no request (docs/spec/collect.md#limits).
    pub(crate) async fn host_turn(&self, url: &RelayUrl, gap: Duration) -> Turn {
        let host = {
            let mut turns = self.turns.lock().unwrap_or_else(PoisonError::into_inner);
            // A host that nobody holds or waits for, and whose gap has passed, has nothing left to keep.
            let now = self.clock.now();
            turns.retain(|_, t| {
                Arc::strong_count(t) > 1
                    || t.try_lock()
                        .is_ok_and(|last| last.is_some_and(|l| now < l + GET_GAP))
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
        Turn {
            last,
            clock: Arc::clone(&self.clock),
            table: self.table.clone(),
            url: url.clone(),
            opened: false,
        }
    }
}

/// The rows of the checks of one round, and what `Checks::stored` keeps of them once the round is stored.
#[derive(Debug, Default)]
pub struct Checked {
    pub rows: Vec<CheckRow>,
    /// The `nip11` checks that got a document: `Checks::settle` makes their rows.
    pub documents: Vec<Found>,
    pub seen: Seen,
}

/// The checks of a round that count only in a stored round: a round that is not stored checked none of these relays,
/// so they stay due.
#[derive(Debug, Default)]
pub struct Seen {
    /// Each `dormant` relay checked, with the time of its check.
    pub dormant: Vec<(RelayId, i64)>,
    /// Each `active` `unknown` relay checked: its first round has come.
    pub first: Vec<RelayId>,
    /// Each relay whose failure a failed probe took back (docs/spec/census.md#canary, "Checks taken back").
    pub again: HashSet<RelayId>,
    /// Each relay checked, with whether its `nip11` check was made too.
    pub nip11: Vec<(RelayId, bool)>,
    /// The version of each document (`Checks::settle`).
    pub versions: Vec<(RelayId, DocVersion)>,
}

impl Seen {
    /// Keeps only the `dormant` and the new relays of `counts`: the others are still due. So is their `nip11` check.
    pub fn keep(&mut self, counts: impl Fn(RelayId) -> bool) {
        self.dormant.retain(|(relay, _)| counts(*relay));
        self.first.retain(|relay| counts(*relay));
        self.nip11.retain(|(relay, _)| counts(*relay));
    }
}

/// The checks of a census run on the dialer of the run: the relays that the run measures, the relays that waited in
/// the last round, those that the last probe checked, those that a failed probe leaves due, the last check of each
/// `dormant` relay and the `active` `unknown` relays checked in a stored round of this run, the last check of each
/// relay that answered the census and the relays whose last check made its `nip11` check, in this run or in the stored
/// checks of the last 24 h before it, and the version of each NIP-11 document.
pub struct Checks<'n, R> {
    net: &'n Net<R>,
    of: Installation,
    /// The URLs of `[collect] relays = [list]`, read at the start of the run; `None` for `"discovered"`.
    listed: Option<HashSet<RelayUrl>>,
    late: HashSet<RelayId>,
    /// The relays that the probe at the start of the open round checked, each with whether it answered.
    probed: HashMap<RelayId, bool>,
    /// The canary pool: a `GET` leaves room for its probes (`canary::kept`).
    pool: Vec<RelayUrl>,
    /// `Seen::again` of the stored rounds, until a probe passes; then `retried`, until a round is stored.
    again: HashSet<RelayId>,
    retried: HashSet<RelayId>,
    dormant_checked: HashMap<RelayId, i64>,
    first_done: HashSet<RelayId>,
    answered: Mutex<HashMap<RelayId, i64>>,
    nip11_made: HashSet<RelayId>,
    /// The stored checks of the runs before were read into `answered` and `nip11_made` (at the first round).
    before_read: bool,
    documents: Documents,
    probes: Probes,
}

/// How the check of one relay ended.
enum Done {
    /// The `open` and the `read` row, `None` when the probe has them, and the `nip11` check that went with them.
    Rows(Box<(Option<[CheckRow; 2]>, Option<Got>)>),
    /// The host or the relay is at its hourly ceiling, in the budget rows or in the table of the process, the count
    /// failed, or the round ended before the check started: no connection, no row.
    Late,
    /// The relay became an alias or was blocked after the round began: no connection, no row.
    Left,
}

/// What a `nip11` check gave.
enum Got {
    /// No document: a failure, or a check that did not run.
    Row(CheckRow),
    Document(Found),
}

impl Got {
    /// A check that a pause skipped was not made.
    fn made(&self) -> bool {
        !matches!(self, Got::Row(row) if row.status == CheckStatus::Skip)
    }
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
            answered: Mutex::default(),
            nip11_made: HashSet::new(),
            before_read: false,
            documents: Documents::default(),
            probes: Probes::new(of),
        }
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
    /// (`Checks::probed`) gets no second check, only the `nip11` check that goes with it. Due
    /// (docs/spec/census.md#cadence): an `active` relay at its offset in the interval of its host; an `active`
    /// `unknown` relay at once, until a stored round of this run checked it; an `active` `down` relay that collect does
    /// not read at its offset in the step of the retry ladder (`down_ms`), by the age of the newest row of its state
    /// log; a `dormant` relay at its `recheck_at`, else once a day; a relay that waited in the last round, or that a
    /// failed probe left due (`Checks::retry`), at once.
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
        let registry = store.census_relays().await.map_err(Error::Store)?;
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
                    && r.network == Network::Clearnet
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
        // Every `active` relay of the host, listed or not, as `relay show` counts them (docs/spec/api.md#res-relay,
        // `host_active_relays`).
        let mut active_on: HashMap<u32, u64> = HashMap::new();
        for r in &registry.relays {
            if r.state == RelayState::Active {
                *active_on.entry(r.host).or_default() += 1;
            }
        }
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
        // The time of the check whose point is at an offset of the interval `period`.
        let at_offset = |relay, period| {
            let point = of.point(relay, period, started, finished)?;
            let left = finished.saturating_sub(begins).max(0);
            Some(begins + (point - started) * left / (finished - started))
        };
        // Owned by host: a stream of borrowed relays would make the future of the round `Send` for one lifetime only,
        // and the loop of rounds runs on a task of its own.
        let mut by_host: BTreeMap<u32, Vec<(i64, CensusRelay)>> = BTreeMap::new();
        for r in registry.relays {
            let due = match (r.state, r.health) {
                // With a list, only its relays (docs/spec/census.md#scope).
                _ if self.listed.as_ref().is_some_and(|l| !l.contains(&r.url)) => None,
                _ if self.late.contains(&r.id) || self.retried.contains(&r.id) => Some(begins),
                // Only clearnet before v0.5 (docs/spec/census.md#networks).
                _ if r.network != Network::Clearnet => None,
                (RelayState::Active, Health::Down) if collect_reads(status(&r)) => None,
                (RelayState::Active, Health::Down) => {
                    let since = changed.get(&r.id).copied();
                    let since = since.unwrap_or_else(|| unix_ms(r.state_at));
                    at_offset(r.id, down_ms(started - since))
                }
                (RelayState::Active, Health::Unknown) if !self.first_done.contains(&r.id) => {
                    Some(begins)
                }
                (RelayState::Active, _) => {
                    let active = active_on.get(&r.host).copied().unwrap_or(1);
                    at_offset(r.id, i64::from(host_interval_s(active)) * 1_000)
                }
                (RelayState::Dormant, _) => match r.recheck_at.map(unix_ms) {
                    Some(at) => {
                        let done = self.dormant_checked.get(&r.id).is_some_and(|c| *c >= at);
                        (at < finished && !done).then_some(at.max(begins))
                    }
                    None => at_offset(r.id, DORMANT_MS),
                },
                _ => None,
            };
            if let Some(point) = due {
                by_host.entry(r.host).or_default().push((point, r));
            }
        }
        let (hosts, probes) = tokio::join!(
            self.hosts(by_host, &probed, clock, finished),
            self.probes
                .round(self.net, store, clock, to_probe, started, finished)
        );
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
                Done::Rows(done) => {
                    let (rows, nip11) = *done;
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
                        let made = nip11.as_ref().is_some_and(Got::made);
                        out.seen.nip11.push((r.id, made));
                    }
                    out.rows.extend(rows.into_iter().flatten());
                    match nip11 {
                        Some(Got::Row(row)) => out.rows.push(row),
                        Some(Got::Document(found)) => out.documents.push(found),
                        None => {}
                    }
                }
            }
        }
        Ok(out)
    }

    /// The rows of the documents that the checks of a round found (`Checked::documents`), and the `docs` rows that they
    /// need, once every round before is stored (`documents`).
    pub async fn settle(&self, store: &Store, found: Vec<Found>) -> Result<Settled, Error> {
        self.documents.settle(store, found).await
    }

    /// Reads what the checks of the runs before say of this one, from the 24 h before `started`. Into `answered` the
    /// newest census `read` row of each relay that says that the relay answered (`monitor::answered`): the success time
    /// of a relay survives a restart of the census (docs/spec/collect.md#limits, the refusal measure). collect's
    /// answered connections are in its status row. Into `nip11_made` the relays whose last check made its `nip11`
    /// check.
    async fn read_before(&mut self, store: &Store, started: i64) -> Result<(), Error> {
        let from = system_time(started.saturating_sub(SUCCESS_MS));
        self.nip11_made
            .extend(store.nip11_checked(from).await.map_err(Error::Store)?);
        let rows = store
            .census_rows(from, system_time(started))
            .await
            .map_err(Error::Store)?;
        // In `at` order, so the last one of a relay is its newest.
        for row in rows {
            if let (Writer::Census, StoredCheck::Read(read)) = (row.writer, row.check)
                && monitor::answered(read.status, read.reason, read.auth_challenge)
            {
                self.successes().insert(row.relay, row.at_ms);
            }
        }
        self.before_read = true;
        Ok(())
    }

    /// Keeps the checks of a stored round (`Checked::seen`): a `dormant` relay with a `recheck_at` is due again only
    /// once its `recheck_at` is after its last check, an `active` `unknown` relay checked has had its first round, the
    /// relays that a failed probe left due wait for `retry`, and a relay whose check made its `nip11` check makes the
    /// next one without it.
    pub fn stored(&mut self, seen: Seen) {
        for (relay, made) in seen.nip11 {
            if made {
                self.nip11_made.insert(relay);
            } else {
                self.nip11_made.remove(&relay);
            }
        }
        self.documents.stored(seen.versions);
        self.dormant_checked.extend(seen.dormant);
        self.first_done.extend(seen.first);
        self.retried.clear();
        self.again.extend(seen.again);
    }

    /// The last probe passed: the relays that a failed probe left due are due in the next round.
    pub fn retry(&mut self) {
        self.retried.extend(self.again.drain());
    }

    /// `rows` are the checks of the probe at the start of the next round, and rows of it: a relay with a result there
    /// gets no second `open` in that round. A failure that says nothing of the relay (`unknown`) is no result, nor
    /// is the `open` `ok` before it: a relay that takes the `REQ` and never answers is still to be judged.
    pub fn probed(&mut self, rows: &[CheckRow]) {
        self.probed = rows
            .iter()
            .filter(|r| match r.status {
                CheckStatus::Fail => true,
                CheckStatus::Ok => r.kind == CheckKind::Read,
                CheckStatus::Unknown | CheckStatus::Skip => false,
            })
            .map(|r| {
                let answered = monitor::answered(r.status, r.reason, r.auth_challenge);
                (RelayId(r.relay), r.kind == CheckKind::Read && answered)
            })
            .collect();
    }

    /// `pool` is the canary pool from now on.
    pub fn pool(&mut self, pool: &[RelayUrl]) {
        if self.pool != pool {
            self.pool = pool.to_vec();
        }
    }

    fn successes(&self) -> MutexGuard<'_, HashMap<RelayId, i64>> {
        self.answered.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The checks of a round, each with its start: the relays of one host one after the other, the hosts side by side,
    /// at most `PARALLEL` checks at once.
    async fn hosts(
        &self,
        by_host: BTreeMap<u32, Vec<(i64, CensusRelay)>>,
        probed: &HashMap<RelayId, bool>,
        clock: &dyn chain::Clock,
        finished: i64,
    ) -> Vec<(CensusRelay, Done)> {
        let starts: BTreeSet<i64> = by_host.values().flatten().map(|(at, _)| *at).collect();
        // One wait on the clock for the whole round, which every host follows.
        let (reached, time) = watch::channel(i64::MIN);
        let places = [PARALLEL, GETS].map(Semaphore::new);
        let mut running: FuturesUnordered<_> = by_host
            .into_values()
            .map(|mut relays| {
                relays.sort_by_key(|(at, _)| *at);
                let (mut time, places) = (time.clone(), &places);
                async move {
                    let mut done = Vec::with_capacity(relays.len());
                    for (at, r) in relays {
                        // The round holds the sender, and never closes the places.
                        let _ = time.wait_for(|t| *t >= at).await;
                        let probe = probed.get(&r.id).copied();
                        let d = self.relay(&r, probe, clock, finished, places).await;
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
            tokio::select! {
                // The checks of a start go on before the clock is asked for the next one.
                biased;
                done = running.next() => match done {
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

    /// The check of one relay in the round that ends at `finished`: the `open` and the `read`, which `probe` replaces
    /// (whether the relay answered the probe), then the `nip11` check when it is due with them. It holds one of
    /// the first `places` while it can have a connection, and of the second ones too for a `GET`. The turn of the host
    /// comes before the place: a check that waited with a place for the turn of a redirect, which waits for a place,
    /// could hold the round for ever.
    async fn relay(
        &self,
        r: &CensusRelay,
        probe: Option<bool>,
        clock: &dyn chain::Clock,
        finished: i64,
        places: &[Semaphore; 2],
    ) -> Done {
        let rows = if probe.is_some() {
            None
        } else {
            match self.open_read(r, clock, finished, &places[0]).await {
                Ok(rows) => Some(rows),
                Err(done) => return done,
            }
        };
        let answered = probe.unwrap_or_else(|| {
            rows.as_ref().is_some_and(|[_, read]| {
                monitor::answered(read.status, read.reason, read.auth_challenge)
            })
        });
        let got = match (self.nip11_due(r, answered), &rows) {
            (false, _) => None,
            // The pause that skipped the check skips its `GET`.
            (true, Some([open, _])) if open.status == CheckStatus::Skip => {
                let s = Subject {
                    relay: r.id,
                    host: r.host,
                    at_ms: open.at_ms,
                };
                Some(Got::Row(Check::Paused(CheckKind::Nip11).row(s)))
            }
            (true, _) => self.nip11(r, clock, finished, places).await,
        };
        Done::Rows(Box::new((rows, got)))
    }

    /// Whether a check of `r` has a `nip11` check (docs/spec/census.md#cadence): each one after a check that had none,
    /// also when the `open` failed; for a `down` or a `dormant` relay only one that it `answered`.
    fn nip11_due(&self, r: &CensusRelay, answered: bool) -> bool {
        match (r.state, r.health) {
            (RelayState::Active, Health::Down) | (RelayState::Dormant, _) => answered,
            _ => !self.nip11_made.contains(&r.id),
        }
    }

    /// The shared budget of a redirect of the `GET` of `r` to `url` at `at_ms`, read in the turn of its host, and its
    /// count. On the host of `r` a URL that is no relay counts in the row of `r`, every other one in the row that
    /// `Coordination::url_host` gives. On another host that row keeps the part of live, and so does the host: hostile
    /// relays that redirect to a relay must not take from it the connections of its live socket. `Err`: the redirect is
    /// not followed, whatever the budget.
    async fn redirect_budget(
        &self,
        r: &CensusRelay,
        url: &RelayUrl,
        at_ms: i64,
    ) -> Result<Result<(), Held>, NotFollowed> {
        let near = url.host() == r.url.host();
        let at = system_time(at_ms);
        let coordination = &self.net.coordination;
        let found = match coordination.url_host(url, at).await {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(relay = r.id.0, error = %e, "the budget of a redirect is not read: the check waits");
                return Ok(Err(Held::Late));
            }
        };
        let own = |row: &UrlRow| row.url == url.as_str();
        match &found {
            Some((row, _)) if near && (*url == r.url || !own(row)) => {
                return Ok(self
                    .net
                    .budget(r, at_ms, self.kept(r.url.as_str(), at_ms))
                    .await
                    .map(|_| ()));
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
        let Some((row, host)) = found else {
            return Ok(Ok(()));
        };
        let kept = self.kept(&row.url, at_ms);
        let (of_relay, of_host) = match near {
            true => (kept, 0),
            false => (kept.max(LIVE_PER_RELAY), LIVE_PER_HOST),
        };
        let conns = |n: Result<usize, _>| n.unwrap_or(usize::MAX);
        if conns(row.conns_hour.try_into()).saturating_add(of_relay) >= CONNECTIONS_PER_RELAY
            || conns(host.conns_hour.try_into()).saturating_add(of_host) >= CONNECTIONS_PER_HOST
        {
            return Ok(Err(Held::Late));
        }
        Ok(coordination.count_url(url, at).await.map(|_| ()).map_err(|e| {
            tracing::warn!(relay = r.id.0, error = %e, "a connection is not counted: the check waits");
            Held::Late
        }))
    }

    /// The connections of its hour that a `GET` at `at_ms` leaves the relay `url` for the probes of the canary.
    fn kept(&self, url: &str, at_ms: i64) -> usize {
        match self.pool.iter().any(|p| p.as_str() == url) {
            true => canary::kept(self.pool.len(), at_ms),
            false => 0,
        }
    }

    /// The `open` and the `read` of `r` in the round that ends at `finished`, from the turn of its host on: the budget,
    /// the connection, then the pause of a refused answer. `Err`: no row.
    async fn open_read(
        &self,
        r: &CensusRelay,
        clock: &dyn chain::Clock,
        finished: i64,
        places: &Semaphore,
    ) -> Result<[CheckRow; 2], Done> {
        // A round that has ended waits for no turn: another pass can hold it for a whole attempt.
        if clock.now_ms() >= finished {
            return Err(Done::Late);
        }
        let turn = self.net.turn(&r.url).await;
        // The round never closes the places.
        let _place = places.acquire().await;
        let at_ms = clock.now_ms();
        if at_ms >= finished {
            return Err(Done::Late);
        }
        let s = Subject {
            relay: r.id,
            host: r.host,
            at_ms,
        };
        let Room {
            status,
            host_sockets,
        } = match self.net.budget(r, at_ms, 0).await {
            Ok(room) => room,
            Err(Held::Paused) => {
                return Ok([CheckKind::Open, CheckKind::Read].map(|k| Check::Paused(k).row(s)));
            }
            Err(Held::Late) => return Err(Done::Late),
            Err(Held::Left) => return Err(Done::Left),
        };
        let Some((open, read, requested)) = self.net.open_read(turn, &r.url, host_sockets).await
        else {
            return Err(Done::Late);
        };
        self.ended(
            s,
            &r.url,
            status.as_deref(),
            (&open, read.as_ref(), requested),
        )
        .await;
        Ok([Check::Open(open).row(s), Check::Read(read).row(s)])
    }

    /// The `GET` of the NIP-11 document of `r` in the round that ends at `finished`, in a turn of its host `GET_GAP`
    /// after the open before (docs/spec/census.md#pace, rule 2), and each redirect of it in a turn of the host that it
    /// leads to: collect counts on one connection a turn. An answer pauses no host: the `refused` class is of an upgrade
    /// and of a request (docs/spec/census.md#refused). `None`: a connection of it was late, or the relay left, and the
    /// log says which; the next check of the relay makes the `GET` again.
    async fn nip11(
        &self,
        r: &CensusRelay,
        clock: &dyn chain::Clock,
        finished: i64,
        places: &[Semaphore; 2],
    ) -> Option<Got> {
        let none = |why: &'static str| {
            tracing::debug!(
                relay = r.id.0,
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
            let turn = self.net.host_turn(&url, GET_GAP).await;
            let _get = places[1].acquire().await;
            let _place = places[0].acquire().await;
            let now = clock.now_ms();
            let s = Subject {
                relay: r.id,
                host: r.host,
                at_ms: *start.get_or_insert(now),
            };
            let budget = match redirect {
                None => self
                    .net
                    .budget(r, now, self.kept(r.url.as_str(), now))
                    .await
                    .map(|_| ()),
                Some(_) if now >= finished.saturating_add(REDIRECT_MS) => {
                    return none("the turn of its redirect came too long after the round");
                }
                Some(status) => match self.redirect_budget(r, &url, now).await {
                    Ok(budget) => budget,
                    Err(why) => break (s, Err(Fail::Redirect { status, why })),
                },
            };
            match budget {
                Ok(()) => {}
                Err(Held::Paused) => {
                    return Some(Got::Row(Check::Paused(CheckKind::Nip11).row(s)));
                }
                Err(Held::Late) => return none("the shared budget let no connection of it go"),
                Err(Held::Left) => return none("it is an alias or blocked now"),
            }
            let step = get.step(&self.net.guard, &self.net.resolver, &self.net.table);
            match turn.open(step).await {
                Some(Ok(Step::Redirect { status, to })) => {
                    redirect = Some(status);
                    get = to;
                }
                Some(Ok(Step::Done(got))) => break (s, Ok(got)),
                Some(Err(e)) => break (s, Err(e)),
                None => return none("its connection would wait for the next hour"),
            }
        };
        Some(match document(fetched) {
            Ok((document, body)) => {
                let norm = document.doc_norm;
                let row = Check::Nip11(Ok(document)).row(s);
                Got::Document(self.documents.found(row, norm, body))
            }
            Err(why) => Got::Row(Check::Nip11(Err(why)).row(s)),
        })
    }

    /// What a check of `url`, the relay of `s`, leaves once it has ended (`Net::open_read`), of a round or of a probe of
    /// the canary: its `REQ` and its refused answer in the day counters of the relay, the pause of the host for both
    /// roles after a refused answer, and the time of an answer. `status`: the row of the relay before the check.
    pub(crate) async fn ended(
        &self,
        s: Subject,
        url: &RelayUrl,
        status: Option<&RelayStatus>,
        (open, read, requested): (&Open, Option<&Read>, bool),
    ) {
        let table = &self.net.table;
        if requested {
            self.net.requests(s.relay, s.at_ms, 1).await;
        }
        let refused = monitor::refusal(open, read, s.at_ms);
        // The first answer that is no 403 after the 403 rule ends the run of refusals of the host, and a refusal among
        // them is the first of a new run (docs/spec/collect.md#backoff, rule 7).
        let ruled = status.is_some_and(|s| s.refused_daily);
        if ruled && !matches!(refused, Some((Refusal::Http(403), _))) {
            table.end_refusals(url);
        }
        if let Some((refusal, own)) = refused {
            let spread = rand::random_range(
                -bigbrotr_core::refusal::SPREAD_PERMILLE..=bigbrotr_core::refusal::SPREAD_PERMILLE,
            );
            let pause = table.refused(url, refusal, own, spread);
            // A refused request on an open socket is never refused after a success: only a refused upgrade is.
            let upgrade = matches!(open.failure, Some(DialError::Http(_)));
            let after_success = upgrade
                && self
                    .success_ms(s.relay, status)
                    .is_some_and(|t| (0..=SUCCESS_MS).contains(&(s.at_ms - t)));
            self.net
                .refusal(s.relay, s.at_ms, pause, refusal, after_success)
                .await;
        } else if read.is_some_and(|r| matches!(r.end, ReadEnd::Eose | ReadEnd::Event)) {
            table.on_success(url);
        }
        if read.is_some_and(Read::answered) {
            self.successes().insert(s.relay, s.at_ms);
        }
    }

    /// The success time of `relay` (docs/spec/collect.md#limits, the refusal measure): the newest of its last check
    /// that it answered (`answered`), the answered new connection of collect and the last event on collect's live
    /// socket that its status row holds.
    fn success_ms(&self, relay: RelayId, status: Option<&RelayStatus>) -> Option<i64> {
        let collect = status.map(|s| &s.tick).into_iter().flat_map(|t| {
            [
                t.outcome_at.filter(|_| t.outcome == Some(Last::Answered)),
                t.live_event_at,
            ]
        });
        collect
            .flatten()
            .map(unix_ms)
            .chain(self.successes().get(&relay).copied())
            .max()
    }
}

impl<R: Resolve + Sync> Net<R> {
    /// The shared budget of one connection to `r` at `at_ms`, read in the turn of its host, and its count; it leaves
    /// the relay `kept` connections of its hour. Its rows of PostgreSQL are those of this time: the round began up to a
    /// slice before.
    pub(crate) async fn budget(
        &self,
        r: &CensusRelay,
        at_ms: i64,
        kept: usize,
    ) -> Result<Room, Held> {
        let at = system_time(at_ms);
        let coordination = &self.coordination;
        let read = async {
            let relay = coordination.measured(r.id).await?;
            Ok::<_, bigbrotr_store::Error>((relay, coordination.host(r.host, at).await?))
        };
        let (status, host) = match read.await {
            Ok((RelayLookup::NoRelay, _)) => return Err(Held::Left),
            Ok((RelayLookup::NoRow, host)) => (None, host),
            Ok((RelayLookup::Row(row), host)) => (Some(row), host),
            Err(e) => {
                tracing::warn!(relay = r.id.0, error = %e, "the budget of a host is not read: the check waits");
                return Err(Held::Late);
            }
        };
        if host.refused_until.is_some_and(|u| u > at) || self.table.paused(&r.url).is_some() {
            return Err(Held::Paused);
        }
        let host_hour = usize::try_from(host.conns_hour).unwrap_or(usize::MAX);
        if host_hour >= CONNECTIONS_PER_HOST || full(status.as_deref(), at_ms, kept) {
            return Err(Held::Late);
        }
        if let Err(e) = coordination.count_connection(r.id, at).await {
            tracing::warn!(relay = r.id.0, error = %e, "a connection is not counted: the check waits");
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

    /// Counts `requests` that went out to `relay` at `at_ms`, in its day.
    pub(crate) async fn requests(&self, relay: RelayId, at_ms: i64, requests: u32) {
        for _ in 0..requests {
            let counted = self.coordination.count_request(relay, system_time(at_ms));
            if let Err(e) = counted.await {
                tracing::warn!(relay = relay.0, error = %e, "a request is not counted");
            }
        }
    }

    /// Tells both roles of `refusal`, the answer of `relay` at `url` to a check of `at_ms`: `pause`, the pause of its
    /// host in the table, and its count in the day of the relay. `after_success`: docs/spec/collect.md#limits, the
    /// refusal measure.
    pub(crate) async fn refusal(
        &self,
        relay: RelayId,
        at_ms: i64,
        pause: Pause,
        refusal: Refusal,
        after_success: bool,
    ) {
        let at = system_time(at_ms);
        let wait = i32::try_from(pause.wait_s).unwrap_or(i32::MAX);
        let until = system_time(pause.until_ms);
        if let Err(e) = self.coordination.pause_host(relay, at, until, wait).await {
            tracing::warn!(relay = relay.0, error = %e, "the pause of a host is not written");
        }
        let counted = self
            .coordination
            .count_refusal(relay, at, counted(refusal), after_success);
        if let Err(e) = counted.await {
            tracing::warn!(relay = relay.0, error = %e, "a refusal is not counted");
        }
    }

    /// The `open` on a fresh connection to `url`, in the `turn` of its host, and, when it opened, the `read` on its
    /// socket: the check of a relay, and the random path of step 1 of the alias test (`catch_all`); and whether the
    /// `REQ` of the read went out. The turn ends with the open: the read holds no other open back. `host_sockets` goes
    /// into the `open` row only. `None`: no connection, as the dial would wait for the next hour (`Turn::open`).
    pub(crate) async fn open_read(
        &self,
        turn: Turn,
        url: &RelayUrl,
        host_sockets: u16,
    ) -> Option<(Open, Option<Read>, bool)> {
        self.open_read_on(turn, &self.resolver, url, host_sockets)
            .await
    }

    /// `open_read` on the addresses that `resolver` gives.
    pub(crate) async fn open_read_on(
        &self,
        turn: Turn,
        resolver: &impl Resolve,
        url: &RelayUrl,
        host_sockets: u16,
    ) -> Option<(Open, Option<Read>, bool)> {
        let net = self;
        let dialed = turn.open(dial::dial(
            url,
            &net.guard,
            resolver,
            &net.table,
            Kind::Other,
            monitor::MESSAGE_MAX,
        ));
        Some(match dialed.await? {
            Err(failed) => {
                let failed = *failed;
                let peer = failed.peer.map(|p| p.ip());
                let open = Open {
                    failure: Some(failed.reason),
                    phases: failed.phases,
                    families: failed.families.settled().await,
                    peer,
                    kept: failed.kept,
                    cdn: peer.and_then(|ip| net.table.cdn(ip)).map(str::to_owned),
                    host_sockets,
                };
                (open, None, false)
            }
            Ok(dialed) => {
                let peer: Option<IpAddr> = dialed.socket.peer.map(|p| p.ip());
                let mut socket = dialed.socket;
                let ((read, requested), families) = tokio::join!(
                    read(&mut socket, &net.table, url),
                    dialed.families.settled()
                );
                let _ = tokio::time::timeout(CLOSE_WAIT, socket.ws.close(None)).await;
                let open = Open {
                    failure: None,
                    phases: dialed.phases,
                    families,
                    peer,
                    kept: Default::default(),
                    cdn: peer.and_then(|ip| net.table.cdn(ip)).map(str::to_owned),
                    host_sockets,
                };
                (open, Some(read), requested)
            }
        })
    }
}

/// The NIP-11 document of an answer, with its body (docs/spec/census.md#checks, row `nip11`).
fn document(fetched: Result<Fetched, Fail>) -> Result<(Document, String), NoDocument> {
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

/// `["REQ", SUB, {"limit":1}]` with a request slot of the host, then its answer until `READ_TIMEOUT` after the send;
/// and whether the `REQ` went out.
async fn read(socket: &mut Socket, table: &Table, url: &RelayUrl) -> (Read, bool) {
    let reader = Reader::default();
    let Ok(slot) = table.request(url).await else {
        return (reader.read(ReadEnd::Paused), false);
    };
    let req = ClientMsg::Req {
        sub: monitor::SUB.to_owned(),
        filter: Filter {
            limit: Some(1),
            ..Filter::default()
        },
    };
    let sent = tokio::time::timeout(SEND_WAIT, socket.ws.send(Message::text(req.encode()))).await;
    drop(slot);
    if !matches!(sent, Ok(Ok(()))) {
        return (reader.read(ReadEnd::Broken), false);
    }
    let start = Instant::now();
    let deadline = start + READ_TIMEOUT;
    let mut reader = reader;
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
        return (reader.read(end), true);
    }
}

/// Whether the relay of `status`, its row in the shared budget, has all its new connections of the UTC hour of `at_ms`
/// but the last `kept`, those of every role together (docs/spec/collect.md#limits).
pub(crate) fn full(status: Option<&RelayStatus>, at_ms: i64, kept: usize) -> bool {
    let hour = at_ms - at_ms.rem_euclid(HOUR_MS);
    let conns = status
        .filter(|s| s.hour_start.map(unix_ms) == Some(hour))
        .map_or(0, |s| usize::try_from(s.conns_hour).unwrap_or(0));
    conns.saturating_add(kept) >= CONNECTIONS_PER_RELAY
}

/// The key of `refusal` in `refusals_day` (docs/spec/data.md#postgresql).
fn counted(refusal: Refusal) -> Counted {
    match refusal {
        Refusal::Http(429) => Counted::Http429,
        Refusal::Http(403) => Counted::Http403,
        // The refused class holds one more status: 503 with `Retry-After` (`Refusal::from_upgrade`).
        Refusal::Http(_) => Counted::Http503,
        Refusal::ClosedRateLimited => Counted::RateLimited,
        Refusal::Notice => Counted::Notice,
    }
}

/// Collect reads a relay when its socket state is `connected` or `backoff`: its live socket, or its own connection
/// attempts, are the rounds of the relay (docs/spec/census.md#cadence, `active` · down).
fn collect_reads(status: Option<&RelayStatus>) -> bool {
    status.is_some_and(|s| matches!(s.tick.socket, SocketState::Connected | SocketState::Backoff))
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
    use bigbrotr_core::pace::OPEN_READ_MS;

    use super::*;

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
            for period in [OPEN_READ_MS, 2 * OPEN_READ_MS, down_ms(2 * HOUR_MS)] {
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
