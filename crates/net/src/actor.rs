//! One actor per relay (docs/spec/collect.md#live, docs/spec/collect.md#backoff, docs/spec/collect.md#verification):
//! it keeps one socket to the relay with the live subscription, admits each event, and reports each session with
//! its true start, end and status, so that no session claims coverage that it did not have.
//!
//! v0.1: live, keepalive, recovery, the failure ladder and the 1% rule. v0.2: one `Report` type for everything the
//! actor tells collect, the byte permit of each copy, `Limits`, the kind policy and the fingerprints of the dedupe
//! map in `Shared`, and the history queue (`history`) with the paged REQ walk and its spot checks, the NIP-77
//! session, and the refused class: a refusal pauses the whole host, halves its request rate and never moves the
//! failure ladder. Every request of both parts goes out through `request`, with its slot of the host ceiling. The
//! live filter from the kind policy (`live::Kinds`). The brakes of the live reads (the token bucket, the live permit,
//! the message pool before a large message, `Handle::hold_reads`, which stops the history requests too, a full channel
//! to collect) with the pause limit, the 60 s restart and the no-thrash hour, `Handle::live`, and the 24 h renewal.
//! The bandwidth budget of the history reads (`crate::bandwidth`), and the count of the bytes read per method. The
//! status snapshot of the relay for collect's status row (`status`, `Handle::status`). AUTH comes with a later issue.

mod history;
pub mod status;

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::session::Status;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::verify::{Admitted, Reject, admit};
use bigbrotr_core::{
    Access, Class, EventId, KindPolicy, Method, Received, RelayId, SessionId, Window, retry,
};
use bytes::Bytes;
use futures_util::{FutureExt, SinkExt, StreamExt};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{self, Message, error::CapacityError};
use tracing::Span;

use crate::addr::{Clock, Kind, RequestSlot, Table};
use crate::bandwidth::Bandwidth;
use crate::dial::{self, DialError, Guard, Resolve, Socket};
use crate::limit::Mark;
use crate::live::{Bucket, Kinds, PAUSE_LIMIT, Pauses};
use crate::msg::{ClientMsg, Filter, RelayMsg};
use crate::probe::Probed;
use crate::refused::{self, Answer};
use crate::walk::Gap;
use history::{Check, History, Work};
use status::{Outcome, Rate, Socket as SocketState};

/// A WebSocket ping goes out this long after the socket opened, and again after each ping.
const PING_EVERY: Duration = Duration::from_secs(60);
/// Pings in a row that got no pong before the next ping time: the socket closes.
const MISSED_PONGS: u32 = 2;
/// With no `EOSE` this long after the live `REQ`, the live session starts at the next event.
const EOSE_WAIT: Duration = Duration::from_secs(30);
/// The recovery `REQ` starts this long before the end of the live coverage: the usual clock error of relays and
/// authors (start value).
const RECOVERY_MARGIN_S: u64 = 120;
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
/// The live sessions that messages above the message limit may end in `LIVE_DROPS_SPAN`: past them the running live
/// session holds the gap and reads on, so a relay cannot make session rows faster than this
/// (docs/spec/config.md#event-size). The count and the span of the no-thrash rule (docs/spec/collect.md#live, rule 3),
/// start values.
const LIVE_DROPS: usize = 2;
const LIVE_DROPS_SPAN: Duration = Duration::from_secs(3_600);
/// The no-thrash rule (docs/spec/collect.md#live, rule 3): a relay whose live subscription passed the pause limit
/// `THRASH_PASSES` times within `THRASH_SPAN` gets `CLOSE` for `THRASH_CLOSE` (start values).
const THRASH_PASSES: usize = 3;
const THRASH_SPAN: Duration = Duration::from_secs(3_600);
const THRASH_CLOSE: Duration = Duration::from_secs(3_600);
/// A live session open this long ends `ok`, and a new subscription on the same socket follows with its recovery.
const RENEW: Duration = Duration::from_secs(24 * 3_600);

/// The subscription ids of the actor: digits, letters and `-` only (`ClientMsg`). The first live subscription and the
/// first recovery of a socket have the ids `LIVE` and `GAP`, the next ones `sub_id` (docs/spec/collect.md#live).
const LIVE: &str = "live";
const GAP: &str = "gap";

/// Where an actor takes the id of each new session: collect takes them from the PostgreSQL sequence `session_id`
/// in blocks (docs/spec/collect.md#sessions).
pub trait Ids: Send + Sync {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>>;
}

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
    /// Seconds without a message inside a history request: the request ends `interrupted`
    /// (docs/spec/collect.md#req-walk, rule 8).
    pub silent_s: u32,
    /// The 1% rule (docs/spec/collect.md#verification), in thousandths of the copies received: an integer, so that
    /// 10 bad of 1,000 is exactly at the limit and not above it.
    pub invalid_permille: u32,
}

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
            silent_s: 30,
            invalid_permille: 10,
        }
    }
}

/// The row a session writes when it opens (`status = open`, `ended = 0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionOpen {
    pub session: SessionId,
    pub relay: RelayId,
    pub access: Access,
    pub method: Method,
    /// The `filter` column: the filter asked, with the notes of docs/spec/collect.md#sessions.
    pub filter: String,
    /// Unix milliseconds: for `live` the start of the covered arrival time.
    pub started_ms: i64,
}

/// The final row of a session: every field that collect writes (docs/spec/collect.md#sessions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEnd {
    pub session: SessionId,
    pub relay: RelayId,
    pub access: Access,
    pub method: Method,
    /// The filter asked, with its notes; the asked window of a history session is here.
    pub filter: String,
    /// The written window: `[t_from, t_to)` covered on `created_at`, never the asked one. Empty for `live`, and
    /// empty for a `req` session that ran no spot check (docs/spec/collect.md#sessions, "Partial coverage, one rule").
    pub window: Window,
    /// When the session ran; for `live`, `[started_ms, ended_ms)` is exactly the time the actor read the socket.
    pub started_ms: i64,
    pub ended_ms: i64,
    /// Copies admitted.
    pub found: u64,
    /// `neg`: ids announced and never served.
    pub missing: u64,
    /// `neg`: the size of the relay's set for the window; 0 for `live` and `req`.
    pub remote_ids: u64,
    pub bytes: u64,
    pub messages: u64,
    /// Requests answered with `EOSE`.
    pub pages: u64,
    /// Copies not admitted, by reject reason; `too_large` per kind as `too_large:<kind>`.
    pub rejected: BTreeMap<String, u32>,
    /// `neg`: up to 100 ids announced and never served.
    pub unserved: Vec<EventId>,
    pub status: Status,
    /// The start of the relay's oldest live gap that no recovery answered, as this end leaves it: `Some` for a live
    /// session or a live recovery, with `None` inside when the relay has no such gap; `None` for every other session,
    /// which changes no gap (docs/spec/collect.md#live, "the kept start of a gap").
    pub gap_from_ms: Option<Option<i64>>,
}

/// What an actor sends to collect: copies, the NIP-77 lists, refusals, and the open and end of each session.
#[derive(Debug)]
pub enum Report {
    /// A copy that passed `admit`, with the permit of the bytes it was read in: the permit travels with the copy to
    /// the acknowledged epoch (docs/spec/flow.md#permits). A copy that failed never leaves the actor, only its count.
    Copy {
        copy: Admitted,
        permit: Permit,
    },
    /// NIP-77: the relay has these ids and we did not see them there; NIP-77 sends ids only, so no `created_at`.
    Need {
        session: SessionId,
        ids: Vec<EventId>,
    },
    /// NIP-77: we saw these ids there, and the relay no longer has them.
    Have {
        session: SessionId,
        ids: Vec<(EventId, u64)>,
    },
    /// NIP-77: one piece of the window of `session` is reconciled; its `Need` and `Have` came before it. `window` is
    /// its bounds `[t_from, t_to)` on `created_at`; `count` the relay's `COUNT` of it, `None` when the session asked
    /// none (docs/spec/collect.md#nip77, "Windows"); `need` and `have` the sizes of its two lists.
    Piece {
        session: SessionId,
        window: Window,
        count: Option<u64>,
        need: u64,
        have: u64,
    },
    /// The end of one body fetch of `session` (`Handle::fetch`); its copies came before it. `missed`: the ids of a
    /// request that went out and that no admitted copy answered (an `EOSE`, a `CLOSED` that is no refusal, silence,
    /// a lost socket). `unsent`: the ids of a request that never went out (a host pause, a failed dial or send) or
    /// that the relay refused (docs/spec/collect.md#backoff). `refused`: a refusal or a host pause stopped the fetch.
    /// An id is in one list at most; an answered id is in none. No `Fetched` after `stop`.
    Fetched {
        session: SessionId,
        relay: RelayId,
        missed: Vec<EventId>,
        unsent: Vec<EventId>,
        refused: bool,
    },
    /// The relay refused us (docs/spec/collect.md#backoff); `retry_after_s` is its own wait, when it gave one.
    Refused {
        relay: RelayId,
        refusal: Refusal,
        retry_after_s: Option<u32>,
    },
    /// A REQ walk at a spot check step: it waits for the ids to check (`Handle::check`). The check leaves out the
    /// ids of the `saturated` seconds of the stretch: the walk claims nothing there (docs/spec/collect.md#req-walk).
    Checkpoint {
        session: SessionId,
        stretch: Window,
        saturated: Vec<u64>,
    },
    SessionOpen(SessionOpen),
    SessionEnd(SessionEnd),
}

/// Bounded: a full channel stops the reads of the actor.
pub type Sink = mpsc::Sender<Report>;

/// The local set of a NIP-77 session: the ids this installation saw on the relay in the window, with their
/// `created_at` (docs/spec/collect.md#nip77). The actor sorts it by `(created_at, id)`, so the slice of each piece
/// of the window is found by its bounds; its bytes hold a history permit for the session's life
/// (docs/spec/flow.md#permits, item 4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalSet(pub Vec<(u64, EventId)>);

/// The dedupe map lookup that collect gives its actors (docs/spec/collect.md#verification, step 8): the fingerprint of
/// the signature of a known id that passed the full check; `None` for an id that the map does not know, or knows
/// without a fingerprint, so its copy gets the full check. It runs on the task of the actor once per copy, so it
/// answers from RAM and never waits.
pub type Fingerprints = Arc<dyn Fn(&EventId) -> Option<[u8; 8]> + Send + Sync>;

/// What the actors of one process share.
pub struct Shared<R> {
    pub guard: Guard,
    pub resolver: Arc<R>,
    pub table: Table,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn Ids>,
    pub limits: Limits,
    /// The level of each kind: a copy of a kind at `skip` is counted `skipped` before any check. Fixed for the life
    /// of the process: a change of the file applies at a restart (docs/spec/config.md#reload).
    pub policy: Arc<KindPolicy>,
    pub fingerprints: Fingerprints,
    /// The budget of the bytes read for history and audit (docs/spec/flow.md#governor, "Bandwidth"); `None` for
    /// `bandwidth = "0"`. Live sockets never take from it.
    pub bandwidth: Option<Bandwidth>,
}

impl<R> Clone for Shared<R> {
    fn clone(&self) -> Self {
        Self {
            guard: self.guard.clone(),
            resolver: Arc::clone(&self.resolver),
            table: self.table.clone(),
            clock: Arc::clone(&self.clock),
            ids: Arc::clone(&self.ids),
            limits: self.limits,
            policy: Arc::clone(&self.policy),
            fingerprints: Arc::clone(&self.fingerprints),
            bandwidth: self.bandwidth.clone(),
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
    /// The cold quota of the relay is full: its live socket is not read, and its history queue sends no request.
    hold: bool,
    /// `LiveSub::Close`.
    closed: bool,
}

/// The running actor. Dropping it stops the actor like `stop(Stop::Removed)`.
pub struct Handle {
    stop: watch::Sender<Option<Stop>>,
    control: watch::Sender<Control>,
    work: mpsc::UnboundedSender<Work>,
    checks: mpsc::UnboundedSender<Check>,
    status: Arc<watch::Sender<status::Status>>,
    clock: Arc<dyn Clock>,
    task: JoinHandle<()>,
}

impl Handle {
    /// A history window from the scheduler, for session `session`. It waits in the history queue of the actor:
    /// one history subscription per relay, the windows and fetches in turn, at most one request in flight
    /// (docs/spec/collect.md#req-walk, rule 5). Class `nip77`: a NIP-77 session against `local`, which reports
    /// `Need`, `Have` and `Piece` per piece of the window (docs/spec/collect.md#nip77); no `local` is an empty set.
    /// Every other class: a paged REQ walk, which at each spot check step sends `Report::Checkpoint` and waits for
    /// `check`; `local` is not read.
    pub fn history(&self, w: Window, class: Class, session: SessionId, local: Option<LocalSet>) {
        let work = match class {
            Class::Nip77 => Work::Sync {
                w,
                session,
                local: local.unwrap_or_default(),
            },
            Class::Paged | Class::Live => Work::Window { w, session },
        };
        // A send fails only when the actor ended: then nothing is asked, and no row claims anything.
        let _ = self.work.send(work);
    }

    /// The answer to the `Report::Checkpoint` of `session`: each id is asked once by id; the served ones come as
    /// `Copy`, and one served id ends the walk `inconsistent` (docs/spec/collect.md#spot-checks). No ids: nothing
    /// to test, the check passes.
    pub fn check(&self, session: SessionId, ids: Vec<EventId>) {
        let _ = self.checks.send(Check { session, ids });
    }

    /// A body fetch by id for `session`, in the same queue: at most 500 ids per filter, one filter at a time, each id
    /// once. Its copies come as `Copy` of `session`, then one `Fetched` with the ids that did not come.
    pub fn fetch(&self, ids: Vec<EventId>, session: SessionId) {
        let _ = self.work.send(Work::Fetch { ids, session });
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

    /// The cold quota of the relay is full (`true`) or has room again: while it is full the live socket is not read,
    /// and the pause limit counts that time like any other brake (docs/spec/flow.md#epoch); its history queue sends
    /// no new request, and a request that waits for its slot goes out after the hold (docs/spec/flow.md#path, step 6).
    pub fn hold_reads(&self, hold: bool) {
        self.control.send_modify(|c| c.hold = hold);
    }

    /// The live subscription closes or opens again: the governor states `sole_closed` and `closed`
    /// (docs/spec/flow.md#governor). The no-thrash hour of the actor closes it too; it opens when neither holds it.
    pub fn live(&self, sub: LiveSub) {
        self.control
            .send_modify(|c| c.closed = sub == LiveSub::Close);
    }

    /// The newest status snapshot of the relay (`status`): a clone, so the reader holds nothing of the actor. The day
    /// counters of an earlier UTC day read 0.
    pub fn status(&self) -> status::Status {
        snapshot(&self.status, self.clock.as_ref())
    }

    /// Ends when the actor ends: after `stop`, or when the sink is closed. Gives the last status snapshot, with the
    /// socket state as the actor left it.
    pub async fn join(self) -> status::Status {
        // An actor never panics on relay bytes, and a release build aborts on panic.
        let _ = self.task.await;
        snapshot(&self.status, self.clock.as_ref())
    }
}

/// A clone of the status in `board`, its day counters at the UTC day of `clock`.
fn snapshot(board: &watch::Sender<status::Status>, clock: &dyn Clock) -> status::Status {
    let mut s = board.borrow().clone();
    s.roll(clock.unix_ms());
    s
}

/// Starts the actor of `relay`. `gap_from_ms`: the start of the relay's oldest live gap that no recovery answered (its
/// live `pos` after a restart); its first live subscription asks the gap from there, and the final row of each live
/// session and recovery reports the start that it leaves (docs/spec/collect.md#live, "Recovery after a gap").
/// `pool`: the byte permits of the process; each message read takes one before it is parsed.
pub fn spawn<R: Resolve + Send + Sync + 'static>(
    relay: RelayId,
    url: RelayUrl,
    gap_from_ms: Option<i64>,
    shared: Shared<R>,
    pool: Pool,
    sink: Sink,
) -> Handle {
    start(relay, url, shared, pool, sink, Some(gap_from_ms))
}

/// Starts only the history part of the actor of `relay`: no live socket and no live subscription. For `bigbrotr relay
/// probe`, which runs `Handle::probe` once and stops (docs/spec/collect.md#class): the probe's requests go out on the
/// one history socket, so a relay that allows one connection per address gives its class, where a live socket beside
/// it could take the only place. A probe writes no session row and takes no session id.
pub fn spawn_probe<R: Resolve + Send + Sync + 'static>(
    relay: RelayId,
    url: RelayUrl,
    shared: Shared<R>,
    pool: Pool,
    sink: Sink,
) -> Handle {
    start(relay, url, shared, pool, sink, None)
}

/// The tasks of one actor: the history part, and the live part with the start of its gap when `live` is `Some`.
fn start<R: Resolve + Send + Sync + 'static>(
    relay: RelayId,
    url: RelayUrl,
    shared: Shared<R>,
    pool: Pool,
    sink: Sink,
    live: Option<Option<i64>>,
) -> Handle {
    let (stop, stopped) = watch::channel(None);
    let (control, controls) = watch::channel(Control::default());
    let (work, queue) = mpsc::unbounded_channel();
    let (checks, answers) = mpsc::unbounded_channel();
    let kinds = Arc::new(Kinds::of(&shared.policy));
    let status = Arc::new(watch::channel(status::Status::new(shared.clock.unix_ms())).0);
    let clock = Arc::clone(&shared.clock);
    let ctx = Ctx {
        relay,
        url,
        shared,
        pool,
        sink,
        broad: Arc::new(watch::channel(false).0),
        kinds,
        status: Arc::clone(&status),
    };
    let history = History::new(
        ctx.clone(),
        queue,
        answers,
        stopped.clone(),
        control.subscribe(),
    );
    let actor = live.map(|gap_from_ms| Actor {
        bucket: Bucket::new(
            ctx.shared.limits.live_per_s,
            ctx.shared.limits.burst,
            ctx.shared.clock.now(),
        ),
        ctx,
        stopped,
        control: controls,
        passes: VecDeque::new(),
        quiet_until: None,
        gap_from_ms,
        live_sub: 0,
        failures: 0,
        first_failure: None,
        violations: 0,
        live_drops: VecDeque::new(),
        rate: Rate::new(Duration::ZERO),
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
        checks,
        status,
        clock,
        task,
    }
}

/// What the live part and the history part of one actor share: who the relay is, and where reports and permits go.
struct Ctx<R> {
    relay: RelayId,
    url: RelayUrl,
    shared: Shared<R>,
    pool: Pool,
    sink: Sink,
    /// The last probe flagged the relay `broad filters refused`: the history part sets it, and the live part keeps
    /// no live subscription while it holds (docs/spec/collect.md#class).
    broad: Arc<watch::Sender<bool>>,
    /// The kinds of the live `REQ`, from the kind policy, and the note of each live session row.
    kinds: Arc<Kinds>,
    /// The status snapshot that both parts change in place (`note`) and `Handle::status` clones.
    status: Arc<watch::Sender<status::Status>>,
}

impl<R> Clone for Ctx<R> {
    fn clone(&self) -> Self {
        Self {
            relay: self.relay,
            url: self.url.clone(),
            shared: self.shared.clone(),
            pool: self.pool.clone(),
            sink: self.sink.clone(),
            broad: Arc::clone(&self.broad),
            kinds: Arc::clone(&self.kinds),
            status: Arc::clone(&self.status),
        }
    }
}

/// The live part of the actor.
struct Actor<R> {
    ctx: Ctx<R>,
    stopped: watch::Receiver<Option<Stop>>,
    control: watch::Receiver<Control>,
    /// The live rate of the relay: every `EVENT` read on its live socket takes a token.
    bucket: Bucket,
    /// The clock times at which the live subscription passed the pause limit, in the last `THRASH_SPAN`.
    passes: VecDeque<Duration>,
    /// The end of the no-thrash hour: the live subscription stays closed until then, across sockets.
    quiet_until: Option<Duration>,
    /// The start of the live coverage gap that no recovery `REQ` got an `EOSE` for.
    gap_from_ms: Option<i64>,
    /// The number of the last live subscription: a live `REQ` after a `CLOSE`, a `CLOSED` or a new socket is a new
    /// one. Only the subscription that waited for its answer at a recovery request reads the time from that request
    /// on when its session starts (`Conn::gap_waits`, `Live::reads_gap`).
    live_sub: u64,
    /// The failures of the current run, and the clock time of its first (docs/spec/collect.md#backoff).
    failures: u32,
    first_failure: Option<Duration>,
    /// Violations in a row.
    violations: u32,
    /// The clock times of the live sessions that messages above the limit ended, in the last `LIVE_DROPS_SPAN`.
    live_drops: VecDeque<Duration>,
    /// The `EVENT` messages of the live socket in the span of the live rate that runs.
    rate: Rate,
}

/// What woke the read loop: a frame, the live permit of the message that waits, or the bytes of the message pool
/// that its frame waits for.
enum Next {
    Frame(Option<Result<Message, tungstenite::Error>>),
    Permit(Option<Permit>),
    Pooled(Option<Permit>),
}

/// How a socket ended.
enum After {
    Stopped,
    Failure,
    /// No live place on the address (`DialError::Revisit`): the failure ladder paces the next attempt, but it is no
    /// failure of the relay.
    Revisit,
    Violation,
    /// The relay refused the connection: the host pause, and no step on the failure ladder.
    Refused,
    /// The probe flagged the relay `broad filters refused`: no live socket until a probe clears it.
    Flagged,
}

/// Why a live session ended `interrupted`: the `cause` of its one log line, so that an operator sees why a relay
/// keeps losing its live session without reading the `filter` column of `sessions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// The relay closed the socket: a close frame, or the end of the stream after it.
    CloseFrame,
    ReadError,
    /// A message above the message limit (docs/spec/config.md#event-size).
    MessageLimit,
    MissedPongs,
    SendFailed,
    /// The probe flagged the relay `broad filters refused` (docs/spec/collect.md#class).
    BroadFiltersRefused,
    /// A `CLOSED` of the live subscription with no refusal prefix; the prefix from `CLOSED_PREFIXES`, else `other`.
    Closed(&'static str),
    /// The 1% rule ended another session on the socket.
    Violation,
    /// `Stop::Removed`, or the handle dropped.
    Stop,
    /// More than 10 s unread in 60 s (docs/spec/collect.md#live, rule 1).
    PauseLimit,
    /// The actor sent `CLOSE`: `Handle::live`, or the no-thrash hour.
    LiveClosed,
}

impl Cause {
    /// The reason of docs/spec/census.md#check-result of a live socket that ended by this cause; `None` for an end
    /// that is no failure of the relay. A socket that broke or closed is `protocol`, missed pongs are `timeout`.
    fn reason(self) -> Option<CheckReason> {
        match self {
            Cause::CloseFrame | Cause::ReadError | Cause::MessageLimit | Cause::SendFailed => {
                Some(CheckReason::Protocol)
            }
            Cause::MissedPongs => Some(CheckReason::Timeout),
            // `violation` and `closed` name their own reason.
            Cause::Violation
            | Cause::Closed(_)
            | Cause::BroadFiltersRefused
            | Cause::Stop
            | Cause::PauseLimit
            | Cause::LiveClosed => None,
        }
    }
}

impl std::fmt::Display for Cause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Cause::CloseFrame => "close_frame",
            Cause::ReadError => "read_error",
            Cause::MessageLimit => "message_limit",
            Cause::MissedPongs => "missed_pongs",
            Cause::SendFailed => "send_failed",
            Cause::BroadFiltersRefused => "broad_filters_refused",
            Cause::Closed(prefix) => return write!(f, "closed:{prefix}"),
            Cause::Violation => "violation",
            Cause::Stop => "stop",
            Cause::PauseLimit => "pause_limit",
            Cause::LiveClosed => "live_closed",
        };
        f.write_str(name)
    }
}

/// The machine-readable prefixes of NIP-01 that end a live session `interrupted` (`rate-limited:`, `auth-required:`
/// and `restricted:` are refusals). A log line names the prefix of a `CLOSED` only from this list: the text itself is
/// relay bytes, which never enter a log (docs/spec/code.md#logs).
const CLOSED_PREFIXES: [&str; 6] = ["duplicate", "pow", "blocked", "invalid", "mute", "error"];

/// One session while it runs.
struct Running {
    id: SessionId,
    access: Access,
    method: Method,
    filter: Filter,
    /// The kind policy of a live session, for its `kept` or `skipped` note; `None` for `req` and `neg`.
    kinds: Option<Arc<Kinds>>,
    /// How a live session started; `None` for `req`.
    start: Option<&'static str>,
    /// A message above the message limit came for this session (docs/spec/config.md#event-size): the gap.
    message_limit: bool,
    /// The saturated seconds of a walk inside its written window (docs/spec/collect.md#req-walk).
    saturated: Vec<Gap>,
    started_ms: i64,
    window: Window,
    found: u64,
    bytes: u64,
    messages: u64,
    pages: u64,
    received: u64,
    invalid: u64,
    /// `neg`: the size of the relay's set for the window, summed over its pieces.
    remote_ids: u64,
    rejected: BTreeMap<String, u32>,
    /// The clock time at which the last request of this session went out: the probe times its steps from it.
    sent: Option<Duration>,
    span: Span,
}

impl Running {
    /// The `filter` column: the members of the filter asked, then the notes.
    fn filter_json(&self) -> String {
        let mut members = vec![self.filter.members()];
        if let Some(kinds) = &self.kinds {
            members.push(kinds.note());
        }
        if let Some(start) = self.start {
            members.push(format!(r#""start":"{start}""#));
        }
        if self.message_limit {
            members.push(r#""gap":"message_limit""#.to_owned());
        }
        if !self.saturated.is_empty() {
            let gaps: Vec<String> = self
                .saturated
                .iter()
                .map(|g| {
                    let kinds: Vec<String> = g.kinds.iter().map(|k| k.0.to_string()).collect();
                    format!(r#"{{"second":{},"kinds":[{}]}}"#, g.second, kinds.join(","))
                })
                .collect();
            members.push(format!(r#""saturated":[{}]"#, gaps.join(",")));
        }
        members.retain(|m| !m.is_empty());
        format!("{{{}}}", members.join(","))
    }

    /// One frame of this session.
    fn frame(&mut self, len: usize) {
        self.messages += 1;
        self.bytes = self
            .bytes
            .saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
    }

    /// The `EOSE` frame that ends one request of this session.
    fn page(&mut self, len: usize) {
        self.frame(len);
        self.pages += 1;
    }

    /// One `EVENT` of this session through `admit`. `Err(())` when the 1% rule ends the session. The caller counts
    /// an admitted copy in `found` when it keeps it.
    fn admit<R>(&mut self, r: &Received, shared: &Shared<R>) -> Result<Option<Admitted>, ()> {
        self.received += 1;
        let limits = &shared.limits;
        match admit(
            r,
            &shared.policy,
            limits.max_event_size,
            &*shared.fingerprints,
        ) {
            Ok(a) => Ok(Some(a)),
            Err(reject) => {
                let key = match reject {
                    Reject::TooLarge(kind) => format!("too_large:{}", kind.0),
                    other => other.reason().to_owned(),
                };
                *self.rejected.entry(key).or_default() += 1;
                if matches!(reject, Reject::BadId | Reject::BadSig) {
                    self.invalid += 1;
                    let limit = self
                        .received
                        .saturating_mul(u64::from(limits.invalid_permille));
                    if self.invalid >= INVALID_MIN && self.invalid.saturating_mul(1_000) > limit {
                        return Err(());
                    }
                }
                Ok(None)
            }
        }
    }
}

/// The live subscription of one socket.
struct Live {
    /// `REQ`s of the subscription that got no `EOSE` yet.
    unanswered: u32,
    /// The clock time of the last `REQ` (`EOSE_WAIT`).
    asked_at: Duration,
    filter: Filter,
    session: Option<Running>,
    /// The `req` session of the events that came before `EOSE`.
    early: Option<Running>,
    /// The next live session before its row: after the pause limit ended one (the 60 s restart), or after a renewal
    /// until the new `EOSE`. The copies read in that time are `live` copies that carry its id, and no session covers
    /// them (docs/spec/collect.md#live, rule 2); the session opens with this id.
    next: Option<Running>,
    /// A live `REQ` went out and no `CLOSE` or `CLOSED` ended it.
    subscribed: bool,
    /// `Conn::gap_waits` of a recovery that got its `EOSE` first: the gap start is the request time of that recovery,
    /// and the session of this subscription ends that gap when it starts. A later subscription has another number
    /// and ends nothing.
    reads_gap: Option<u64>,
    /// A refused `NOTICE` answered the `REQ` that waits: a further `NOTICE` refuses it no more, so a flood of them
    /// gives one pause and one report.
    refused: bool,
    /// The subscription id of the last live `REQ`, and the count of the ids of the socket. A `REQ` after a `CLOSE` of
    /// the actor (`closed`) has an id of its own, so the `CLOSED` or `EOSE` of the closed subscription, which a relay
    /// can send after the next `REQ`, answers nothing. After a `CLOSED` of the relay the id stays: nothing of the
    /// subscription follows it.
    sub: String,
    subs: u32,
    /// The actor sent `CLOSE` of `sub`.
    closed: bool,
    /// The id of the subscription before `sub`: its events before the first answer of `sub` (the relay sent them
    /// before it read the `CLOSE` of the 24 h renewal) are copies of the switch, as the events of `sub` then are.
    old_sub: Option<String>,
}

impl Live {
    /// `sub` is the id of this subscription, or of the one it replaced while no answer to it came yet.
    fn owns(&self, sub: &str) -> bool {
        sub == self.sub || (self.unanswered > 0 && self.old_sub.as_deref() == Some(sub))
    }
}

/// The keepalive of one socket.
struct Keepalive {
    next: Duration,
    waiting: bool,
    missed: u32,
    /// Reading stopped since the last ping: a pong that the actor did not read is not missing.
    paused: bool,
}

/// One open socket and its subscriptions.
struct Conn {
    socket: Socket,
    live: Live,
    /// The recovery `REQ` and its session.
    gap: Option<Running>,
    /// The subscription id of the last recovery `REQ` of the socket, and the count of them: each has its own id, so
    /// a frame of an earlier one, which a relay can send after the next `REQ`, answers nothing.
    gap_sub: String,
    gap_reqs: u32,
    /// As `Live::refused`, for the recovery `REQ`.
    gap_refused: bool,
    /// While the recovery runs: the earliest time, at or after its request, that no live session read; `None` while
    /// a session has read from the request on. It is the gap start that the recovery's `EOSE` leaves. The request
    /// time when no session ran then; else the first end of a session after it. A session that the 60 s restart
    /// opens later did not read the time before its start, so it moves nothing.
    gap_unread: Option<i64>,
    /// While the recovery runs: the number of the live subscription (`Actor::live_sub`) that waited for the answer
    /// to its `REQ` when the recovery `REQ` went out. It was open at the relay from before the request, so its
    /// session reads the time from the request on (`start_live`).
    gap_waits: Option<u64>,
    ping: Keepalive,
    /// The clock time of the next live subscription, while a pause of the host keeps it from going out.
    resubscribe_at: Option<Duration>,
    /// The live `REQ` and the recovery `REQ` that wait for their slot under the host ceiling, the live one first
    /// (docs/spec/collect.md#req-walk, rule 6). The socket is read while they wait, so a frame of their subscription
    /// that comes before they go out answers nothing.
    want_live: Option<Filter>,
    want_gap: bool,
    /// The wait for the slot of the next of them; dropped with the socket, so a stop while it waits counts nothing.
    slot: Option<SlotWait>,
    /// Unix milliseconds of the last frame: proof that the relay was there.
    last_frame_ms: i64,
    /// A send failed or ran out of time: what the socket holds of it is unknown, so nothing more is written on it
    /// and it only drops.
    broken: bool,
    /// The subscription of the message above the limit whose `Head` mark came and whose `Tail` did not.
    dropping: Option<String>,
    /// The spans in which the socket was not read.
    pauses: Pauses,
    /// A text message read and not yet parsed, with its arrival time: it waits for its live permit.
    pending: Option<(Bytes, i64)>,
    /// The bytes above the socket reserve that the frame of a text message waits for from the message pool, with the
    /// arrival time of its `Mark::Large`: no byte of the socket is read until they come (docs/spec/flow.md#permits,
    /// item 5).
    wants_pool: Option<(u64, i64)>,
    /// The bytes of the message pool that the text message being read holds; they go back when its live permit is
    /// taken, or when it passes the limit and is dropped.
    pooled: Vec<Permit>,
    /// The clock time of the 24 h renewal of the live session that runs.
    renew_at: Option<Duration>,
    /// The token bucket held the reads at the last `tick`.
    bucket_brakes: bool,
}

impl Conn {
    /// A request of the socket waits for its answer and got no frame and no refused `NOTICE` yet: the live `REQ`
    /// before its first event or `EOSE`, or the recovery `REQ` before its first event.
    fn waits(&self) -> bool {
        let live = self.live.unanswered > 0
            && self.live.early.is_none()
            && self.live.session.is_none()
            && !self.live.refused;
        live || (!self.gap_refused && self.gap.as_ref().is_some_and(|g| g.messages == 0))
    }
}

impl<R: Resolve + Send + Sync + 'static> Actor<R> {
    async fn run(mut self) {
        loop {
            if self.ctx.sink.is_closed() {
                return;
            }
            // A relay flagged `broad filters refused` gets no live subscription, so no live socket, until a probe
            // clears the flag (docs/spec/collect.md#class).
            let mut broad = self.ctx.broad.subscribe();
            tokio::select! {
                _ = broad.wait_for(|flagged| !*flagged) => {}
                () = stop_signal(&mut self.stopped) => return,
                () = self.ctx.sink.closed() => return,
            }
            // The socket state while the actor waits. A flagged relay has no live socket until a probe clears the
            // flag: it waits for its probe, at no time of its own.
            let (wait, state) = match self.connect().await {
                After::Stopped => return,
                After::Flagged => (Duration::ZERO, SocketState::Probe),
                After::Failure => (self.failure(), SocketState::Backoff),
                After::Revisit => (self.failure(), SocketState::Revisit),
                After::Violation => {
                    self.violations = self.violations.saturating_add(1);
                    let wait = retry::violation(self.violations, spread());
                    (wait, SocketState::Backoff)
                }
                After::Refused => (self.ctx.pause_left(), SocketState::Refused),
            };
            let next_ms = (state != SocketState::Probe)
                .then(|| self.ctx.shared.clock.unix_ms().saturating_add(millis(wait)));
            self.ctx.note(|s| {
                s.socket = state;
                s.next_attempt_ms = next_ms;
            });
            tokio::select! {
                () = self.ctx.shared.clock.sleep(wait) => {}
                () = stop_signal(&mut self.stopped) => return,
            }
        }
    }

    /// The next wait on the failure ladder.
    fn failure(&mut self) -> Duration {
        let now = self.ctx.shared.clock.now();
        let first = *self.first_failure.get_or_insert(now);
        self.failures = self.failures.saturating_add(1);
        retry::failure(self.failures, now.saturating_sub(first), spread())
    }

    /// A successful request ends the run of failures, and the run of refusals of the host.
    fn success(&mut self) {
        self.failures = 0;
        self.first_failure = None;
        self.ctx.note(|s| s.attempts = 0);
        self.ctx.shared.table.on_success(&self.ctx.url);
    }

    async fn connect(&mut self) -> After {
        // A dial in a pause of the host waits for its end in the table (`Table::admit`).
        let paused = self.ctx.shared.table.paused(&self.ctx.url).is_some();
        self.ctx.note(|s| {
            s.attempts = s.attempts.saturating_add(1);
            if paused {
                s.socket = SocketState::Refused;
            }
        });
        let s = &self.ctx.shared;
        let dialled = tokio::select! {
            d = dial::dial(&self.ctx.url, &s.guard, s.resolver.as_ref(), &s.table, Kind::Live, s.limits.message_max) => d,
            () = stop_signal(&mut self.stopped) => return After::Stopped,
        };
        match dialled {
            // The family, the phases and the outcomes of the dial are for the `open` row of `checks`, which collect
            // writes from v0.3 (docs/spec/census.md#checks).
            Ok(open) => {
                self.ctx.dialled(None);
                self.ctx.note(|s| {
                    s.socket = SocketState::Connected;
                    s.next_attempt_ms = None;
                });
                self.read(open.socket).await
            }
            Err(e) => {
                if self.ctx.refused_dial(&e).await {
                    return After::Refused;
                }
                tracing::debug!(relay = self.ctx.relay.0, reason = %e, "dial failed");
                // A `revisit` (no live place on the address) is no failure for health, which v0.1 does not write; the
                // ladder only paces the next attempt.
                if matches!(e.reason, DialError::Revisit) {
                    return After::Revisit;
                }
                self.ctx.dialled(Some(e.reason.reason()));
                After::Failure
            }
        }
    }

    async fn read(&mut self, socket: Socket) -> After {
        let now = self.ctx.shared.clock.now();
        let mut c = Conn {
            socket,
            live: Live {
                unanswered: 0,
                asked_at: now,
                filter: Filter::default(),
                session: None,
                early: None,
                next: None,
                subscribed: false,
                reads_gap: None,
                refused: false,
                sub: LIVE.to_owned(),
                subs: 1,
                closed: false,
                old_sub: None,
            },
            gap: None,
            gap_sub: GAP.to_owned(),
            gap_reqs: 0,
            gap_refused: false,
            gap_unread: None,
            gap_waits: None,
            ping: Keepalive {
                next: now + PING_EVERY,
                waiting: false,
                missed: 0,
                paused: false,
            },
            resubscribe_at: None,
            want_live: None,
            want_gap: false,
            slot: None,
            last_frame_ms: self.ctx.shared.clock.unix_ms(),
            broken: false,
            dropping: None,
            pauses: Pauses::new(now),
            pending: None,
            wants_pool: None,
            pooled: Vec::new(),
            renew_at: None,
            bucket_brakes: false,
        };
        self.rate = Rate::new(now);
        let after = self.read_on(&mut c).await;
        // The bytes after the last frame: pings, marks, a frame not read to its end.
        let received = self.ctx.shared.table.metrics().received(Method::Live);
        c.socket.ws.get_mut().count_read(&received);
        // The span that runs when the socket ends counts too.
        let now = self.ctx.shared.clock.now();
        if let Some(span) = c.pauses.resume(now) {
            self.count_pause(span);
        }
        self.ctx.note(|s| s.live_rate = 0.0);
        after
    }

    async fn read_on(&mut self, c: &mut Conn) -> After {
        let mut broad = self.ctx.broad.subscribe();
        loop {
            if self.ctx.sink.is_closed() {
                return After::Stopped;
            }
            if *broad.borrow_and_update() {
                return self.broad_refused(c).await;
            }
            if self.tick(c).await.is_err() {
                return self.lost(c).await;
            }
            if c.slot.is_none() && (c.want_live.is_some() || c.want_gap) {
                c.slot = Some(self.ctx.slot());
            }
            // A slot that is there at once is taken before any frame: a request with room goes out when it is wanted,
            // and the socket is read while one waits.
            if let Some(slot) = c.slot.as_mut().and_then(FutureExt::now_or_never) {
                c.slot = None;
                if self.asked(c, slot).await.is_err() {
                    return self.lost(c).await;
                }
                continue;
            }
            let now = self.ctx.shared.clock.now();
            // Only the frames wait while reading is stopped: a slot, a permit, a timer and a wish of collect still
            // wake the actor.
            let reading = c.pauses.stopped_ms().is_none();
            let wake = self.wake(c, now);
            let waiting = c.pending.as_ref().map(|(text, _)| text.len());
            let wants = c
                .wants_pool
                .map(|(bytes, _)| usize::try_from(bytes).unwrap_or(usize::MAX));
            let next = tokio::select! {
                f = c.socket.ws.next(), if reading => Next::Frame(f),
                p = self.ctx.permit(PoolKind::Live, waiting.unwrap_or(0)), if waiting.is_some() => Next::Permit(p),
                p = self.ctx.permit(PoolKind::Message, wants.unwrap_or(0)), if wants.is_some() => Next::Pooled(p),
                slot = slot(&mut c.slot) => {
                    c.slot = None;
                    match self.asked(c, slot).await {
                        Ok(()) => continue,
                        Err(()) => return self.lost(c).await,
                    }
                }
                () = self.ctx.shared.clock.sleep(wake.saturating_sub(now)) => continue,
                changed = self.control.changed() => match changed {
                    Ok(()) => continue,
                    // The handle dropped.
                    Err(_) => return self.goodbye(c).await,
                },
                () = stop_signal(&mut self.stopped) => return self.goodbye(c).await,
                // The loop ends the socket at its next turn.
                _ = broad.changed() => continue,
            };
            let frame = match next {
                Next::Frame(frame) => frame,
                Next::Permit(permit) => {
                    let Some((text, at)) = c.pending.take() else {
                        continue;
                    };
                    let Some(permit) = permit else {
                        return self.close(c, at, Cause::MessageLimit).await;
                    };
                    c.pooled.clear();
                    if let Some(after) = self.message(c, &text, permit, at).await {
                        return after;
                    }
                    continue;
                }
                Next::Pooled(permit) => {
                    let Some((_, at)) = c.wants_pool.take() else {
                        continue;
                    };
                    let Some(permit) = permit else {
                        return self.close(c, at, Cause::MessageLimit).await;
                    };
                    pooled(c, permit);
                    continue;
                }
            };
            let at = self.ctx.shared.clock.unix_ms();
            let msg = match frame {
                Some(Ok(msg)) => msg,
                Some(Err(tungstenite::Error::Capacity(CapacityError::MessageTooLong {
                    ..
                }))) => {
                    return self.close(c, at, Cause::MessageLimit).await;
                }
                Some(Err(_)) => return self.close(c, at, Cause::ReadError).await,
                None => return self.close(c, at, Cause::CloseFrame).await,
            };
            c.last_frame_ms = at;
            let text = match msg {
                Message::Text(text) => Bytes::from(text),
                Message::Pong(_) => {
                    c.ping.waiting = false;
                    c.ping.missed = 0;
                    continue;
                }
                Message::Close(_) => return self.close(c, at, Cause::CloseFrame).await,
                Message::Binary(_) => {
                    // Every binary message is a mark: `limit::Limit` drops those of the relay, no NIP-01 messages.
                    if let Some(mark) = c.socket.ws.get_mut().mark()
                        && let Some(after) = self.dropped(c, mark, at).await
                    {
                        return after;
                    }
                    continue;
                }
                // A ping gets its pong from the WebSocket layer.
                Message::Ping(_) | Message::Frame(_) => continue,
            };
            // The bytes of the message hold a live permit from here on; without room the socket is not read until
            // one is free (`Next::Permit`).
            let bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
            let Some(permit) = self.ctx.pool.try_take(PoolKind::Live, bytes) else {
                if bytes > self.ctx.pool.size(PoolKind::Live) {
                    // Larger than the whole live pool: it can never be held, like a message above the limit.
                    return self.close(c, at, Cause::MessageLimit).await;
                }
                // Reading stops at the arrival of this frame, not at the next `tick`: a session that ends while it
                // waits never covers the time after it, which no copy of the relay was read in.
                stop_reading(c, self.ctx.shared.clock.now(), at);
                c.pending = Some((text, at));
                continue;
            };
            c.pooled.clear();
            if let Some(after) = self.message(c, &text, permit, at).await {
                return after;
            }
        }
    }

    /// What the clock and the brakes decide before the next read: the pause limit, whether the socket is read, the
    /// live subscription (closed, opened, restarted after a pause, renewed), and the keepalive. `Err` when the second
    /// pong in a row is missing or a send fails.
    async fn tick(&mut self, c: &mut Conn) -> Result<(), ()> {
        let now = loop {
            let now = self.ctx.shared.clock.now();
            let now_ms = self.ctx.shared.clock.unix_ms();
            if let Some(first_ms) = c.pauses.passed(now) {
                self.pause_passed(c, now, first_ms).await;
            }
            if self.braked(c, now) {
                stop_reading(c, now, now_ms);
            }
            self.live_state(c, now).await?;
            // After every report of this turn: a stop that `emit` set at a full channel ends here, when the report
            // is through, and not at a later wake.
            let now = self.ctx.shared.clock.now();
            if !self.braked(c, now)
                && let Some(span) = c.pauses.resume(now)
            {
                self.count_pause(span);
            }
            // A report that waited past the pause limit: the limit decides before the next frame is read.
            if c.pauses.unread(now) <= PAUSE_LIMIT {
                break now;
            }
        };
        if let Some(rate) = self.rate.roll(now) {
            let bucket = self.bucket.level(now);
            self.ctx.note(|s| {
                s.live_rate = rate;
                s.bucket = bucket;
            });
        }
        if c.ping.next <= now {
            if c.ping.waiting && !c.ping.paused {
                c.ping.missed += 1;
                if c.ping.missed >= MISSED_PONGS {
                    return Err(());
                }
            }
            c.ping.waiting = true;
            c.ping.paused = c.pauses.stopped_ms().is_some();
            c.ping.next = now + PING_EVERY;
            send(c, Message::Ping(Bytes::new())).await?;
        }
        Ok(())
    }

    /// A brake holds the reads at `now`: a message that waits for its live permit or for the message pool, the hold
    /// of collect, or the token bucket.
    fn braked(&mut self, c: &mut Conn, now: Duration) -> bool {
        c.bucket_brakes = self.bucket.wait(now).is_some();
        c.pending.is_some()
            || c.wants_pool.is_some()
            || self.control.borrow().hold
            || c.bucket_brakes
    }

    /// The next clock time at which `tick` has something to do; a frame, a slot, a permit or a wish of collect wakes
    /// the actor earlier.
    fn wake(&mut self, c: &Conn, now: Duration) -> Duration {
        let times = [
            c.resubscribe_at,
            self.quiet_until.filter(|_| !c.live.subscribed),
            c.renew_at,
            self.restart_at(c),
            c.pauses.over_at(now),
            self.bucket.wait(now),
            Some(self.rate.ends_at()),
        ];
        // A time that is due and still waits on another condition has the wake of that condition.
        times
            .into_iter()
            .flatten()
            .filter(|&t| t > now)
            .fold(c.ping.next, Duration::min)
    }

    /// The live subscription as collect and the no-thrash hour want it: `CLOSE` when one of them closes it, a new
    /// subscription when neither does; the 60 s restart after a pause; the 24 h renewal. Every `REQ` waits for its
    /// slot (`asked`); a pause of the host holds them all until `resubscribe_at` (`wait_pause`).
    async fn live_state(&mut self, c: &mut Conn, now: Duration) -> Result<(), ()> {
        let quiet = self.quiet_until.is_some_and(|q| now < q);
        if quiet || self.control.borrow().closed {
            if c.live.subscribed || c.want_live.is_some() || c.want_gap {
                return self.close_live(c).await;
            }
            return Ok(());
        }
        // The pause of the host that `wait_pause` met: no request is wanted before its end. The restart opens its
        // session in it; its recovery waits.
        let paused = c.resubscribe_at.is_some_and(|r| r > now);
        if !paused {
            let resumed = c.resubscribe_at.take().is_some();
            if resumed {
                self.ctx.note(|s| {
                    s.socket = SocketState::Connected;
                    s.next_attempt_ms = None;
                });
            }
            if resumed || (!c.live.subscribed && c.want_live.is_none()) {
                self.subscribe(c);
            }
        }
        if self.restart_at(c).is_some_and(|r| r <= now) {
            self.restart(c).await;
        }
        let renew = c.renew_at.is_some_and(|r| r <= now);
        if renew && !paused && c.live.session.is_some() && c.want_live.is_none() {
            // The session reads on until the new `REQ` has its slot (`renewal`).
            c.want_live = Some(c.live.filter.clone());
        }
        Ok(())
    }

    /// The instant of the 60 s restart: 60 s of reading without a pause after the pause limit ended a session
    /// (docs/spec/collect.md#live, rule 2). `None` while reading is stopped or no restart waits.
    fn restart_at(&self, c: &Conn) -> Option<Duration> {
        let waits = c.live.next.is_some() && c.live.session.is_none() && c.live.unanswered == 0;
        if !waits {
            return None;
        }
        c.pauses.may_start()
    }

    /// The pause limit passed at `now`: the live session ends `interrupted` at `first_ms`, the instant reading first
    /// stopped in the window, and the next waits for the 60 s restart. The no-thrash rule counts the pass when it
    /// ended a session, or when the token bucket held the reads: a relay above the bucket never reads 60 s without a
    /// pause, so it ends one session only. A wait on this side (a permit, the cold quota, the channel) is no fault of
    /// the relay. The third count within the hour closes the subscription for the no-thrash hour
    /// (docs/spec/collect.md#live, rules 1 to 3).
    async fn pause_passed(&mut self, c: &mut Conn, now: Duration, first_ms: i64) {
        if !c.live.subscribed {
            return;
        }
        let counts = c.live.session.is_some() || c.bucket_brakes;
        if let Some(live) = c.live.session.take() {
            self.ctx.shared.table.metrics().live_pause_ends.inc();
            // A renewal that waits for its slot has no session to end: the restart opens the next one.
            unwant_live(c);
            let at = first_ms.max(live.started_ms);
            let id = self.ctx.shared.ids.next().await;
            let window = Window { t_from: 0, t_to: 0 };
            c.live.next =
                Some(
                    self.ctx
                        .running(id, Method::Live, c.live.filter.clone(), None, at, window),
                );
            // The subscription was answered: only the 60 s restart starts the next session, also on a relay that
            // never sends `EOSE` (no first event after 30 s starts one).
            c.live.unanswered = 0;
            c.renew_at = None;
            self.end_live(c, Some(live), Status::Interrupted, at, Cause::PauseLimit)
                .await;
        }
        if !counts {
            return;
        }
        while self
            .passes
            .front()
            .is_some_and(|&t| now.saturating_sub(t) >= THRASH_SPAN)
        {
            self.passes.pop_front();
        }
        self.passes.push_back(now);
        if self.passes.len() >= THRASH_PASSES {
            self.quiet_until = Some(now + THRASH_CLOSE);
        }
    }

    /// The 60 s restart: the next live session opens now on the same subscription, and the recovery asks the gap.
    async fn restart(&mut self, c: &mut Conn) {
        let Some(next) = c.live.next.take() else {
            return;
        };
        let at = self.ctx.shared.clock.unix_ms();
        let window = Window { t_from: 0, t_to: 0 };
        let live = self.ctx.running(
            next.id,
            Method::Live,
            c.live.filter.clone(),
            Some("resume"),
            at,
            window,
        );
        c.live.session = Some(self.announce(c, live).await);
        c.renew_at = Some(self.ctx.shared.clock.now() + RENEW);
        c.want_gap = self.gap_from_ms.is_some();
    }

    /// The 24 h renewal, now that its `REQ` has a slot: the live session ends `ok` at the last instant read, `CLOSE`,
    /// and the filter of the new `REQ`; a recovery of the switch follows it. A relay that ignored `limit:0` got a
    /// filter from a time: the new one is from now. `Err` when the `CLOSE` fails.
    async fn renewal(&mut self, c: &mut Conn) -> Result<Filter, ()> {
        let at = self.read_until(c);
        let live = c.live.session.take();
        let id = self.ctx.shared.ids.next().await;
        let window = Window { t_from: 0, t_to: 0 };
        c.live.next =
            Some(
                self.ctx
                    .running(id, Method::Live, c.live.filter.clone(), None, at, window),
            );
        c.renew_at = None;
        self.end_live(c, live, Status::Ok, at, Cause::Stop).await;
        close_live_sub(c).await?;
        c.want_gap = self.gap_from_ms.is_some();
        Ok(Filter {
            since: c.live.filter.since.map(|_| unix_s(at)),
            ..c.live.filter.clone()
        })
    }

    /// `CLOSE` for the live subscription: its session ends `interrupted` at the last instant read; the socket stays.
    /// A live or recovery `REQ` that waits for its slot is dropped with the slot, so no `REQ` goes out after the
    /// `CLOSE`; the subscription that opens again asks the gap.
    async fn close_live(&mut self, c: &mut Conn) -> Result<(), ()> {
        c.want_live = None;
        c.want_gap = false;
        c.slot = None;
        let at = self.read_until(c);
        if let Some(early) = c.live.early.take() {
            self.end(c, early, Status::Interrupted, at).await;
        }
        let live = c.live.session.take();
        if live.is_some() {
            self.end_live(c, live, Status::Interrupted, at, Cause::LiveClosed)
                .await;
        }
        c.live.next = None;
        c.live.unanswered = 0;
        c.renew_at = None;
        if !std::mem::take(&mut c.live.subscribed) {
            return Ok(());
        }
        close_live_sub(c).await
    }

    /// The last instant at which the socket was read: now, or the start of the stop that runs.
    fn read_until(&self, c: &Conn) -> i64 {
        c.pauses
            .stopped_ms()
            .unwrap_or_else(|| self.ctx.shared.clock.unix_ms())
    }

    fn count_pause(&self, span: Duration) {
        self.ctx
            .shared
            .table
            .metrics()
            .read_pause_seconds
            .inc_by(span.as_secs_f64());
        self.ctx
            .note(|s| s.read_pause = s.read_pause.saturating_add(span));
    }

    /// The live `REQ`, unless the live subscription is asked already, and the recovery `REQ` of a gap not yet asked
    /// (docs/spec/collect.md#live): both wait for their slot (`asked`). None while the relay is flagged `broad
    /// filters refused`: the read loop then ends the socket.
    fn subscribe(&self, c: &mut Conn) {
        if *self.ctx.broad.borrow() {
            return;
        }
        if !c.live.subscribed {
            c.want_live = Some(Filter {
                kinds: self.ctx.kinds.asked(),
                limit: Some(0),
                ..Filter::default()
            });
        }
        c.want_gap = self.gap_from_ms.is_some();
    }

    /// The slot of the next waiting request came, and the request goes out; or the pause of the host runs, and the
    /// waiting requests go out after it (docs/spec/collect.md#backoff, rules 2 and 3). `Err` when the send fails.
    async fn asked(&mut self, c: &mut Conn, slot: Result<RequestSlot, Pause>) -> Result<(), ()> {
        let Ok(slot) = slot else {
            return self.wait_pause(c).await;
        };
        // The flag came while the slot waited: the read loop ends the socket at its next turn.
        if *self.ctx.broad.borrow() {
            return Ok(());
        }
        if let Some(filter) = c.want_live.take() {
            // Only the 24 h renewal asks a live `REQ` while a live session runs.
            let renews = c.live.session.is_some();
            let filter = if renews {
                self.renewal(c).await?
            } else {
                filter
            };
            // After a `CLOSE` of the actor, an id of its own.
            if std::mem::take(&mut c.live.closed) {
                let sub = sub_id(LIVE, c.live.subs);
                c.live.subs = c.live.subs.saturating_add(1);
                c.live.old_sub = Some(std::mem::replace(&mut c.live.sub, sub));
            }
            // A new request, which waits for its answer.
            let sub = c.live.sub.clone();
            req(c, slot, &sub, filter.clone()).await?;
            c.live.unanswered = 1;
            c.live.asked_at = self.ctx.shared.clock.now();
            c.live.filter = filter;
            c.live.refused = false;
            // A `REQ` after a `CLOSE` (the renewal) or with no subscription out is a new subscription; the one that
            // replaces a subscription that ignored `limit:0` continues it.
            if renews || !c.live.subscribed {
                self.live_sub += 1;
            }
            c.live.subscribed = true;
            return Ok(());
        }
        if !std::mem::take(&mut c.want_gap) {
            return Ok(());
        }
        let Some(from_ms) = self.gap_from_ms else {
            return Ok(());
        };
        let now_ms = self.ctx.shared.clock.unix_ms();
        let until = unix_s(now_ms);
        let filter = Filter {
            kinds: self.ctx.kinds.asked(),
            since: Some(unix_s(from_ms).saturating_sub(RECOVERY_MARGIN_S)),
            until: Some(until),
            limit: None,
        };
        if let Some(old) = c.gap.take() {
            self.end(c, old, Status::Interrupted, now_ms).await;
            let old_sub = std::mem::take(&mut c.gap_sub);
            req_close(c, &old_sub).await?;
        }
        c.gap_sub = sub_id(GAP, c.gap_reqs);
        c.gap_reqs = c.gap_reqs.saturating_add(1);
        let sub = c.gap_sub.clone();
        req(c, slot, &sub, filter.clone()).await?;
        c.gap_refused = false;
        // The live `REQ` goes out first (`want_live` above), so a subscription with no answer yet is older than this
        // request. One that the pause limit ended has its answer: its 60 s restart reads from its own start only.
        c.gap_unread = c.live.session.is_none().then_some(now_ms);
        c.gap_waits = (c.live.subscribed && c.live.session.is_none() && c.live.unanswered > 0)
            .then_some(self.live_sub);
        // `until` is in the filter: the window asked ends after it.
        let to = until.saturating_add(1);
        let window = Window {
            t_from: to,
            t_to: to,
        };
        let gap = self
            .open(c, Method::Req, filter, None, now_ms, window)
            .await;
        c.gap = Some(gap);
        Ok(())
    }

    /// The pause of the host keeps the waiting requests from going out: they are asked again at its end. A live `REQ`
    /// that was to replace a subscription that ignored `limit:0` is a refused request: the `req` session of that
    /// subscription ends `refused` now, and the subscription closes. A renewal waits with them: its session reads on.
    /// `Err` when the `CLOSE` fails.
    async fn wait_pause(&mut self, c: &mut Conn) -> Result<(), ()> {
        c.want_gap = false;
        self.hold_for_pause(c);
        if c.want_live.take().is_some()
            && let Some(early) = c.live.early.take()
        {
            let at = self.ctx.shared.clock.unix_ms();
            self.end(c, early, Status::Refused, at).await;
            c.live.subscribed = false;
            return close_live_sub(c).await;
        }
        Ok(())
    }

    /// The pause of the host holds the live requests: they go out at its end (`resubscribe_at`), and until then the
    /// socket state is `refused`.
    fn hold_for_pause(&self, c: &mut Conn) {
        let left = self.ctx.pause_left();
        c.resubscribe_at = Some(self.ctx.shared.clock.now() + left);
        let next_ms = self.ctx.shared.clock.unix_ms().saturating_add(millis(left));
        self.ctx.note(|s| {
            s.socket = SocketState::Refused;
            s.next_attempt_ms = Some(next_ms);
        });
    }

    /// A report of the live part to collect. A full channel stops the reads like a brake: the time the report waits
    /// is unread time, and the pause limit counts it.
    async fn emit(&mut self, c: &mut Conn, report: Report) {
        match self.ctx.sink.try_send(report) {
            // A closed sink means collect stops: the read loop sees it and ends.
            Ok(()) | Err(TrySendError::Closed(_)) => {}
            Err(TrySendError::Full(report)) => {
                let now = self.ctx.shared.clock.now();
                stop_reading(c, now, self.ctx.shared.clock.unix_ms());
                self.ctx.report(report).await;
            }
        }
    }

    /// `Ctx::end` through `emit`, for a session of the live socket. The row of the live session and of a recovery
    /// carries the gap start that this end leaves; the `req` row of the early events (its window is empty, a
    /// recovery's is after its `until`) changes no gap.
    async fn end(&mut self, c: &mut Conn, s: Running, status: Status, at: i64) {
        let gap = (s.method == Method::Live || s.window.t_to > 0).then_some(self.gap_from_ms);
        let report = self.ctx.ended(s, status, at, gap);
        self.emit(c, report).await;
    }

    /// A new session with the next id of the process; its open row goes to collect through `emit`.
    async fn open(
        &mut self,
        c: &mut Conn,
        method: Method,
        filter: Filter,
        start: Option<&'static str>,
        at: i64,
        window: Window,
    ) -> Running {
        let id = self.ctx.shared.ids.next().await;
        let s = self.ctx.running(id, method, filter, start, at, window);
        self.announce(c, s).await
    }

    /// The open row of `s` to collect through `emit`.
    async fn announce(&mut self, c: &mut Conn, s: Running) -> Running {
        let report = self.ctx.open_row(&s);
        self.emit(c, report).await;
        s
    }

    /// `Ctx::refused` through `emit`.
    async fn refused(&mut self, c: &mut Conn, answer: &Answer<'_>) -> bool {
        let Some(report) = self.ctx.refusal(answer) else {
            return false;
        };
        self.emit(c, report).await;
        true
    }

    /// A text frame and the permit of its bytes. `Some` when it ends the socket.
    async fn message(
        &mut self,
        c: &mut Conn,
        text: &Bytes,
        permit: Permit,
        at: i64,
    ) -> Option<After> {
        // The bytes read up to this frame count for its session: `req` for a frame of a recovery subscription, else
        // `live` (`bb_net_received_bytes_total{method}`).
        let parsed = RelayMsg::parse(text);
        let method = match &parsed {
            Ok(
                RelayMsg::Event { sub, .. } | RelayMsg::Eose { sub } | RelayMsg::Closed { sub, .. },
            ) if sub.starts_with(GAP) => Method::Req,
            _ => Method::Live,
        };
        let received = self.ctx.shared.table.metrics().received(method);
        c.socket.ws.get_mut().count_read(&received);
        let Ok(msg) = parsed else {
            // Not NIP-01: counted on the live session and dropped.
            if let Some(s) = c.live.session.as_mut() {
                s.frame(text.len());
            }
            return None;
        };
        match msg {
            RelayMsg::Event { sub, event } => {
                let now = self.ctx.shared.clock.now();
                self.bucket.take(now);
                self.rate.event();
                let bucket = self.bucket.level(now);
                self.ctx.note(|s| {
                    s.live_event_at_ms = Some(at);
                    s.bucket = bucket;
                });
                let raw = text.slice_ref(event);
                self.event(c, &sub, raw, text.len(), permit, at).await
            }
            RelayMsg::Eose { sub } => self.eose(c, &sub, text.len(), at).await,
            RelayMsg::Closed {
                sub,
                message,
                params,
            } => {
                self.closed(c, &sub, &message, params.as_deref(), text.len(), at)
                    .await
            }
            RelayMsg::Notice { message } => {
                if let Some(s) = c.live.session.as_mut() {
                    s.frame(text.len());
                }
                // A `NOTICE` of the refused class pauses the host; the live subscription stays open and is read
                // (docs/spec/collect.md#live). It is a refusal only while a request of the socket has no other answer.
                let answer = Answer::Notice {
                    text: &message,
                    answered: !c.waits(),
                };
                if self.refused(c, &answer).await {
                    // It answers every request that waits on the socket: each gives one refused `NOTICE` at most; its
                    // `CLOSED rate-limited:` still counts (docs/spec/collect.md#backoff, rule 4).
                    c.live.refused = true;
                    c.gap_refused = true;
                }
                None
            }
            RelayMsg::Other => {
                if let Some(s) = c.live.session.as_mut() {
                    s.frame(text.len());
                }
                None
            }
        }
    }

    async fn event(
        &mut self,
        c: &mut Conn,
        sub: &str,
        raw: Bytes,
        len: usize,
        permit: Permit,
        at: i64,
    ) -> Option<After> {
        let s = self.session(c, sub, at).await?;
        // The receive time is read after the last wait of the frame, its permit and the id of a session that it
        // opens: collect moves W up to 1 s before an instant at which no copy is on its channel, so only the checks
        // may lie between this instant and the channel (docs/spec/collect.md, W).
        let recv_ms = self.ctx.shared.clock.unix_ms();
        s.frame(len);
        let r = Received {
            relay: self.ctx.relay,
            session: s.id,
            method: s.method,
            raw,
            recv_ms,
            permit,
        };
        let admitted = s.admit(&r, &self.ctx.shared);
        if matches!(admitted, Ok(Some(_))) {
            s.found += 1;
        }
        // A session that the keepalive ends, ends at its last frame: never before a copy of it.
        c.last_frame_ms = recv_ms;
        match admitted {
            Ok(Some(copy)) => {
                let copy = Report::Copy {
                    copy,
                    permit: r.permit,
                };
                self.emit(c, copy).await;
                None
            }
            Ok(None) => None,
            Err(()) => Some(self.violation(c, sub, at).await),
        }
    }

    /// The session of an `EVENT` of `sub` that arrived at `at`; `None` for a subscription that is closed, or not ours.
    async fn session<'c>(
        &mut self,
        c: &'c mut Conn,
        sub: &str,
        at: i64,
    ) -> Option<&'c mut Running> {
        match sub {
            _ if sub == c.live.sub && c.live.session.is_some() => c.live.session.as_mut(),
            _ if sub == c.live.sub && c.live.unanswered > 0 => {
                let late = self.ctx.shared.clock.now().saturating_sub(c.live.asked_at) >= EOSE_WAIT;
                if late {
                    // No `EOSE` within 30 s: the live session starts at this event, and the relay answered, as with
                    // an `EOSE` (docs/spec/collect.md#backoff). Events before the limit reset nothing: they can be
                    // the stored answer of a relay that ignores `limit:0` and then drops.
                    self.success();
                    self.start_live(c, "first_event", at).await;
                    c.live.session.as_mut()
                } else if c.live.next.is_some() {
                    // A renewal: events of the subscription before the new `EOSE` (docs/spec/collect.md#live).
                    c.live.next.as_mut()
                } else {
                    // Before `EOSE` the relay ignores `limit:0`: these are `req` copies of their own session.
                    if c.live.early.is_none() {
                        let window = Window { t_from: 0, t_to: 0 };
                        let filter = c.live.filter.clone();
                        let early = self.open(c, Method::Req, filter, None, at, window).await;
                        c.live.early = Some(early);
                    }
                    c.live.early.as_mut()
                }
            }
            // The 60 s restart after a pause; or the subscription that the renewal closed, before the answer of
            // the new one.
            _ if c.live.owns(sub) => c.live.next.as_mut(),
            _ if sub == c.gap_sub => c.gap.as_mut(),
            _ => None,
        }
    }

    /// A mark of `limit::Limit`: a `Large` one asks for the message pool (`large`); the others mark a text message
    /// above the message limit, which `Limit` reads and drops unheld (docs/spec/config.md#event-size). At its `Head`
    /// the session of its subscription counts the message and its bytes so far and holds the message-limit gap, and
    /// the socket stays. A live session ends at the message, and the next one starts at once on the same
    /// subscription: the live coverage misses this message only, which the gap names, so no recovery asks for it
    /// again; past `LIVE_DROPS` in `LIVE_DROPS_SPAN` the running live session holds the gap and reads on, as the
    /// recovery `req` does, so the socket stays and the session rows stay bounded. A message that is no `EVENT` (a
    /// `CLOSED`, an `EOSE`) cannot be read, so the socket ends, every session with the gap. At its `Tail` the rest of
    /// its bytes count in the session of its subscription that runs then.
    async fn dropped(&mut self, c: &mut Conn, mark: Mark, at: i64) -> Option<After> {
        let (head, bytes) = match mark {
            Mark::Head { head, bytes } => (head, bytes),
            Mark::Tail { bytes } => {
                let sub = c.dropping.take()?;
                let s = running(c, &sub)?;
                s.bytes = s.bytes.saturating_add(bytes);
                return None;
            }
            Mark::Large { bytes } => return self.large(c, bytes, at).await,
        };
        // A message in fragments that passed the limit after it took bytes of the message pool: dropped unheld.
        c.pooled.clear();
        let Some(sub) = RelayMsg::event_sub(&head) else {
            // Counted on the live session, as a message that is no NIP-01.
            if let Some(s) = c.live.session.as_mut() {
                s.messages += 1;
                s.bytes = s.bytes.saturating_add(bytes);
            }
            return Some(self.close(c, at, Cause::MessageLimit).await);
        };
        let s = self.session(c, &sub, at).await?;
        s.messages += 1;
        s.bytes = s.bytes.saturating_add(bytes);
        s.message_limit = true;
        let live = sub == c.live.sub && c.live.session.is_some();
        c.dropping = Some(sub);
        if !live {
            return None;
        }
        let now = self.ctx.shared.clock.now();
        while self
            .live_drops
            .front()
            .is_some_and(|&t| now.saturating_sub(t) >= LIVE_DROPS_SPAN)
        {
            self.live_drops.pop_front();
        }
        if self.live_drops.len() >= LIVE_DROPS {
            return None;
        }
        self.live_drops.push_back(now);
        let live = c.live.session.take()?;
        self.log_interrupted(live.id, Cause::MessageLimit);
        self.end(c, live, Status::Interrupted, at).await;
        let window = Window { t_from: 0, t_to: 0 };
        let filter = c.live.filter.clone();
        let next = self
            .open(c, Method::Live, filter, Some("resume"), at, window)
            .await;
        c.live.session = Some(next);
        None
    }

    /// A text message under the limit passes the socket reserve with its next frame: the `bytes` above the reserve
    /// come from the message pool before its payload is read (docs/spec/flow.md#permits, item 5). Without room the
    /// socket waits (`Next::Pooled`), and the pause rule counts the wait as any brake (`braked`). Bytes that the whole
    /// pool can never hold end the socket as a message above the limit, as the live pool does.
    async fn large(&mut self, c: &mut Conn, bytes: u64, at: i64) -> Option<After> {
        if bytes > self.ctx.pool.size(PoolKind::Message) {
            return Some(self.close(c, at, Cause::MessageLimit).await);
        }
        match self.ctx.pool.try_take(PoolKind::Message, bytes) {
            Some(permit) => pooled(c, permit),
            None => c.wants_pool = Some((bytes, at)),
        }
        None
    }

    /// An `EOSE`. `Some` when the request it makes fails, which ends the socket.
    async fn eose(&mut self, c: &mut Conn, sub: &str, len: usize, at: i64) -> Option<After> {
        match sub {
            // Only an answer of the live subscription that runs: the `EOSE` of one that the renewal closed is no
            // answer to the new `REQ`.
            _ if sub == c.live.sub && c.live.unanswered > 0 => {
                self.success();
                c.live.unanswered -= 1;
                match (c.live.session.as_mut(), c.live.early.as_mut()) {
                    (Some(s), _) => s.frame(len),
                    // The stored answer to the live `REQ` ended: one page of the early `req` session.
                    (None, Some(early)) => early.page(len),
                    (None, None) => {}
                }
                if c.live.session.is_some() || c.live.unanswered > 0 {
                    return None;
                }
                if c.live.early.is_some() && c.live.filter.since.is_none() {
                    // The relay ignored `limit:0`: the subscription is replaced with one from now, a new request that
                    // waits for its slot. In a pause of the host it does not go out (`wait_pause`).
                    c.want_live = Some(Filter {
                        since: Some(unix_s(at)),
                        ..c.live.filter.clone()
                    });
                    return None;
                }
                let how = if c.live.filter.since.is_some() {
                    "since"
                } else {
                    "eose"
                };
                self.start_live(c, how, at).await;
                None
            }
            // Only the `EOSE` of the recovery that runs is a successful request: a repeated one, or one of an earlier
            // recovery, resets nothing.
            _ if sub == c.gap_sub => {
                if let Some(mut s) = c.gap.take() {
                    self.success();
                    s.page(len);
                    // The recovery asked up to its request time: the gap that stays starts at the earliest time
                    // after it that no live session read. A subscription that still waits for its answer (its
                    // `REQ`, or the `REQ` that replaces it) reads from the request on once its session starts
                    // (`start_live`).
                    self.gap_from_ms = c.gap_unread.take();
                    c.live.reads_gap = c.gap_waits.take();
                    self.end(c, s, Status::Interrupted, at).await;
                    if req_close(c, sub).await.is_err() {
                        return Some(self.lost(c).await);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// The live session starts at `at`, with the id that its copies before it carry when there were such; the `req`
    /// session of the early events ends there.
    async fn start_live(&mut self, c: &mut Conn, how: &'static str, at: i64) {
        if let Some(early) = c.live.early.take() {
            self.end(c, early, Status::Interrupted, at).await;
        }
        let window = Window { t_from: 0, t_to: 0 };
        let filter = c.live.filter.clone();
        let live = match c.live.next.take() {
            Some(next) => {
                let live = self
                    .ctx
                    .running(next.id, Method::Live, filter, Some(how), at, window);
                self.announce(c, live).await
            }
            None => {
                self.open(c, Method::Live, filter, Some(how), at, window)
                    .await
            }
        };
        c.live.session = Some(live);
        c.renew_at = Some(self.ctx.shared.clock.now() + RENEW);
        // This subscription was open at the relay from before the recovery request, so its session reads the time
        // from that request on: the gap that an answered recovery left at its request time ends, and a recovery that
        // still runs leaves none (only its `EOSE` reads `gap_unread`, so one that ended with no answer changes
        // nothing). A number of an earlier subscription matches nothing.
        if c.live.reads_gap.take() == Some(self.live_sub) {
            self.gap_from_ms = None;
        }
        if c.gap_waits.take() == Some(self.live_sub) {
            c.gap_unread = None;
        }
    }

    async fn closed(
        &mut self,
        c: &mut Conn,
        sub: &str,
        message: &str,
        params: Option<&str>,
        len: usize,
        at: i64,
    ) -> Option<After> {
        let status = closed_status(message);
        let answer = Answer::Closed { message, params };
        match sub {
            // Only the `CLOSED` of the live subscription that runs ends it: one of an earlier subscription (the
            // answer to the `CLOSE` of the renewal) ends nothing.
            _ if sub == c.live.sub && c.live.subscribed => {
                let ends_socket = status != Status::Refused;
                if ends_socket {
                    settle(c);
                }
                c.live.unanswered = 0;
                c.live.subscribed = false;
                c.live.next = None;
                unwant_live(c);
                let mut live = c.live.session.take();
                if let Some(s) = live.as_mut().or(c.live.early.as_mut()) {
                    s.frame(len);
                }
                if let Some(early) = c.live.early.take() {
                    self.end(c, early, status, at).await;
                }
                let cause = Cause::Closed(closed_prefix(message));
                self.end_live(c, live, status, at, cause).await;
                if ends_socket {
                    let reason = closed_reason(message);
                    self.ctx.note(|s| s.last_error = Some(reason));
                    // `refused_auth` (no AUTH before v0.5) and every other `CLOSED` end the socket, and with it the
                    // recovery on it: its gap stays for the next connection.
                    if let Some(gap) = c.gap.take() {
                        self.end(c, gap, Status::Interrupted, at).await;
                    }
                    self.close_socket(c).await;
                    return Some(After::Failure);
                }
                // The host pause; after it the subscription and the recovery of the gap
                // (docs/spec/collect.md#backoff, rule 3).
                self.refused(c, &answer).await;
                self.hold_for_pause(c);
                None
            }
            // Only the `CLOSED` of the recovery that runs answers a request: a repeated one, or one of an earlier
            // recovery (the answer to its `CLOSE`), refuses nothing.
            _ if sub == c.gap_sub => {
                if let Some(mut s) = c.gap.take() {
                    s.frame(len);
                    self.end(c, s, status, at).await;
                    if status == Status::Refused {
                        self.refused(c, &answer).await;
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// The 1% rule ended the session of `sub`: it ends `violation`, the others on the socket `interrupted`.
    async fn violation(&mut self, c: &mut Conn, sub: &str, at: i64) -> After {
        settle(c);
        self.ctx.note(|s| s.last_error = Some(CheckReason::Invalid));
        let (live, early, gap) = (c.live.session.take(), c.live.early.take(), c.gap.take());
        let status_of = |violating: bool| {
            if violating {
                Status::Violation
            } else {
                Status::Interrupted
            }
        };
        let live_violates = sub == c.live.sub && live.is_some();
        if let Some(s) = early {
            self.end(c, s, status_of(sub == c.live.sub && !live_violates), at)
                .await;
        }
        if let Some(s) = gap {
            self.end(c, s, status_of(sub == c.gap_sub), at).await;
        }
        if let Some(s) = live {
            let status = status_of(live_violates);
            self.end_live(c, Some(s), status, at, Cause::Violation)
                .await;
        }
        self.close_socket(c).await;
        After::Violation
    }

    /// The socket ends by `cause`: every session on it ends `interrupted` at `at`; at a message limit, each holds the
    /// gap, and the live request gets a row even when its session had not started. A session that held the gap of a
    /// dropped message keeps it at any cause.
    async fn close(&mut self, c: &mut Conn, at: i64, cause: Cause) -> After {
        settle(c);
        if let Some(reason) = cause.reason() {
            self.ctx.note(|s| s.last_error = Some(reason));
        }
        let message_limit = cause == Cause::MessageLimit;
        for mut s in [c.live.early.take(), c.gap.take()].into_iter().flatten() {
            s.message_limit |= message_limit;
            self.end(c, s, Status::Interrupted, at).await;
        }
        let live = c.live.session.take();
        if live.is_some() || message_limit {
            self.end_live(c, live, Status::Interrupted, at, cause).await;
        }
        self.close_socket(c).await;
        After::Failure
    }

    /// The probe flagged the relay `broad filters refused`: a live subscription there receives nothing, so it would
    /// claim coverage it does not have (docs/spec/collect.md#class). Every session on the socket ends `interrupted`
    /// now, and the socket closes.
    async fn broad_refused(&mut self, c: &mut Conn) -> After {
        let at = self.ctx.shared.clock.unix_ms();
        self.close(c, at, Cause::BroadFiltersRefused).await;
        After::Flagged
    }

    /// Two missed pongs, or a send that failed (which marks the socket broken): the relay was last there at its last
    /// frame.
    async fn lost(&mut self, c: &mut Conn) -> After {
        let at = c.last_frame_ms;
        let cause = if c.broken {
            Cause::SendFailed
        } else {
            Cause::MissedPongs
        };
        self.close(c, at, cause).await
    }

    /// `stop`: every session on the socket ends at the last instant read (now, or where reading stopped), then a short
    /// goodbye to the relay. The live session ends `ok` at `Stop::Clean` and `interrupted` at `Stop::Removed`; the
    /// others end `interrupted`.
    async fn goodbye(&mut self, c: &mut Conn) -> After {
        settle(c);
        let at = self.read_until(c);
        for s in [c.live.early.take(), c.gap.take()].into_iter().flatten() {
            self.end(c, s, Status::Interrupted, at).await;
        }
        if let Some(live) = c.live.session.take() {
            let status = match *self.stopped.borrow() {
                Some(Stop::Clean) => Status::Ok,
                Some(Stop::Removed) | None => Status::Interrupted,
            };
            if status == Status::Interrupted {
                self.log_interrupted(live.id, Cause::Stop);
            }
            self.end(c, live, status, at).await;
        }
        let goodbye = async {
            let _ = close_live_sub(c).await;
            let _ = c.socket.ws.close(None).await;
        };
        let _ = tokio::time::timeout(GOODBYE_WAIT, goodbye).await;
        After::Stopped
    }

    /// The live session ends by `cause`; a live request that ended before its session started gets a row that covers
    /// nothing.
    async fn end_live(
        &mut self,
        c: &mut Conn,
        live: Option<Running>,
        status: Status,
        at: i64,
        cause: Cause,
    ) {
        let mut s = match live {
            Some(s) => {
                // The coverage that a recovery asks for later: from the older start while no recovery got it.
                self.gap_from_ms = self.gap_from_ms.or(Some(at));
                // A recovery that runs asked up to its request: the first end after it starts the gap it leaves.
                if let Some(gap) = &c.gap {
                    c.gap_unread = c.gap_unread.or(Some(at.max(gap.started_ms)));
                }
                s
            }
            None => {
                let window = Window { t_from: 0, t_to: 0 };
                let filter = c.live.filter.clone();
                self.open(c, Method::Live, filter, None, at, window).await
            }
        };
        s.message_limit |= cause == Cause::MessageLimit;
        // A live session that another session's violation ended (the recovery, the early `req`) ends no run of
        // violations: the relay gets the next, longer wait.
        if status != Status::Violation && cause != Cause::Violation {
            self.violations = 0;
        }
        if status == Status::Interrupted {
            self.log_interrupted(s.id, cause);
        }
        self.end(c, s, status, at).await;
    }

    /// The one line of a live session that ends `interrupted`. The relay is its id: its URL is relay bytes, which
    /// never enter a log (docs/spec/code.md#logs).
    fn log_interrupted(&self, session: SessionId, cause: Cause) {
        tracing::warn!(
            relay = self.ctx.relay.0,
            session = session.0,
            cause = %cause,
            "live session interrupted"
        );
    }

    /// The socket closes; its place in the per-address table returns when it drops. A broken socket gets no close
    /// frame: it drops at once.
    async fn close_socket(&self, c: &mut Conn) {
        if !c.broken {
            let _ = tokio::time::timeout(GOODBYE_WAIT, c.socket.ws.close(None)).await;
        }
        tracing::debug!(relay = self.ctx.relay.0, "socket closed");
    }
}

/// Reading stops at `now`, when it ran.
fn stop_reading(c: &mut Conn, now: Duration, now_ms: i64) {
    if c.pauses.stop(now, now_ms) {
        c.ping.paused = true;
    }
}

/// The frame that waits holds its bytes of the message pool, and `Limit` reads on.
fn pooled(c: &mut Conn, permit: Permit) {
    c.pooled.push(permit);
    c.socket.ws.get_mut().grant();
}

/// The live `REQ` that waits for its slot is wanted no more; the wait goes with it when no recovery waits on it.
fn unwant_live(c: &mut Conn) {
    if c.want_live.take().is_some() && !c.want_gap {
        c.slot = None;
    }
}

/// The session of `sub` that runs now; none is opened.
fn running<'c>(c: &'c mut Conn, sub: &str) -> Option<&'c mut Running> {
    match sub {
        _ if c.live.owns(sub) => c
            .live
            .session
            .as_mut()
            .or(c.live.early.as_mut())
            .or(c.live.next.as_mut()),
        _ if sub == c.gap_sub => c.gap.as_mut(),
        _ => None,
    }
}

/// The socket ends: the bytes of dropped messages that no mark counted (a message whose end never came) count in the
/// session of the message that ran, else in the live session, as a message that is no NIP-01.
fn settle(c: &mut Conn) {
    let left = c.socket.ws.get_ref().unmarked();
    let sub = c.dropping.take().unwrap_or_else(|| c.live.sub.clone());
    if let Some(s) = running(c, &sub) {
        s.bytes = s.bytes.saturating_add(left);
    }
}

impl<R> Ctx<R> {
    /// A session that runs and counts, with no row of its own yet.
    fn running(
        &self,
        id: SessionId,
        method: Method,
        filter: Filter,
        start: Option<&'static str>,
        at: i64,
        window: Window,
    ) -> Running {
        let span = tracing::info_span!(
            "session",
            id = id.0,
            relay = self.relay.0,
            method = method_name(method)
        );
        Running {
            id,
            // AUTH comes at v0.5: every session reads anonymously.
            access: Access::Anon,
            method,
            filter,
            kinds: (method == Method::Live).then(|| Arc::clone(&self.kinds)),
            start,
            message_limit: false,
            saturated: Vec::new(),
            started_ms: at,
            window,
            found: 0,
            bytes: 0,
            messages: 0,
            pages: 0,
            received: 0,
            invalid: 0,
            remote_ids: 0,
            rejected: BTreeMap::new(),
            sent: None,
            span,
        }
    }

    /// A session `id` and its open row.
    async fn open(
        &self,
        id: SessionId,
        method: Method,
        filter: Filter,
        start: Option<&'static str>,
        at: i64,
        window: Window,
    ) -> Running {
        let s = self.running(id, method, filter, start, at, window);
        self.report(self.open_row(&s)).await;
        s
    }

    /// The open row of `s`.
    fn open_row(&self, s: &Running) -> Report {
        s.span.in_scope(|| tracing::debug!("session open"));
        Report::SessionOpen(SessionOpen {
            session: s.id,
            relay: self.relay,
            access: s.access,
            method: s.method,
            filter: s.filter_json(),
            started_ms: s.started_ms,
        })
    }

    async fn end(&self, s: Running, status: Status, at: i64) {
        self.report(self.ended(s, status, at, None)).await;
    }

    /// The final row of `s`, with the gap start `gap_from_ms` (`SessionEnd::gap_from_ms`).
    fn ended(
        &self,
        s: Running,
        status: Status,
        at: i64,
        gap_from_ms: Option<Option<i64>>,
    ) -> Report {
        s.span.in_scope(|| {
            tracing::debug!(
                status = status.as_str(),
                found = s.found,
                messages = s.messages,
                "session end"
            );
        });
        let filter = s.filter_json();
        Report::SessionEnd(SessionEnd {
            session: s.id,
            relay: self.relay,
            access: s.access,
            method: s.method,
            filter,
            window: s.window,
            started_ms: s.started_ms,
            // A session that got no frame ends at its start when the socket ends at an earlier last frame: it ran
            // for no time, never backwards.
            ended_ms: at.max(s.started_ms),
            found: s.found,
            // `missing` and `unserved` are counts of the body fetch of the wanted ids, which collect closes.
            missing: 0,
            remote_ids: s.remote_ids,
            bytes: s.bytes,
            messages: s.messages,
            pages: s.pages,
            rejected: s.rejected,
            unserved: Vec::new(),
            status,
            gap_from_ms,
        })
    }

    async fn report(&self, r: Report) {
        // A closed sink means collect stops: the read loops see it and end.
        let _ = self.sink.send(r).await;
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

    /// The wait for the slot of one request to the relay under the ceiling of its host (`Table::request`). It holds
    /// nothing while it waits: a wait that drops counts no request.
    fn slot(&self) -> SlotWait {
        let (table, url) = (self.shared.table.clone(), self.url.clone());
        Box::pin(async move { table.request(&url).await })
    }

    /// The rest of the refusal pause of the host, zero when none runs.
    fn pause_left(&self) -> Duration {
        let Some(pause) = self.shared.table.paused(&self.url) else {
            return Duration::ZERO;
        };
        let left = pause.until_ms.saturating_sub(self.shared.clock.unix_ms());
        Duration::from_millis(u64::try_from(left).unwrap_or(0))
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
    /// its reason, one more in the run of failed ones.
    fn dialled(&self, failed: Option<CheckReason>) {
        let at = self.shared.clock.unix_ms();
        self.note(|s| {
            s.outcome_at_ms = Some(at);
            match failed {
                None => {
                    s.outcome = Some(Outcome::Answered);
                    s.failed_run = 0;
                }
                Some(reason) => {
                    s.outcome = Some(Outcome::Failed(reason));
                    s.last_error = Some(reason);
                    s.failed_run = s.failed_run.saturating_add(1);
                }
            }
        });
    }

    /// A permit of `kind` for a message of `len` bytes, when the pool has room. `None`: the message is larger than
    /// the whole pool, so it can never be held.
    async fn permit(&self, kind: PoolKind, len: usize) -> Option<Permit> {
        let bytes = u64::try_from(len).unwrap_or(u64::MAX);
        std::future::poll_fn(|cx| self.pool.poll_take(kind, bytes, cx)).await
    }
}

/// The status of a session that the relay ended with `CLOSED`, by the machine-readable prefix of NIP-01.
fn closed_status(message: &str) -> Status {
    if Refusal::from_closed(message).is_some() {
        Status::Refused
    } else if message.starts_with("auth-required:") || message.starts_with("restricted:") {
        Status::RefusedAuth
    } else {
        Status::Interrupted
    }
}

/// The NIP-01 prefix of a `CLOSED` text when it is one of `CLOSED_PREFIXES`, else `other`.
fn closed_prefix(message: &str) -> &'static str {
    CLOSED_PREFIXES
        .into_iter()
        .find(|p| {
            message
                .strip_prefix(p)
                .is_some_and(|rest| rest.starts_with(':'))
        })
        .unwrap_or("other")
}

/// The reason of docs/spec/census.md#check-result of a `CLOSED` text: its NIP-01 prefix when the list has it, else
/// `error`, as the census stores an unknown prefix.
fn closed_reason(message: &str) -> CheckReason {
    let prefix = message.split(':').next().unwrap_or_default();
    match prefix {
        "auth-required" => CheckReason::AuthRequired,
        "payment-required" => CheckReason::PaymentRequired,
        "pow" => CheckReason::Pow,
        "restricted" => CheckReason::Restricted,
        "blocked" => CheckReason::Blocked,
        "rate-limited" => CheckReason::RateLimited,
        "invalid" => CheckReason::Invalid,
        "unsupported" => CheckReason::Unsupported,
        "duplicate" => CheckReason::Duplicate,
        "mute" => CheckReason::Mute,
        _ => CheckReason::Error,
    }
}

fn method_name(m: Method) -> &'static str {
    match m {
        Method::Live => "live",
        Method::Req => "req",
        Method::Neg => "neg",
        Method::Import => "import",
    }
}

/// The wait for the slot of one request (`Table::request`): `Err` with the pause of the host when it runs.
type SlotWait = Pin<Box<dyn Future<Output = Result<RequestSlot, Pause>> + Send>>;

/// The slot that `wait` waits for; with no wait, it never comes.
async fn slot(wait: &mut Option<SlotWait>) -> Result<RequestSlot, Pause> {
    match wait {
        Some(wait) => wait.await,
        None => std::future::pending().await,
    }
}

/// Sends one request of the actor: a `REQ`, also one that replaces a subscription, a `COUNT`, a `NEG-OPEN`, a `REQ`
/// by ids. Every request of the actor goes out here and nowhere else, and only with the slot that the ceiling of its
/// host gave for it, used up by the send (docs/spec/collect.md#req-walk, rule 6). The caller starts its silence clock
/// after the send: the wait for the slot is not silence. `Err` as `write`.
pub(super) async fn request(
    socket: &mut Socket,
    _slot: RequestSlot,
    text: String,
) -> Result<(), ()> {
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

/// `write` on the live socket: a send that fails marks the socket broken.
async fn send(c: &mut Conn, msg: Message) -> Result<(), ()> {
    let sent = write(&mut c.socket, msg).await;
    c.broken |= sent.is_err();
    sent
}

/// The live `REQ` or the recovery `REQ` of `sub`, with its slot: `request` on the live socket.
async fn req(c: &mut Conn, slot: RequestSlot, sub: &str, filter: Filter) -> Result<(), ()> {
    let text = ClientMsg::Req {
        sub: sub.to_owned(),
        filter,
    }
    .encode();
    let sent = request(&mut c.socket, slot, text).await;
    c.broken |= sent.is_err();
    sent
}

/// The subscription id `base` of the live or recovery `REQ` that `before` others of its kind preceded on the socket.
fn sub_id(base: &str, before: u32) -> String {
    if before == 0 {
        base.to_owned()
    } else {
        format!("{base}-{before}")
    }
}

/// `CLOSE` of the live subscription: the next live `REQ` gets a new id.
async fn close_live_sub(c: &mut Conn) -> Result<(), ()> {
    c.live.closed = true;
    let sub = c.live.sub.clone();
    req_close(c, &sub).await
}

async fn req_close(c: &mut Conn, sub: &str) -> Result<(), ()> {
    let text = ClientMsg::Close {
        sub: sub.to_owned(),
    }
    .encode();
    send(c, Message::text(text)).await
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

/// The milliseconds of `wait`, for a time in Unix milliseconds.
fn millis(wait: Duration) -> i64 {
    i64::try_from(wait.as_millis()).unwrap_or(i64::MAX)
}

/// Unix seconds of Unix milliseconds, rounded down.
fn unix_s(ms: i64) -> u64 {
    u64::try_from(ms.div_euclid(1000)).unwrap_or(0)
}
