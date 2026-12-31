//! One actor per relay (docs/spec/collect.md#live, docs/spec/collect.md#backoff, docs/spec/collect.md#verification):
//! it keeps one socket to the relay with the live subscription, admits each event, and reports each session with
//! its true start, end and status, so that no session claims coverage that it did not have.
//!
//! v0.1: live, keepalive, recovery, the failure ladder and the 1% rule. v0.2: one `Report` type for everything the
//! actor tells collect, the byte permit of each copy, `Limits`, the kind policy and the fingerprints of the dedupe
//! map in `Shared`, and the history queue (`history`) with the paged REQ walk and its spot checks, the NIP-77
//! session, and the refused class: a refusal pauses the whole host, halves its request rate and never moves the
//! failure ladder. Every request of both parts goes out through `request`, with its slot of the host ceiling. The
//! live filter from the kind policy (`core::policy::Kinds`). The brakes of the live reads (the token bucket, the live permit,
//! the message pool before a large message, `Handle::hold_reads`, a full channel
//! to collect) with the pause limit, the 60 s restart and the no-thrash hour, `Handle::live`, and the 24 h renewal.
//! The bandwidth budget of the history reads (`crate::bandwidth`), and the count of the bytes read per method. The
//! status snapshot of the relay for collect's status row (`status`, `Handle::status`), with the wait of a history
//! request for its host (`Status::host_wait`). The checks of every copy on the verify pool of the process
//! (`Shared::verify`). With `Shared::auth`, NIP-42 AUTH after a refused read (`crate::auth`): a live `REQ`, a recovery
//! or a history walk that the relay refused with `auth-required:` or `restricted:` goes out once more, as a new
//! session with `access = auth`, after the one `AUTH` of its socket got `OK true`.

mod asks;
mod history;
mod live;
mod own;
pub mod status;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bigbrotr_core::asks::Asks;
use bigbrotr_core::doc::Limitation;
use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::policy::{KindClass, Kinds, LiveLists};
use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::verify::{Admitted, Reject, admit};
use bigbrotr_core::{
    Access, Event, EventId, Kind, KindPolicy, Method, Received, RelayId, Window, parse,
};
use futures_util::SinkExt;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::addr::{self, Clock, RequestSlot, Table};
use crate::auth::Identity;
use crate::bandwidth::Bandwidth;
use crate::dial::{self, DialError, Family, Guard, Kept, Phases, Resolve, Socket};
use crate::msg::RelayMsg;
use crate::neg::{self, ListPermit, ListRoom, Local};
use crate::probe::Probed;
use crate::reading::Settled;
use crate::refused::{self, Answer};
use crate::verify::Verify;
use asks::HistoryFilter;
use history::{History, Work};
use live::Actor;
pub use live::UNHEARD;
use own::Own;
pub use own::OwnFault;
use status::{Fault, NoLive, Outcome, ReqFilter};

/// The 1% rule: a session ends `violation` when its bad ids and signatures are more than `Limits::invalid_permille`
/// of the copies it received and at least this many.
const INVALID_MIN: u64 = 10;
/// A WebSocket message may hold one event of `max_event_size` and its frame (docs/spec/config.md#event-size).
const MESSAGE_SLACK: usize = 1024;
/// A clean stop waits this long at most for its goodbye to the relay.
const GOODBYE_WAIT: Duration = Duration::from_secs(1);
/// A send that the relay has not taken after this long ends the socket: a relay that stops reading fills the
/// socket buffers, and a send without a limit would then hold the actor, its timers and its stop forever. The actor
/// reads nothing while a send waits, so the start value is the live pause limit (docs/spec/collect.md#live).
const SEND_WAIT: Duration = Duration::from_secs(10);

/// The limits of the actors of one installation. `start` gives the start values of the spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// A copy whose canonical size is above it is `too_large` (docs/spec/config.md#event-size).
    pub max_event_size: u32,
    /// The token bucket of a live subscription: events a second, and the burst (docs/spec/collect.md#live).
    pub live_per_s: u32,
    pub burst: u32,
    /// The largest WebSocket message of a socket, and inside a NIP-77 session (docs/spec/flow.md#path, step 2).
    pub message_max: usize,
    pub neg_message_max: usize,
    /// The need and have ids that a reconciliation keeps at most before its window is cut
    /// (docs/spec/flow.md#neg-lists).
    pub neg_kept_max: usize,
    /// Seconds without an answer inside a request: a history request ends `interrupted`
    /// (docs/spec/collect.md#req-walk, rule 8). `silent_tor_s` is the limit of a Tor relay.
    pub silent_s: u32,
    pub silent_tor_s: u32,
    /// The 1% rule (docs/spec/collect.md#verification), in thousandths of the copies received: an integer, so that
    /// 10 bad of 1,000 is exactly at the limit and not above it.
    pub invalid_permille: u32,
}

/// The most ids of one request by ids (docs/spec/collect.md#class, "Limits from measurement").
const IDS_PER_FILTER: usize = 500;
/// An id in a request: its 64 hex digits, their quotes and the comma.
const ID_BYTES: usize = 67;
/// What a message of history holds beside its ids or its NIP-77 frame, at most: the names of the message and of the
/// subscription, and the times and the kinds of the filter.
const MESSAGE_REST: usize = 1_024;

impl Limits {
    /// The start values for `max_event_size`.
    pub fn start(max_event_size: u32) -> Self {
        Self {
            max_event_size,
            live_per_s: 500,
            burst: 5_000,
            message_max: usize::try_from(max_event_size)
                .unwrap_or(usize::MAX)
                .saturating_add(MESSAGE_SLACK),
            neg_message_max: 2 << 20,
            neg_kept_max: neg::KEPT_MAX,
            silent_s: 30,
            silent_tor_s: 90,
            invalid_permille: 10,
        }
    }
}

/// What collect asks of the past of a relay (`Handle::read`).
#[derive(Clone, Debug)]
pub struct Order {
    /// On `created_at`.
    pub window: Window,
    pub part: Part,
    /// The events of one question.
    pub events: usize,
    /// A second at or below which the relay has an event, so that it can show that it answers.
    pub proof: u64,
    /// The copies that are known there: the relay is read by its lists. `None`: by pages.
    pub known: Option<Local>,
    /// The longest time that the relay keeps its place while others wait.
    pub turn: Duration,
}

/// Which kinds a reading of the past asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// Every kind that history keeps.
    All,
    /// Those of the present state of people: they are read below the oldest second that the installation wants too.
    Present,
}

/// A reading of a relay begins, one of the past or a live one. A relay has at most one of each at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Began {
    pub relay: RelayId,
    /// Unix milliseconds. With the relay and the method it names the reading.
    pub started_ms: i64,
    pub access: Access,
    /// `Neg`: by the lists of the relay.
    pub method: Method,
    /// The `created_at` that is asked; empty for a live one.
    pub window: Window,
    /// `None`: every kind.
    pub kinds: Option<Arc<[Kind]>>,
}

/// What collect says to `Report::Judge`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    /// To ask by id; none: all that is settled is judged.
    pub ask: Vec<EventId>,
    /// All from this second up is judged already.
    pub judged: u64,
}

/// A reading as far as it got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub relay: RelayId,
    pub started_ms: i64,
    pub ended_ms: i64,
    pub access: Access,
    pub method: Method,
    /// A reading of the past reached the second from which all is settled and judged. `reached` says nothing for a live one:
    /// it heard what came between its start and its end.
    pub end: End,
    /// The events of the answers, also those that are not stored.
    pub received: u64,
    /// Those that are not stored, by reason.
    pub rejected: BTreeMap<String, u32>,
    pub bytes: u64,
    /// Whether the relay compares lists (NIP-77), when the reading showed it.
    pub has_lists: Option<bool>,
}

/// What a session cost: `SessionEnd::{messages, bytes, pages}`. Each message counts in one session only.
#[derive(Clone, Copy, Debug, Default)]
struct Cost {
    messages: u64,
    bytes: u64,
    pages: u64,
}

impl Cost {
    /// One message with a payload of `len` bytes.
    fn message(len: usize) -> Self {
        Self {
            messages: 1,
            bytes: u64::try_from(len).unwrap_or(u64::MAX),
            pages: 0,
        }
    }

    /// `bytes` of a message above the message limit, as they are read and dropped: `messages` is 1 with the first.
    fn dropped(messages: u64, bytes: u64) -> Self {
        Self {
            messages,
            bytes,
            pages: 0,
        }
    }
}

impl std::ops::AddAssign for Cost {
    fn add_assign(&mut self, more: Self) {
        self.messages = self.messages.saturating_add(more.messages);
        self.bytes = self.bytes.saturating_add(more.bytes);
        self.pages = self.pages.saturating_add(more.pages);
    }
}

/// What an actor sends to collect.
#[derive(Debug)]
pub enum Report {
    Began(Began),
    /// A copy that passed `admit`, with the permit of the bytes it was read in, which travels with it to the acknowledged
    /// epoch. A copy that failed never leaves the actor, only its count.
    Copy {
        copy: Admitted,
        permit: Permit,
    },
    /// The reading of the past got through this time, under the one before; its copies came before.
    Settled {
        relay: RelayId,
        settled: Settled,
    },
    /// What the relay announces by NIP-77 of this time: `ids`, which are not known there; and `gone`, which are known there and
    /// it announces no more. The known ones that are not in `gone` are there. The reading waits for `reply`: those of `ids`
    /// whose body the record lacks. `room` is that of the ids in memory.
    Announced {
        relay: RelayId,
        window: Window,
        ids: Vec<EventId>,
        gone: Vec<EventId>,
        room: ListPermit,
        reply: oneshot::Sender<Vec<EventId>>,
    },
    /// All from second `from` up is settled, and the known copies there that did not come are judged now: collect names those
    /// that are asked once by id, until it names none. `given`: what came of those that it named before; `None`, the first
    /// time. `so_far`: what the reading counts until now, so that its row is true also when a kill ends it here.
    Judge {
        relay: RelayId,
        from: u64,
        given: Option<HashSet<EventId>>,
        so_far: Ended,
        reply: oneshot::Sender<Verdict>,
    },
    /// A live reading goes on, and this is what it heard until now.
    SoFar(Ended),
    Ended(Ended),
    /// A copy of a kind at `skip` whose id a NIP-77 set can hold: a body that a fetch asked, of any kind, and in every
    /// other session one of a kind that relays store, so no ephemeral one. Its signature and its id are not checked:
    /// collect holds the id as skipped only when it is the SHA-256 of the content (docs/spec/collect.md#dedupe-map, fill
    /// rule 4), so a NIP-77 session does not fetch it again.
    Skipped(Skipped),
    /// The end of a fetch of richer bodies (`Handle::fetch`); its copies came before. None comes after a stop.
    Fetched {
        relay: RelayId,
        /// The relay answered without them.
        missed: Vec<EventId>,
        /// They were not asked, or their answer broke for the reason `broken`.
        unsent: Vec<EventId>,
        broken: Option<Reason>,
        rejected: BTreeMap<String, u32>,
    },
    /// The relay refused us (docs/spec/collect.md#backoff); `retry_after_s` is its own wait, when it gave one.
    Refused {
        relay: RelayId,
        refusal: Refusal,
        retry_after_s: Option<u32>,
    },
    /// With `Shared::evidence`: one dial of the live or the history socket (the history socket also carries the
    /// spot checks and the body fetches). A dial that found no live place on any address (`DialError::Revisit`), or
    /// that met the pause of the host (`DialError::Paused`), tried no connection and gives none.
    Dial(Box<Dial>),
    /// With `Shared::evidence`: the first answer of a live `REQ` that went out at `asked_ms`, decided when its frame
    /// is read, before it waits for its permit. `ms`: from the `REQ` to the answer on the monotonic clock, as the
    /// phases of a dial, so never negative and not moved by a step of the system clock; `None` when reading stopped
    /// in between (a hold of collect or another brake of ours), as the time of the answer is then not known
    /// (docs/spec/census.md#check-result). The limit of `Silence` (`Ctx::silent`) counts only the time in which the
    /// socket was read. A socket that ends before any answer and before the silence limit gives none.
    Answered {
        relay: RelayId,
        asked_ms: i64,
        ms: Option<i64>,
        answer: FirstAnswer,
    },
    /// With `Shared::evidence`: what one socket part of the actor (live, or history) received in one bucket. Each
    /// part reports a bucket at its end on the clock of the table, whatever it waits for; the live part also at the end
    /// of its socket, the history part at the end of a work item. Two reports of one relay and bucket add up.
    Delivered(Delivered),
    /// Sent by the reader of the channel and by no actor. The channel gives its places in the order in which the
    /// senders asked for them, so when this comes back each report that an actor sent, or waited to send, before
    /// `at_ms` has been read.
    Mark {
        at_ms: i64,
    },
}

/// Bounded: a full channel stops the reads of the part of the actor that sends on it.
pub type Sink = mpsc::Sender<Report>;

/// Where the reports of an actor go: a channel for each of its two sockets, so that a full channel of history stops no
/// live socket (docs/spec/flow.md#principles, "Live first").
#[derive(Clone, Debug)]
pub struct Sinks {
    /// The live socket: its `live` sessions and the recovery after a reconnection.
    pub live: Sink,
    /// The history socket: walks, NIP-77 sessions, body fetches, spot checks and probes.
    pub history: Sink,
}

/// A copy of a kind at `skip` (`Report::Skipped`), with the permit of the bytes it was read in.
#[derive(Debug)]
pub struct Skipped {
    pub relay: RelayId,
    pub event: Event,
    pub recv_ms: i64,
    pub permit: Permit,
}

/// One dial of the actor, for the `open` row of collect (docs/spec/census.md#check-result).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dial {
    pub relay: RelayId,
    pub kind: addr::Kind,
    /// Unix milliseconds when the table counted the connection (`dial::Dialed::at_ms`), or at the start of a dial
    /// that failed before that: the `at` of the row.
    pub at_ms: i64,
    /// The open sockets of the process to relays of the relay's host when the dial started (`Table::host_sockets`).
    pub host_sockets: usize,
    pub outcome: Result<Opened, Unopened>,
}

/// A dial that opened its socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opened {
    /// The address that the socket reached and its family; `None` behind a proxy (`dial::Socket::peer`).
    pub peer: Option<SocketAddr>,
    pub family: Option<Family>,
    pub phases: Phases,
}

/// A dial that failed, or that the relay refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unopened {
    /// `DialError::reason` is the reason of the row; `DialError::Http` holds `http_status`.
    pub reason: DialError,
    /// Empty but for an HTTP answer other than `101`.
    pub kept: Kept,
    pub phases: Phases,
    /// The address that the dial reached before it failed (`dial::Failed::peer`); `None` when TCP failed or was
    /// never tried.
    pub peer: Option<SocketAddr>,
}

/// The first answer of a live `REQ`, for the `read` row of collect (docs/spec/census.md#health-evidence).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstAnswer {
    Eose,
    Event,
    /// `CLOSED`, with the relay's text: relay input, never logged.
    Closed(String),
    /// An `AUTH` challenge, of any subscription.
    Auth,
    /// No answer in `Ctx::silent` of reading.
    Silence,
}

/// The messages that one socket part of the actor received in one 5-min UTC bucket, for the `live` row of collect
/// (docs/spec/census.md#check-result): each `EVENT`, `EOSE`, `OK`, `NEG-MSG` and WebSocket pong, at its receive time
/// on the clock of the table; no `NOTICE`, `CLOSED`, `AUTH` or other message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delivered {
    pub relay: RelayId,
    /// Unix milliseconds of the start of the bucket, a multiple of 300,000.
    pub bucket_ms: i64,
    pub first_ms: i64,
    pub last_ms: i64,
    /// The `EVENT` messages, an `EVENT` above the message limit too.
    pub events: u64,
    /// Every message counted, the `EVENT` messages too.
    pub messages: u64,
}

/// The span of the buckets of `Report::Delivered`.
const BUCKET_MS: i64 = 300_000;

/// What one socket part of the actor received in the bucket that runs (`Report::Delivered`).
#[derive(Default)]
struct Deliveries(Option<Delivered>);

impl Deliveries {
    /// A message of `relay` at `at_ms`, an `EVENT` when `event`. The counts of the bucket before, when this message
    /// is in another one.
    fn add(&mut self, relay: RelayId, at_ms: i64, event: bool) -> Option<Delivered> {
        let bucket_ms = at_ms - at_ms.rem_euclid(BUCKET_MS);
        let done = self.0.take_if(|d| d.bucket_ms != bucket_ms);
        let d = self.0.get_or_insert(Delivered {
            relay,
            bucket_ms,
            first_ms: at_ms,
            last_ms: at_ms,
            events: 0,
            messages: 0,
        });
        d.last_ms = d.last_ms.max(at_ms);
        d.events += u64::from(event);
        d.messages += 1;
        done
    }

    /// The counts of a bucket that ended by `now_ms`.
    fn ended(&mut self, now_ms: i64) -> Option<Delivered> {
        self.0.take_if(|d| now_ms >= d.bucket_ms + BUCKET_MS)
    }

    /// Unix milliseconds of the end of the bucket that holds counts.
    fn ends_ms(&self) -> Option<i64> {
        self.0.map(|d| d.bucket_ms + BUCKET_MS)
    }
}

/// Reports each bucket of `counts` to `sink` at its end on `clock`, beside a part of the actor that counts there and
/// waits elsewhere (`History::run`). It takes the counts only with a place on the channel in hand, so each count goes
/// out once, and none is lost when this future drops at a wait. It ends when collect stops.
async fn report_ends(counts: &watch::Sender<Deliveries>, clock: &dyn Clock, sink: &Sink) {
    let mut bucket = counts.subscribe();
    loop {
        let counted = bucket.wait_for(|d| d.ends_ms().is_some()).await;
        let Some(ends_ms) = counted.ok().and_then(|d| d.ends_ms()) else {
            return;
        };
        let left = u64::try_from(ends_ms.saturating_sub(clock.unix_ms())).unwrap_or(0);
        if left > 0 {
            tokio::select! {
                () = clock.sleep(Duration::from_millis(left)) => {}
                // The counts of another bucket.
                _ = bucket.changed() => {}
            }
            continue;
        }
        let Ok(place) = sink.reserve().await else {
            return;
        };
        let now_ms = clock.unix_ms();
        let mut done = None;
        counts.send_if_modified(|d| {
            done = d.ended(now_ms);
            false
        });
        if let Some(done) = done {
            place.send(Report::Delivered(done));
        }
    }
}

/// Whether a text message of the relay counts in `Report::Delivered`, and whether it is an `EVENT`. A message above
/// the limit is read by its head.
fn delivery(text: &[u8]) -> Option<bool> {
    match RelayMsg::kind(text)?.as_str() {
        "EVENT" => Some(true),
        "EOSE" | "OK" | "NEG-MSG" => Some(false),
        _ => None,
    }
}

/// The dedupe map lookup that collect gives its actors (docs/spec/collect.md#verification, step 8): the fingerprint of
/// the signature of a known id that passed the full check; `None` for an id that the map does not know, or knows
/// without a fingerprint, so its copy gets the full check. It runs in the check of each copy on the verify pool, so
/// it answers from RAM and never waits.
pub type Fingerprints = Arc<dyn Fn(&EventId) -> Option<[u8; 8]> + Send + Sync>;

/// What the actors of one process share.
pub struct Shared<R> {
    pub guard: Guard,
    pub resolver: Arc<R>,
    pub table: Table,
    pub clock: Arc<dyn Clock>,
    pub limits: Limits,
    /// The room for the lists of the running reconciliations: one per process (docs/spec/flow.md#neg-lists).
    pub lists: ListRoom,
    /// The level of each kind: a copy of a kind at `skip` is counted `skipped` before any check. Fixed for the life
    /// of the process: a change of the file applies at a restart (docs/spec/config.md#reload).
    pub policy: Arc<KindPolicy>,
    /// The kinds that live lists while they are known (docs/spec/collect.md#live-filter): each live `REQ` takes
    /// the newest value, so a kind that joined is in the next one. `None`: live asks what the policy says
    /// (`core::policy::Kinds::of`).
    pub live_lists: Option<watch::Receiver<Arc<LiveLists>>>,
    pub fingerprints: Fingerprints,
    /// The pool that checks every copy (`verify`); collect reads its worked time for the bottleneck rule.
    pub verify: Verify,
    /// The budget of the bytes read for history and audit (docs/spec/flow.md#governor, "Bandwidth"); `None` for
    /// `bandwidth = "0"`. Live sockets never take from it.
    pub bandwidth: Option<Bandwidth>,
    /// Each actor reports its dials (`Report::Dial`), the first answer of each live `REQ` (`Report::Answered`) and
    /// the deliveries of its sockets (`Report::Delivered`): collect's evidence for the census, from v0.3
    /// (docs/spec/collect.md#backoff). `false`: none of the three.
    pub evidence: bool,
    /// The requests that went out and the refusals, for the day counters of the status rows: collect writes them at its
    /// tick (docs/spec/flow.md#status).
    pub asks: Asks,
    /// The key that answers a challenge (NIP-42) after the relay refused a read for a login; `None`: no actor ever logs in.
    pub auth: Option<Identity>,
}

impl<R> Clone for Shared<R> {
    fn clone(&self) -> Self {
        Self {
            guard: self.guard.clone(),
            resolver: Arc::clone(&self.resolver),
            table: self.table.clone(),
            clock: Arc::clone(&self.clock),
            limits: self.limits,
            lists: self.lists.clone(),
            policy: Arc::clone(&self.policy),
            live_lists: self.live_lists.clone(),
            fingerprints: Arc::clone(&self.fingerprints),
            verify: self.verify.clone(),
            bandwidth: self.bandwidth.clone(),
            evidence: self.evidence,
            asks: self.asks.clone(),
            auth: self.auth.clone(),
        }
    }
}

/// Why collect stops an actor (docs/spec/code.md#interfaces).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// A clean stop of collect: the live session ends `ok`.
    Clean,
    /// The relay left the registry: the live session ends `interrupted`.
    Removed,
}

/// What collect asks of the live subscription (docs/spec/flow.md#governor): `Close` sends `CLOSE` and ends the live
/// session at that instant, and the socket stays with its pings; `Open` subscribes again and asks the gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveSub {
    Open,
    Close,
}

/// The wishes of collect that the live part reads before each read, and the history part before each request.
#[derive(Clone, Copy, Debug, Default)]
struct Control {
    /// `Handle::hold_reads`.
    hold_reads: bool,
    /// `Handle::hold_history`.
    hold_history: bool,
    /// `LiveSub::Close`.
    closed: bool,
}

/// The running actor. Dropping it stops the actor like `stop(Stop::Removed)`.
pub struct Handle {
    stop: watch::Sender<Option<Stop>>,
    control: watch::Sender<Control>,
    work: mpsc::UnboundedSender<Work>,
    status: Arc<watch::Sender<status::Status>>,
    clock: Arc<dyn Clock>,
    /// The table and the relay of `Status::host_wait`.
    table: Table,
    url: RelayUrl,
    /// `Ctx::limit_zero_ignored`.
    limit_zero_ignored: Arc<AtomicBool>,
    history: Arc<HistoryFilter>,
    stated: Arc<watch::Sender<Limitation>>,
    own: Own,
    task: JoinHandle<()>,
}

impl Handle {
    /// The limits that the relay states in its NIP-11 document now: the next requests hold them
    /// (docs/spec/collect.md#stated-limits).
    pub fn stated(&self, limits: Limitation) {
        self.stated.send_replace(limits);
    }

    /// Reads the past as `order` says, after the work that waits already: `Report::Began`, the copies with what they
    /// settle, and `Report::Ended`. A relay that asks for a login is read once more with it, as a reading of its own.
    pub fn read(&self, order: Order) {
        // A send fails only when the actor ended: then nothing is asked, and no row claims anything.
        let _ = self.work.send(Work::Read(order));
    }

    /// Asks stored ids again for a richer body, in the same queue: their copies, then one `Report::Fetched`.
    pub fn fetch(&self, ids: Vec<EventId>) {
        let _ = self.work.send(Work::Fetch(ids));
    }

    /// The class probe of the relay (docs/spec/collect.md#class), in the same queue, on the history socket: at most
    /// four requests, each under the host ceiling; `ids` for step 4, of which it asks at most 500. From its result on,
    /// the actor drives its walks and NIP-77 sessions with its `frame_limit`, and a relay flagged `broad filters
    /// refused` gets no live subscription until a probe clears the flag. The result holds the `Probe` and each step
    /// that went out, with its answer and its time. The receiver gets no result (`RecvError`) when the probe measured
    /// nothing: a refusal of the relay (the host pause began), a pause of the host, no history credit, a dial that
    /// failed, `stop`, or the end of the actor.
    pub fn probe(&self, ids: Vec<EventId>) -> oneshot::Receiver<Probed> {
        let (reply, result) = oneshot::channel();
        let _ = self.work.send(Work::Probe { ids, reply });
        result
    }

    /// The relay leaves the registry, or collect stops: every open session ends at this instant, the last one read;
    /// the queued history work is dropped unasked. The live session ends `ok` at `Stop::Clean`, every other session
    /// `interrupted`.
    pub fn stop(&self, why: Stop) {
        self.stop.send_replace(Some(why));
    }

    /// The cold quota of the relay in the live lane is full (`true`) or has room again: while it is full the live
    /// socket is not read, and the pause limit counts that time like any other brake (docs/spec/flow.md#epoch).
    pub fn hold_reads(&self, hold: bool) {
        self.control.send_modify(|c| c.hold_reads = hold);
    }

    /// The cold quota of the relay in the lane of history is full (`true`) or has room again: while it is full the
    /// history queue sends no new request, and a request that waits for its slot goes out after the hold
    /// (docs/spec/flow.md#path, step 6). The live socket is read all the same.
    pub fn hold_history(&self, hold: bool) {
        self.control.send_modify(|c| c.hold_history = hold);
    }

    /// The live subscription closes or opens again: the governor state `closed`
    /// (docs/spec/flow.md#governor). The no-thrash hour of the actor closes it too; it opens when neither holds it.
    pub fn live(&self, sub: LiveSub) {
        self.control
            .send_modify(|c| c.closed = sub == LiveSub::Close);
    }

    /// The kinds that the next reading of `part` asks; `None`: every kind. The known copies of an order have these alone.
    pub fn asks(&self, part: Part) -> Option<Arc<[Kind]>> {
        self.history.part(part).kinds()
    }

    /// The newest status snapshot of the relay (`status`): a clone, so the reader holds nothing of the actor. The day
    /// counters of an earlier UTC day read 0.
    pub fn status(&self) -> status::Status {
        self.snapshot()
    }

    /// The fault of this installation that holds now between it and the relay: what fails meanwhile is no failure of
    /// the relay (docs/spec/collect.md#own-fault).
    pub fn own_fault(&self) -> Option<OwnFault> {
        self.own.fault()
    }

    /// Whether such a fault keeps new work of history from the relay now. While the proxy is down, a relay can be asked
    /// from time to time: its connection finds a proxy that works again.
    pub fn is_held(&self) -> bool {
        self.own.holds()
    }

    /// Ends when the actor ends: after `stop`, or when the sink is closed. Gives the last status snapshot, with the
    /// socket state as the actor left it.
    pub async fn join(mut self) -> status::Status {
        // An actor never panics on relay bytes, and a release build aborts on panic.
        let _ = (&mut self.task).await;
        self.snapshot()
    }

    /// A clone of the status, its day counters at the UTC day of the clock, with the waits for the host and for a new
    /// connection of the live socket from the table.
    /// A request of a relay whose history collect holds waits for collect too, so it is no wait for the host: the dial
    /// of the history socket does not wait for the hold, so the table can count the relay then (`Table::holding`).
    fn snapshot(&self) -> status::Status {
        let mut s = self.status.borrow().clone();
        s.roll(self.clock.unix_ms());
        s.host_wait = !self.control.borrow().hold_history && self.table.holding(&self.url);
        if let Some(until_ms) = self.table.spent_until(&self.url) {
            s.socket = status::Socket::Spent;
            s.next_attempt_ms = Some(until_ms);
        }
        s.limit_zero_ignored = self.limit_zero_ignored.load(Ordering::Relaxed);
        s
    }
}

/// Where the failure ladder of a relay stood when the process before ended (docs/spec/collect.md#backoff): the failures
/// of its run and the time of its next attempt, `relay_status.attempts` and `next_attempt`. The default is no run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ladder {
    pub failures: u32,
    /// Unix milliseconds: the first dial waits for it.
    pub next_attempt_ms: Option<i64>,
}

/// What collect stored of a relay, which its actor starts from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stored {
    /// What the relay refuses of what live asks, by its last probe or its last actor of this run: the actor opens no live
    /// socket until a probe takes it back (docs/spec/collect.md#no-live).
    pub no_live: Option<NoLive>,
    /// `relay_status.history_filter`: the filter that the relay took at its last probe.
    pub history_filter: Option<ReqFilter>,
    pub ladder: Ladder,
    /// What the relay states in its NIP-11 document (`Handle::stated`).
    pub stated: Limitation,
}

/// Starts the actor of `relay` from what collect `stored` of it. The final row of each live session and recovery
/// reports the gap start that it leaves (docs/spec/collect.md#live, "Recovery after a gap"). `pool`: the byte permits
/// of the process; each message read takes one before it is parsed. With a policy that keeps no kind only the history
/// part runs, as in `spawn_probe`: live would ask `"kinds":[]`, which some relays read as every kind, so there is no
/// live subscription and no live socket, and the gap start stays as it came.
pub fn spawn<R: Resolve + Send + Sync + 'static>(
    relay: RelayId,
    url: RelayUrl,
    stored: Stored,
    shared: Shared<R>,
    pool: Pool,
    sinks: Sinks,
) -> Handle {
    let Sinks { live, history } = sinks;
    start(relay, url, stored, shared, pool, history, Some(live))
}

/// Starts only the history part of the actor of `relay`: no live socket and no live subscription. For `bigbrotr relay
/// check`, which runs `Handle::probe` once and stops (docs/spec/collect.md#class): the probe's requests go out on the
/// one history socket, so a relay that allows one connection per address gives its class, where a live socket beside
/// it could take the only place. A probe writes no session row and takes no session id.
pub fn spawn_probe<R: Resolve + Send + Sync + 'static>(
    relay: RelayId,
    url: RelayUrl,
    stored: Stored,
    shared: Shared<R>,
    pool: Pool,
    sink: Sink,
) -> Handle {
    start(relay, url, stored, shared, pool, sink, None)
}

/// The tasks of one actor, from what collect `stored` of the relay: the history part, whose reports go to `sink`, and
/// with `live` the live part, whose reports go there.
fn start<R: Resolve + Send + Sync + 'static>(
    relay: RelayId,
    url: RelayUrl,
    stored: Stored,
    shared: Shared<R>,
    pool: Pool,
    sink: Sink,
    live: Option<Sink>,
) -> Handle {
    let (stop, stopped) = watch::channel(None);
    let (control, controls) = watch::channel(Control::default());
    let (work, queue) = mpsc::unbounded_channel();
    let kinds = Arc::new(Kinds::of(&shared.policy));
    let history_filter = Arc::new(HistoryFilter::new(
        stored.history_filter.unwrap_or(ReqFilter::All),
        Arc::new(Kinds::history(&shared.policy)),
        shared.live_lists.clone(),
    ));
    let skips_stored = shared.policy.leaves_out();
    let mut first = status::Status::new(shared.clock.unix_ms());
    first.no_live = stored.no_live;
    match stored.no_live {
        Some(NoLive::AuthRequired) => first.auth_required = Some(true),
        Some(NoLive::BroadFiltersRefused) => first.broad_filters_refused = Some(true),
        Some(NoLive::Blocked) | None => {}
    }
    first.attempts = stored.ladder.failures;
    let status = Arc::new(watch::channel(first).0);
    let (clock, table) = (Arc::clone(&shared.clock), shared.table.clone());
    let limit_zero_ignored = Arc::new(AtomicBool::new(false));
    let stated = Arc::new(watch::channel(stored.stated).0);
    let own = Own::new(&url, &shared);
    let ctx = Ctx {
        relay,
        url: url.clone(),
        shared,
        pool,
        sink,
        no_live: Arc::new(watch::channel(stored.no_live).0),
        limit_zero_ignored: Arc::clone(&limit_zero_ignored),
        probed: Arc::new(AtomicBool::new(false)),
        stated: Arc::clone(&stated),
        kinds,
        history: Arc::clone(&history_filter),
        skips_stored,
        status: Arc::clone(&status),
        own: own.clone(),
    };
    let history = History::new(ctx.clone(), queue, stopped.clone(), control.subscribe());
    let actor = live
        .filter(|_| ctx.kinds.asked().is_none_or(|k| !k.is_empty()))
        .map(|sink| {
            let ctx = Ctx { sink, ..ctx };
            Actor::new(ctx, stopped, controls, stored.ladder)
        });
    let task = tokio::spawn(async move {
        match actor {
            Some(actor) => {
                tokio::join!(actor.run(), history.run());
            }
            None => history.run().await,
        }
    });
    Handle {
        stop,
        control,
        work,
        status,
        clock,
        table,
        url,
        limit_zero_ignored,
        history: history_filter,
        stated,
        own,
        task,
    }
}

/// What the live part and the history part of one actor share: who the relay is, and where permits go. The `sink` is
/// the part's own.
struct Ctx<R> {
    relay: RelayId,
    url: RelayUrl,
    shared: Shared<R>,
    pool: Pool,
    sink: Sink,
    /// What the relay refuses of what live asks (docs/spec/collect.md#no-live): the live part keeps no socket while it
    /// holds. The live part sets it at a fixed refusal of its `REQ`, a probe sets and clears it (`refuses`).
    no_live: Arc<watch::Sender<Option<NoLive>>>,
    /// The relay answered `{"limit":0}` with a page of its store (`live::Stored`): each live `REQ` to it asks from now
    /// (docs/spec/collect.md#live). The live part sets it from the answer to its `REQ`; a probe sets or clears it.
    limit_zero_ignored: Arc<AtomicBool>,
    /// A probe gave a result since the last live `REQ`: the next one tries the known kinds again (`Actor::filter`).
    probed: Arc<AtomicBool>,
    /// `Handle::stated`.
    stated: Arc<watch::Sender<Limitation>>,
    /// The kinds of the live `REQ` and of its recovery, from the kind policy, and the note of each live row.
    kinds: Arc<Kinds>,
    /// The kinds of the history sessions, and the note of each `req` and `neg` row. A probe sets it.
    history: Arc<HistoryFilter>,
    /// The policy leaves out some event of a kind that is not ephemeral (`KindPolicy::leaves_out`): each copy of one goes
    /// to collect (`Report::Skipped`). With none, no copy at `skip` is parsed again but the bodies of a fetch.
    skips_stored: bool,
    /// The status snapshot that both parts change in place (`note`) and `Handle::status` clones.
    status: Arc<watch::Sender<status::Status>>,
    own: Own,
}

impl<R> Clone for Ctx<R> {
    fn clone(&self) -> Self {
        Self {
            relay: self.relay,
            url: self.url.clone(),
            shared: self.shared.clone(),
            pool: self.pool.clone(),
            sink: self.sink.clone(),
            no_live: Arc::clone(&self.no_live),
            limit_zero_ignored: Arc::clone(&self.limit_zero_ignored),
            probed: Arc::clone(&self.probed),
            stated: Arc::clone(&self.stated),
            kinds: Arc::clone(&self.kinds),
            history: Arc::clone(&self.history),
            skips_stored: self.skips_stored,
            status: Arc::clone(&self.status),
            own: self.own.clone(),
        }
    }
}

/// What one reading, or one fetch, counts while it runs.
struct Running {
    started_ms: i64,
    access: Access,
    method: Method,
    /// `Shared::policy`, but in a check of the probe, whose copies pass the full verification whatever their kind.
    policy: Arc<KindPolicy>,
    cost: Cost,
    received: u64,
    invalid: u64,
    rejected: BTreeMap<String, u32>,
    /// `Ctx::skips_stored`.
    skips_stored: bool,
    /// The last copy at `skip` that `admit` read for collect, until the caller takes it (`Ctx::skip`).
    skip: Option<Skipped>,
    /// While ids are asked for: the id of each body that was rejected and that parses, with the `pages` at its last copy
    /// and whether it counted as invalid. An id that a cut answer leaves is asked again and brings the same body.
    bad: Option<HashMap<EventId, (u64, bool)>>,
    /// The clock time at which the last question went out.
    sent: Option<Duration>,
    /// A question that got an event ends as answered this long after its send: step 1 of the probe, whose answer has no
    /// end on a relay that sends live events and no `EOSE`.
    within: Option<Duration>,
    /// So many messages above the message limit its question reads past.
    past: usize,
    /// The relay compared a list, or showed that it does not.
    has_lists: Option<bool>,
}

impl Running {
    /// The end of `within` for the question that went out last.
    fn until(&self) -> Option<Duration> {
        self.within
            .zip(self.sent)
            .map(|(within, sent)| sent + within)
    }

    fn rejects(&mut self, reason: &str) {
        let count = self.rejected.entry(reason.to_owned()).or_default();
        *count = count.saturating_add(1);
    }

    /// One `EVENT` through `admit` on the verify pool: the admitted copy with the permit of its bytes, or why it is none.
    /// `Err(())` when too many were bad. A reject is counted here, but a copy of a kind at `skip`, which the caller counts:
    /// the oldest second of an answer comes twice.
    async fn admit<R>(
        &mut self,
        r: Received,
        shared: &Shared<R>,
    ) -> Result<Result<(Admitted, Permit), Reject>, ()> {
        self.received += 1;
        let limits = &shared.limits;
        let (policy, fingerprints) = (Arc::clone(&self.policy), Arc::clone(&shared.fingerprints));
        let max_event_size = limits.max_event_size;
        let (skips, by_id) = (self.skips_stored, self.bad.is_some());
        let (r, verdict, event) = shared
            .verify
            .run(move || {
                let verdict = admit(&r, &policy, max_event_size, &*fingerprints);
                let event = match verdict {
                    // A relay can list the ephemeral events of the last minutes, so they are asked by id. Every other
                    // ephemeral copy stays here: they come at about 31 M a day.
                    Err(Reject::Skipped { .. }) if skips || by_id => parse(&r.raw)
                        .ok()
                        .map(|p| p.event)
                        .filter(|e| by_id || e.kind.class() != Some(KindClass::Ephemeral)),
                    Err(Reject::Skipped { .. }) | Ok(_) => None,
                    Err(_) if by_id => parse(&r.raw).ok().map(|p| p.event),
                    Err(_) => None,
                };
                (r, verdict, event)
            })
            .await;
        let reject = match verdict {
            Ok(copy) => return Ok(Ok((copy, r.permit))),
            Err(skip @ Reject::Skipped { .. }) => {
                self.skip = event.map(|event| Skipped {
                    relay: r.relay,
                    event,
                    recv_ms: r.recv_ms,
                    permit: r.permit,
                });
                return Ok(Err(skip));
            }
            Err(reject) => reject,
        };
        let invalid = matches!(reject, Reject::BadId | Reject::BadSig);
        if let (Some(event), Some(bad)) = (event, &mut self.bad) {
            let pages = self.cost.pages;
            let (last, counted) = bad.get(&event.id).copied().unwrap_or((pages, false));
            bad.insert(event.id, (pages, counted || invalid));
            if last < pages && (counted || !invalid) {
                // On neither side of the 1% rule.
                self.received -= 1;
                return Ok(Err(reject));
            }
        }
        match reject {
            Reject::TooLarge(kind) => self.rejects(&format!("too_large:{}", kind.0)),
            other => self.rejects(other.reason()),
        }
        if invalid {
            self.invalid += 1;
            let limit = self
                .received
                .saturating_mul(u64::from(limits.invalid_permille));
            if self.invalid >= INVALID_MIN && self.invalid.saturating_mul(1_000) > limit {
                return Err(());
            }
        }
        Ok(Err(reject))
    }
}

/// The `created_at` of an `EVENT` that passed admission, or whose kind is at `skip`.
fn created_at(copy: Result<&Admitted, Reject>) -> Option<u64> {
    match copy {
        Ok(copy) => Some(copy.event().created_at),
        Err(Reject::Skipped { created_at, .. }) => Some(created_at),
        Err(_) => None,
    }
}

impl<R> Ctx<R> {
    /// The most events that one request asks: `most`, and no more than the `max_limit` that the relay states
    /// (docs/spec/collect.md#stated-limits). 0 is no limit of a relay that serves.
    fn at_most(&self, most: usize) -> usize {
        let stated = self.stated.borrow().max_limit.filter(|n| *n > 0);
        let stated = stated.and_then(|n| usize::try_from(n).ok());
        stated.map_or(most, |n| n.min(most))
    }

    /// The bytes that a message of ours has for its ids or its NIP-77 frame, inside the `max_message_length` that the
    /// relay states.
    fn message_room(&self) -> usize {
        let stated = self.stated.borrow().max_message_length.filter(|n| *n > 0);
        let stated = stated.and_then(|n| usize::try_from(n).ok());
        stated.map_or(usize::MAX, |n| n.saturating_sub(MESSAGE_REST))
    }

    /// The most ids of one request by ids.
    fn ids_per_request(&self) -> usize {
        self.at_most(IDS_PER_FILTER)
            .min(self.message_room() / ID_BYTES)
            .max(1)
    }

    /// Counts from now on, and has told collect nothing yet.
    fn running(&self, access: Access, method: Method) -> Running {
        Running {
            started_ms: self.shared.clock.unix_ms(),
            access,
            method,
            policy: Arc::clone(&self.shared.policy),
            cost: Cost::default(),
            received: 0,
            invalid: 0,
            rejected: BTreeMap::new(),
            skips_stored: self.skips_stored,
            skip: None,
            bad: None,
            sent: None,
            within: None,
            past: 0,
            has_lists: None,
        }
    }

    /// `s` as far as it got at `at`, Unix milliseconds.
    fn so_far(&self, s: &Running, end: End, at: i64) -> Ended {
        Ended {
            relay: self.relay,
            started_ms: s.started_ms,
            // One that got no frame ends at its start when the socket ends at an earlier last frame.
            ended_ms: at.max(s.started_ms),
            access: s.access,
            method: s.method,
            end,
            received: s.received,
            rejected: s.rejected.clone(),
            bytes: s.cost.bytes,
            has_lists: s.has_lists,
        }
    }

    async fn report(&self, r: Report) {
        // A closed sink means collect stops: the read loops see it and end.
        let _ = self.sink.send(r).await;
    }

    /// The copy at `skip` that `Running::admit` read for collect, if any (`Running::skip`), goes there. The
    /// caller takes it from the session after each `admit` and passes it only for a copy that goes to collect: a
    /// probe step, which sends nothing to collect, drops it.
    async fn skip(&self, skipped: Option<Skipped>) {
        if let Some(skipped) = skipped {
            self.report(Report::Skipped(skipped)).await;
        }
    }

    /// `answer` of the relay, when it is a refusal (docs/spec/collect.md#backoff): the pause of the host and the
    /// halved request rate (`Table::refused`), and `Report::Refused` to collect. Whether it was one. Its text is
    /// relay input: it is counted, never logged.
    async fn refused(&self, answer: &Answer<'_>) -> bool {
        let Some(report) = self.refusal(answer) else {
            return false;
        };
        self.report(report).await;
        true
    }

    /// `refused` up to its report: the pause and the halved rate are set, and the report is for the caller to send.
    fn refusal(&self, answer: &Answer<'_>) -> Option<Report> {
        let refusal = refused::classify(answer)?;
        let now_ms = self.shared.clock.unix_ms();
        let own = refused::own_wait_s(answer, now_ms);
        self.shared.table.refused(&self.url, refusal, own, spread());
        self.shared.asks.refusal(self.relay, now_ms, refusal);
        self.note(|s| {
            s.outcome = Some(Outcome::Refused(refusal));
            s.outcome_at_ms = Some(now_ms);
        });
        Some(Report::Refused {
            relay: self.relay,
            refusal,
            retry_after_s: own,
        })
    }

    /// A dial that failed with an upgrade answer of the refused class: `refused`.
    async fn refused_dial(&self, failed: &dial::Failed) -> bool {
        let DialError::Http(status) = failed.reason else {
            return false;
        };
        let answer = Answer::Upgrade {
            status,
            retry_after: failed.kept.retry_after.as_deref(),
        };
        self.refused(&answer).await
    }

    /// Sends one request of the actor: a `REQ`, a `COUNT`, a `NEG-OPEN`, a `REQ` by ids. Every one goes out here and
    /// nowhere else, and each one that went out counts in the day of the relay (`Shared::asks`). The caller starts its
    /// silence clock after the send: the wait for the slot is not silence. `Err` as `write`.
    async fn request(
        &self,
        socket: &mut Socket,
        slot: RequestSlot,
        text: String,
    ) -> Result<(), ()> {
        request(socket, slot, text).await?;
        let now_ms = self.shared.clock.unix_ms();
        self.shared.asks.request(self.relay, now_ms);
        Ok(())
    }

    /// The rest of the refusal pause of the host, zero when none runs.
    fn pause_left(&self) -> Duration {
        let Some(pause) = self.shared.table.paused(&self.url) else {
            return Duration::ZERO;
        };
        let left = pause.until_ms.saturating_sub(self.shared.clock.unix_ms());
        Duration::from_millis(u64::try_from(left).unwrap_or(0))
    }

    /// Sets `no_live`, for the live part and for the status.
    fn refuses(&self, why: Option<NoLive>) {
        self.note(|s| s.no_live = why);
        self.no_live.send_replace(why);
    }

    /// Changes the status snapshot in place; at a new UTC day its day counters start again first.
    fn note(&self, change: impl FnOnce(&mut status::Status)) {
        let now_ms = self.shared.clock.unix_ms();
        self.status.send_modify(|s| {
            s.roll(now_ms);
            change(s);
        });
    }

    /// The outcome of a new connection of either part that the relay did not refuse: answered (`None`), or failed with
    /// its reason, one more in the run of failed ones. One that the proxy or the network did not take is no outcome of
    /// the relay.
    fn dialled(&self, failed: Option<DialError>) {
        if failed == Some(DialError::ProxyUnreachable) {
            return self.note(|s| s.last_error = Some(Fault::Proxy));
        }
        if failed.is_some() && self.own.fault() == Some(OwnFault::Path) {
            return self.note(|s| s.last_error = Some(Fault::Path));
        }
        let at = self.shared.clock.unix_ms();
        if self.status.borrow().failed_run == 0 {
            self.shared.table.fresh(&self.url, failed);
        }
        self.note(|s| {
            s.outcome_at_ms = Some(at);
            match failed {
                None => {
                    s.outcome = Some(Outcome::Answered);
                    s.failed_run = 0;
                }
                Some(failed) => {
                    let reason = failed.reason();
                    s.outcome = Some(Outcome::Failed(reason));
                    s.last_error = Some(reason.into());
                    s.failed_run = s.failed_run.saturating_add(1);
                }
            }
        });
    }

    /// The silence limit of a request to the relay (docs/spec/collect.md#limits).
    fn silent(&self) -> Duration {
        let limits = &self.shared.limits;
        Duration::from_secs(u64::from(match self.url.network() {
            Network::Tor => limits.silent_tor_s,
            _ => limits.silent_s,
        }))
    }

    /// A permit of `kind` for a message of `len` bytes, when the pool has room. `None`: the message is larger than
    /// the whole pool, so it can never be held.
    async fn permit(&self, kind: PoolKind, len: usize) -> Option<Permit> {
        let bytes = u64::try_from(len).unwrap_or(u64::MAX);
        std::future::poll_fn(|cx| self.pool.poll_take(kind, bytes, cx)).await
    }
}

impl<R: Resolve> Ctx<R> {
    /// One dial of the relay for a socket of `kind` (`dial::dial`), and with `Shared::evidence` its `Report::Dial`.
    /// `None`: `stop` came first.
    async fn dial(
        &self,
        kind: addr::Kind,
        message_max: usize,
        stopped: &mut watch::Receiver<Option<Stop>>,
    ) -> Option<Result<dial::Dialed, Box<dial::Failed>>> {
        let s = &self.shared;
        let started_ms = s.clock.unix_ms();
        let host_sockets = s.table.host_sockets(&self.url);
        let dialled = tokio::select! {
            biased;
            () = stop_signal(stopped) => return None,
            d = dial::dial(&self.url, &s.guard, s.resolver.as_ref(), &s.table, kind, message_max) => d,
        };
        let outcome = match &dialled {
            _ if !s.evidence => None,
            Ok(open) => Some((
                open.at_ms,
                Ok(Opened {
                    peer: open.socket.peer,
                    family: open.family,
                    phases: open.phases,
                }),
            )),
            Err(failed) if matches!(failed.reason, DialError::Revisit | DialError::Paused(_)) => {
                None
            }
            Err(failed) => Some((
                failed.at_ms.unwrap_or(started_ms),
                Err(Unopened {
                    reason: failed.reason,
                    kept: failed.kept.clone(),
                    phases: failed.phases,
                    peer: failed.peer,
                }),
            )),
        };
        if let Some((at_ms, outcome)) = outcome {
            self.report(Report::Dial(Box::new(Dial {
                relay: self.relay,
                kind,
                at_ms,
                host_sockets,
                outcome,
            })))
            .await;
        }
        Some(dialled)
    }
}

/// Sends one question, only with its slot, which the socket holds to the end of the answer (`Socket::answered`). An actor
/// sends through `Ctx::request`, which counts it. `Err` as `write`.
pub(super) async fn request(
    socket: &mut Socket,
    slot: RequestSlot,
    text: String,
) -> Result<(), ()> {
    socket.asks(slot);
    write(socket, Message::text(text)).await
}

/// Writes one frame that is no request (a ping, `CLOSE`, `NEG-MSG`, `NEG-CLOSE`), or a request for `request`. Awaits
/// the send to its end, under `SEND_WAIT`, and never inside a `select!` branch that another branch can win:
/// `tokio-tungstenite` documents cancel safety for `next` only. `Err`: the send failed or ran out of time, and what
/// the socket holds of it is unknown; the caller drops the socket.
pub(super) async fn write(socket: &mut Socket, msg: Message) -> Result<(), ()> {
    match tokio::time::timeout(SEND_WAIT, socket.ws.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

/// Ends when `stop` was called or the `Handle` dropped.
async fn stop_signal(stopped: &mut watch::Receiver<Option<Stop>>) {
    let _ = stopped.wait_for(Option::is_some).await;
}

/// A random spread in ±20% for the next wait (docs/spec/collect.md#backoff).
pub(crate) fn spread() -> i32 {
    let s = bigbrotr_core::refusal::SPREAD_PERMILLE;
    rand::random_range(-s..=s)
}

/// Unix seconds of Unix milliseconds, rounded down.
fn unix_s(ms: i64) -> u64 {
    u64::try_from(ms.div_euclid(1000)).unwrap_or(0)
}
