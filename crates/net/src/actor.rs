//! One actor per relay (docs/spec/collect.md#live, docs/spec/collect.md#backoff, docs/spec/collect.md#verification):
//! it keeps one socket to the relay with the live subscription, admits each event, and reports each session with
//! its true start, end and status, so that no session claims coverage that it did not have.
//!
//! v0.1: live, keepalive, recovery, the failure ladder and the 1% rule. v0.2: one `Report` type for everything the
//! actor tells collect, the byte permit of each copy, `Limits`, and the history queue (`history`) with the paged REQ
//! walk and its spot checks, and the refused class: a refusal pauses the whole host, halves its request rate and never
//! moves the failure ladder; the brakes of the live reads (the token bucket, the live permit, `Handle::hold_reads`)
//! with the pause limit, the 60 s restart and the no-thrash hour, `Handle::live`, and the 24 h renewal. NIP-77 and
//! AUTH come with later issues.

mod history;

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::session::Status;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::verify::{Admitted, Reject, admit};
use bigbrotr_core::{
    Access, Class, EventId, KindPolicy, Level, Method, Received, RelayId, SessionId, Window, retry,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{self, Message, error::CapacityError};
use tracing::Span;

use crate::addr::{Clock, Kind, Table};
use crate::dial::{self, DialError, Guard, Resolve, Socket};
use crate::limit::Mark;
use crate::live::{Bucket, Pauses};
use crate::msg::{ClientMsg, Filter, RelayMsg};
use crate::refused::{self, Answer};
use crate::walk::Gap;
use history::{Check, History, Work};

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

/// The subscription ids of the actor: digits, letters and `-` only (`ClientMsg`).
const LIVE: &str = "live";
const GAP: &str = "gap";

/// v0.1 keeps every kind at `full`: the kind levels come with v0.2 (docs/spec/config.md#kinds), so no session skips a
/// kind and no filter names skipped kinds.
static POLICY: LazyLock<KindPolicy> = LazyLock::new(|| KindPolicy::all(Level::Full));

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

/// What the actors of one process share.
pub struct Shared<R> {
    pub guard: Guard,
    pub resolver: Arc<R>,
    pub table: Table,
    pub clock: Arc<dyn Clock>,
    pub ids: Arc<dyn Ids>,
    pub limits: Limits,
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

/// The wishes of collect that the live part reads before each read.
#[derive(Clone, Copy, Debug, Default)]
struct Control {
    /// The cold quota of the relay is full: its live socket is not read.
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
    task: JoinHandle<()>,
}

impl Handle {
    /// A history window from the scheduler, for session `session`. It waits in the history queue of the actor:
    /// one history subscription per relay, the windows and fetches in turn, at most one request in flight
    /// (docs/spec/collect.md#req-walk, rule 5). The window is read by a paged REQ walk; at each spot check step the
    /// actor sends `Report::Checkpoint` and waits for `check`. Until NIP-77 comes, every class is walked.
    pub fn history(&self, w: Window, _class: Class, session: SessionId) {
        // A send fails only when the actor ended: then nothing is asked, and no row claims anything.
        let _ = self.work.send(Work::Window { w, session });
    }

    /// The answer to the `Report::Checkpoint` of `session`: each id is asked once by id; the served ones come as
    /// `Copy`, and one served id ends the walk `inconsistent` (docs/spec/collect.md#spot-checks). No ids: nothing
    /// to test, the check passes.
    pub fn check(&self, session: SessionId, ids: Vec<EventId>) {
        let _ = self.checks.send(Check { session, ids });
    }

    /// A body fetch by id for `session`, in the same queue: at most 500 ids per filter, one filter at a time. Its
    /// copies come as `Copy` of `session`.
    pub fn fetch(&self, ids: Vec<EventId>, session: SessionId) {
        let _ = self.work.send(Work::Fetch { ids, session });
    }

    /// The relay leaves the registry, or collect stops: every open session ends at this instant, the last one read;
    /// the queued history work is dropped unasked. The live session ends `ok` at `Stop::Clean`, every other session
    /// `interrupted`.
    pub fn stop(&self, why: Stop) {
        self.stop.send_replace(Some(why));
    }

    /// The cold quota of the relay is full (`true`) or has room again: while it is full the live socket is not read,
    /// and the pause limit counts that time like any other brake (docs/spec/flow.md#epoch).
    pub fn hold_reads(&self, hold: bool) {
        self.control.send_modify(|c| c.hold = hold);
    }

    /// The live subscription closes or opens again: the governor states `sole_closed` and `closed`
    /// (docs/spec/flow.md#governor). The no-thrash hour of the actor closes it too; it opens when neither holds it.
    pub fn live(&self, sub: LiveSub) {
        self.control
            .send_modify(|c| c.closed = sub == LiveSub::Close);
    }

    /// Ends when the actor ends: after `stop`, or when the sink is closed.
    pub async fn join(self) {
        // An actor never panics on relay bytes, and a release build aborts on panic.
        let _ = self.task.await;
    }
}

/// Starts the actor of `relay`. `gap_from_ms`: the end of the live coverage of the relay before this actor (W after a
/// restart); its first live subscription asks the gap from there (docs/spec/collect.md#live, "Recovery after a gap").
/// `pool`: the byte permits of the process; each message read takes one before it is parsed.
pub fn spawn<R: Resolve + Send + Sync + 'static>(
    relay: RelayId,
    url: RelayUrl,
    gap_from_ms: Option<i64>,
    shared: Shared<R>,
    pool: Pool,
    sink: Sink,
) -> Handle {
    let (stop, stopped) = watch::channel(None);
    let (control, controls) = watch::channel(Control::default());
    let (work, queue) = mpsc::unbounded_channel();
    let (checks, answers) = mpsc::unbounded_channel();
    let ctx = Ctx {
        relay,
        url,
        shared,
        pool,
        sink,
    };
    let history = History::new(ctx.clone(), queue, answers, stopped.clone());
    let bucket = Bucket::new(
        ctx.shared.limits.live_per_s,
        ctx.shared.limits.burst,
        ctx.shared.clock.now(),
    );
    let actor = Actor {
        ctx,
        stopped,
        control: controls,
        bucket,
        passes: VecDeque::new(),
        quiet_until: None,
        gap_from_ms,
        live_ended_ms: None,
        failures: 0,
        first_failure: None,
        violations: 0,
        live_drops: VecDeque::new(),
    };
    let task = tokio::spawn(async move {
        tokio::join!(actor.run(), history.run());
    });
    Handle {
        stop,
        control,
        work,
        checks,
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
}

impl<R> Clone for Ctx<R> {
    fn clone(&self) -> Self {
        Self {
            relay: self.relay,
            url: self.url.clone(),
            shared: self.shared.clone(),
            pool: self.pool.clone(),
            sink: self.sink.clone(),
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
    /// The end of the last live session: a live session that ends after a recovery `REQ` went out is a new gap,
    /// which that recovery does not ask.
    live_ended_ms: Option<i64>,
    /// The failures of the current run, and the clock time of its first (docs/spec/collect.md#backoff).
    failures: u32,
    first_failure: Option<Duration>,
    /// Violations in a row.
    violations: u32,
    /// The clock times of the live sessions that messages above the limit ended, in the last `LIVE_DROPS_SPAN`.
    live_drops: VecDeque<Duration>,
}

/// What woke the read loop: a frame, or the permit of the message that waits.
enum Next {
    Frame(Option<Result<Message, tungstenite::Error>>),
    Permit(Option<Permit>),
}

/// How a socket ended.
enum After {
    Stopped,
    Failure,
    Violation,
    /// The relay refused the connection: the host pause, and no step on the failure ladder.
    Refused,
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

impl std::fmt::Display for Cause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Cause::CloseFrame => "close_frame",
            Cause::ReadError => "read_error",
            Cause::MessageLimit => "message_limit",
            Cause::MissedPongs => "missed_pongs",
            Cause::SendFailed => "send_failed",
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
    rejected: BTreeMap<String, u32>,
    span: Span,
}

impl Running {
    /// The `filter` column: the members of the filter asked, then the notes.
    fn filter_json(&self) -> String {
        let mut members = vec![self.filter.members()];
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
    fn admit(&mut self, r: &Received, limits: &Limits) -> Result<Option<Admitted>, ()> {
        self.received += 1;
        // v0.1 has no dedupe map: every copy gets the full check (docs/spec/collect.md#verification).
        match admit(r, &POLICY, limits.max_event_size, |_| None) {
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
    /// A refused `NOTICE` answered the `REQ` that waits: a further `NOTICE` refuses it no more, so a flood of them
    /// gives one pause and one report.
    refused: bool,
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
    /// As `Live::refused`, for the recovery `REQ`.
    gap_refused: bool,
    ping: Keepalive,
    /// The clock time of the next live subscription, while a pause of the host keeps it from going out.
    resubscribe_at: Option<Duration>,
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
            let after = self.connect().await;
            let wait = match after {
                After::Stopped => return,
                After::Failure => self.failure(),
                After::Violation => {
                    self.violations = self.violations.saturating_add(1);
                    retry::violation(self.violations, spread())
                }
                After::Refused => self.ctx.pause_left(),
            };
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
        self.ctx.shared.table.on_success(&self.ctx.url);
    }

    async fn connect(&mut self) -> After {
        let s = &self.ctx.shared;
        let dialled = tokio::select! {
            d = dial::dial(&self.ctx.url, &s.guard, s.resolver.as_ref(), &s.table, Kind::Live, s.limits.message_max) => d,
            () = stop_signal(&mut self.stopped) => return After::Stopped,
        };
        match dialled {
            // The family, the phases and the outcomes of the dial are for the `open` row of `checks`, which collect
            // writes from v0.3 (docs/spec/census.md#checks).
            Ok(open) => self.read(open.socket).await,
            Err(e) => {
                if self.ctx.refused_dial(&e).await {
                    return After::Refused;
                }
                // A `revisit` (no live place on the address) is no failure for health, which v0.1 does not write; the
                // ladder only paces the next attempt.
                tracing::debug!(relay = self.ctx.relay.0, reason = %e, "dial failed");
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
                refused: false,
            },
            gap: None,
            gap_refused: false,
            ping: Keepalive {
                next: now + PING_EVERY,
                waiting: false,
                missed: 0,
                paused: false,
            },
            resubscribe_at: None,
            last_frame_ms: self.ctx.shared.clock.unix_ms(),
            broken: false,
            dropping: None,
            pauses: Pauses::new(now),
            pending: None,
            renew_at: None,
            bucket_brakes: false,
        };
        let after = self.read_on(&mut c).await;
        // The span that runs when the socket ends counts too.
        let now = self.ctx.shared.clock.now();
        if let Some(span) = c.pauses.resume(now) {
            self.count_pause(span);
        }
        after
    }

    async fn read_on(&mut self, c: &mut Conn) -> After {
        loop {
            if self.ctx.sink.is_closed() {
                return After::Stopped;
            }
            if self.tick(c).await.is_err() {
                return self.lost(c).await;
            }
            let now = self.ctx.shared.clock.now();
            let reading = c.pauses.stopped_ms().is_none();
            let wake = self.wake(c, now);
            let waiting = c.pending.as_ref().map(|(text, _)| text.len());
            let next = tokio::select! {
                f = c.socket.ws.next(), if reading => Next::Frame(f),
                p = self.ctx.permit(PoolKind::Live, waiting.unwrap_or(0)), if waiting.is_some() => Next::Permit(p),
                () = self.ctx.shared.clock.sleep(wake.saturating_sub(now)) => continue,
                changed = self.control.changed() => match changed {
                    Ok(()) => continue,
                    // The handle dropped.
                    Err(_) => return self.goodbye(c).await,
                },
                () = stop_signal(&mut self.stopped) => return self.goodbye(c).await,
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
                    if let Some(after) = self.message(c, &text, permit, at).await {
                        return after;
                    }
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
                c.pending = Some((text, at));
                continue;
            };
            if let Some(after) = self.message(c, &text, permit, at).await {
                return after;
            }
        }
    }

    /// What the clock and the brakes decide before the next read: the pause limit, whether the socket is read, the
    /// live subscription (closed, opened, restarted after a pause, renewed), and the keepalive. `Err` when the second
    /// pong in a row is missing or a send fails.
    async fn tick(&mut self, c: &mut Conn) -> Result<(), ()> {
        let now = self.ctx.shared.clock.now();
        let now_ms = self.ctx.shared.clock.unix_ms();
        if let Some(first_ms) = c.pauses.passed(now) {
            self.pause_passed(c, now, first_ms).await;
        }
        let hold = self.control.borrow().hold;
        c.bucket_brakes = self.bucket.wait(now).is_some();
        if c.pending.is_none() && !hold && !c.bucket_brakes {
            if let Some(span) = c.pauses.resume(now) {
                self.count_pause(span);
            }
        } else {
            stop_reading(c, now, now_ms);
        }
        self.live_state(c, now).await?;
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

    /// The next clock time at which `tick` has something to do; a frame, a permit or a wish of collect wakes the
    /// actor earlier.
    fn wake(&mut self, c: &Conn, now: Duration) -> Duration {
        let times = [
            c.resubscribe_at,
            self.quiet_until.filter(|_| !c.live.subscribed),
            c.renew_at,
            self.restart_at(c),
            c.pauses.over_at(now),
            self.bucket.wait(now),
        ];
        // A time that is due and still waits on another condition has the wake of that condition.
        times
            .into_iter()
            .flatten()
            .filter(|&t| t > now)
            .fold(c.ping.next, Duration::min)
    }

    /// The live subscription as collect and the no-thrash hour want it: `CLOSE` when one of them closes it, a new
    /// subscription when neither does; the 60 s restart after a pause; the 24 h renewal.
    async fn live_state(&mut self, c: &mut Conn, now: Duration) -> Result<(), ()> {
        let quiet = self.quiet_until.is_some_and(|q| now < q);
        let want = !quiet && !self.control.borrow().closed;
        if c.live.subscribed && !want {
            return self.close_live(c).await;
        }
        if !c.live.subscribed {
            if want && c.resubscribe_at.is_none_or(|r| r <= now) {
                self.subscribe_after_pause(c).await?;
            }
            return Ok(());
        }
        if self.restart_at(c).is_some_and(|r| r <= now) {
            return self.restart(c).await;
        }
        if c.live.session.is_some() && c.renew_at.is_some_and(|r| r <= now) {
            return self.renew(c, now).await;
        }
        Ok(())
    }

    /// The instant of the 60 s restart: 60 s of reading without a pause, and no pause of the host, since the restart
    /// asks the gap (docs/spec/collect.md#backoff, rule 2). `None` while reading is stopped or no restart waits.
    fn restart_at(&self, c: &Conn) -> Option<Duration> {
        let waits = c.live.next.is_some() && c.live.session.is_none() && c.live.unanswered == 0;
        if !waits {
            return None;
        }
        let pause_end = self.ctx.shared.clock.now() + self.ctx.pause_left();
        c.pauses.may_start().map(|t| t.max(pause_end))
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
            let at = first_ms.max(live.started_ms);
            let id = self.ctx.shared.ids.next().await;
            let window = Window { t_from: 0, t_to: 0 };
            c.live.next = Some(
                self.ctx
                    .running(id, Method::Live, c.live.filter, None, at, window),
            );
            // The subscription was answered: only the 60 s restart starts the next session, also on a relay that
            // never sends `EOSE` (no first event after 30 s starts one).
            c.live.unanswered = 0;
            c.renew_at = None;
            self.end_live(
                Some(live),
                c.live.filter,
                Status::Interrupted,
                at,
                Cause::PauseLimit,
            )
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
    async fn restart(&mut self, c: &mut Conn) -> Result<(), ()> {
        let Some(next) = c.live.next.take() else {
            return Ok(());
        };
        let at = self.ctx.shared.clock.unix_ms();
        let window = Window { t_from: 0, t_to: 0 };
        let live = self
            .ctx
            .open(
                next.id,
                Method::Live,
                c.live.filter,
                Some("resume"),
                at,
                window,
            )
            .await;
        c.live.session = Some(live);
        c.renew_at = Some(self.ctx.shared.clock.now() + RENEW);
        self.recover(c).await
    }

    /// The 24 h renewal: the live session ends `ok` at the last instant read, and a new subscription on the same
    /// socket follows with its recovery. A pause of the host moves it to the end of the pause: the session reads on.
    async fn renew(&mut self, c: &mut Conn, now: Duration) -> Result<(), ()> {
        let left = self.ctx.pause_left();
        if !left.is_zero() {
            c.renew_at = Some(now + left);
            return Ok(());
        }
        let at = self.read_until(c);
        let live = c.live.session.take();
        let id = self.ctx.shared.ids.next().await;
        let window = Window { t_from: 0, t_to: 0 };
        c.live.next = Some(
            self.ctx
                .running(id, Method::Live, c.live.filter, None, at, window),
        );
        c.renew_at = None;
        self.end_live(live, c.live.filter, Status::Ok, at, Cause::Stop)
            .await;
        req_close(c, LIVE).await?;
        // A relay that ignored `limit:0` got a filter from a time: the new one is from now.
        let filter = Filter {
            since: c.live.filter.since.map(|_| unix_s(at)),
            ..c.live.filter
        };
        self.subscribe(c, filter).await
    }

    /// `CLOSE` for the live subscription: its session ends `interrupted` at the last instant read; the socket stays.
    async fn close_live(&mut self, c: &mut Conn) -> Result<(), ()> {
        let at = self.read_until(c);
        if let Some(early) = c.live.early.take() {
            self.ctx.end(early, Status::Interrupted, at).await;
        }
        let live = c.live.session.take();
        if live.is_some() {
            self.end_live(
                live,
                c.live.filter,
                Status::Interrupted,
                at,
                Cause::LiveClosed,
            )
            .await;
        }
        c.live.next = None;
        c.live.unanswered = 0;
        c.live.subscribed = false;
        c.renew_at = None;
        req_close(c, LIVE).await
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
    }

    /// `subscribe`, unless a pause of the host runs: then at its end. During a pause no new request goes to the host,
    /// also when the pause began while the socket opened (docs/spec/collect.md#backoff, rule 2).
    async fn subscribe_after_pause(&mut self, c: &mut Conn) -> Result<(), ()> {
        let left = self.ctx.pause_left();
        if left.is_zero() {
            c.resubscribe_at = None;
            let filter = Filter {
                limit: Some(0),
                ..Filter::default()
            };
            self.subscribe(c, filter).await
        } else {
            c.resubscribe_at = Some(self.ctx.shared.clock.now() + left);
            Ok(())
        }
    }

    /// The live `REQ` of `filter`: a new request, which waits for its answer.
    async fn ask_live(&mut self, c: &mut Conn, filter: Filter) -> Result<(), ()> {
        req(c, LIVE, filter).await?;
        c.live.unanswered = 1;
        c.live.asked_at = self.ctx.shared.clock.now();
        c.live.filter = filter;
        c.live.refused = false;
        c.live.subscribed = true;
        Ok(())
    }

    /// The live `REQ` of `filter`, and the recovery of a gap not yet asked (docs/spec/collect.md#live).
    async fn subscribe(&mut self, c: &mut Conn, filter: Filter) -> Result<(), ()> {
        self.ask_live(c, filter).await?;
        self.recover(c).await
    }

    /// The recovery `REQ` of the relay's oldest gap that no recovery answered, when there is one: the one path of
    /// every recovery, whatever ended the live session (docs/spec/collect.md#live, "Recovery after a gap").
    async fn recover(&mut self, c: &mut Conn) -> Result<(), ()> {
        let Some(from_ms) = self.gap_from_ms else {
            return Ok(());
        };
        let now_ms = self.ctx.shared.clock.unix_ms();
        let until = unix_s(now_ms);
        let filter = Filter {
            since: Some(unix_s(from_ms).saturating_sub(RECOVERY_MARGIN_S)),
            until: Some(until),
            limit: None,
        };
        if let Some(old) = c.gap.take() {
            self.ctx.end(old, Status::Interrupted, now_ms).await;
        }
        req(c, GAP, filter).await?;
        c.gap_refused = false;
        // `until` is in the filter: the window asked ends after it.
        let to = until.saturating_add(1);
        let window = Window {
            t_from: to,
            t_to: to,
        };
        c.gap = Some(self.open(Method::Req, filter, None, now_ms, window).await);
        Ok(())
    }

    /// A copy to collect. A full channel stops the reads like a brake: the time the copy waits is unread time.
    async fn copy(&mut self, c: &mut Conn, report: Report) {
        match self.ctx.sink.try_send(report) {
            Ok(()) | Err(TrySendError::Closed(_)) => {}
            Err(TrySendError::Full(report)) => {
                let now = self.ctx.shared.clock.now();
                stop_reading(c, now, self.ctx.shared.clock.unix_ms());
                self.ctx.report(report).await;
            }
        }
    }

    /// A text frame and the permit of its bytes. `Some` when it ends the socket.
    async fn message(
        &mut self,
        c: &mut Conn,
        text: &Bytes,
        permit: Permit,
        at: i64,
    ) -> Option<After> {
        let Ok(msg) = RelayMsg::parse(text) else {
            // Not NIP-01: counted on the live session and dropped.
            if let Some(s) = c.live.session.as_mut() {
                s.frame(text.len());
            }
            return None;
        };
        match msg {
            RelayMsg::Event { sub, event } => {
                self.bucket.take(self.ctx.shared.clock.now());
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
                if self.ctx.refused(&answer).await {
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
        };
        let admitted = s.admit(&r, &self.ctx.shared.limits);
        if matches!(admitted, Ok(Some(_))) {
            s.found += 1;
        }
        // A session that the keepalive ends, ends at its last frame: never before a copy of it.
        c.last_frame_ms = recv_ms;
        match admitted {
            Ok(Some(copy)) => {
                self.copy(c, Report::Copy { copy, permit }).await;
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
            LIVE if c.live.session.is_some() => c.live.session.as_mut(),
            LIVE if c.live.unanswered > 0 => {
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
                        let early = self
                            .open(Method::Req, c.live.filter, None, at, window)
                            .await;
                        c.live.early = Some(early);
                    }
                    c.live.early.as_mut()
                }
            }
            // The 60 s restart after a pause.
            LIVE => c.live.next.as_mut(),
            GAP => c.gap.as_mut(),
            _ => None,
        }
    }

    /// A mark of a text message above the message limit, which `limit::Limit` reads and drops unheld
    /// (docs/spec/config.md#event-size). At its `Head` the session of its subscription counts the message and its bytes
    /// so far and holds the message-limit gap, and the socket stays. A live session ends at the message, and the next
    /// one starts at once on the same subscription: the live coverage misses this message only, which the gap names,
    /// so no recovery asks for it again; past `LIVE_DROPS` in `LIVE_DROPS_SPAN` the running live session holds the gap
    /// and reads on, as the recovery `req` does, so the socket stays and the session rows stay bounded. A message that
    /// is no `EVENT` (a `CLOSED`, an `EOSE`) cannot be read, so the socket ends, every session with the gap. At its
    /// `Tail` the rest of its bytes count in the session of its subscription that runs then.
    async fn dropped(&mut self, c: &mut Conn, mark: Mark, at: i64) -> Option<After> {
        let (head, bytes) = match mark {
            Mark::Head { head, bytes } => (head, bytes),
            Mark::Tail { bytes } => {
                let sub = c.dropping.take()?;
                let s = running(c, &sub)?;
                s.bytes = s.bytes.saturating_add(bytes);
                return None;
            }
        };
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
        let live = sub == LIVE && c.live.session.is_some();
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
        self.ctx.end(live, Status::Interrupted, at).await;
        let window = Window { t_from: 0, t_to: 0 };
        let next = self
            .open(Method::Live, c.live.filter, Some("resume"), at, window)
            .await;
        c.live.session = Some(next);
        None
    }

    /// An `EOSE`. `Some` when the request it makes fails, which ends the socket.
    async fn eose(&mut self, c: &mut Conn, sub: &str, len: usize, at: i64) -> Option<After> {
        match sub {
            LIVE if c.live.unanswered > 0 => {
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
                    // The relay ignored `limit:0`: the subscription is replaced with one from now.
                    let left = self.ctx.pause_left();
                    if !left.is_zero() {
                        // That is a new request, and a pause of the host runs (docs/spec/collect.md#backoff, rules 2
                        // and 3): the request ends `refused` here, its subscription closes, and the actor subscribes
                        // again after the pause.
                        if let Some(early) = c.live.early.take() {
                            self.ctx.end(early, Status::Refused, at).await;
                        }
                        c.resubscribe_at = Some(self.ctx.shared.clock.now() + left);
                        c.live.subscribed = false;
                        if req_close(c, LIVE).await.is_err() {
                            return Some(self.lost(c).await);
                        }
                        return None;
                    }
                    let filter = Filter {
                        since: Some(unix_s(at)),
                        ..c.live.filter
                    };
                    if self.ask_live(c, filter).await.is_err() {
                        return Some(self.lost(c).await);
                    }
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
            // Only the `EOSE` of the recovery that runs is a successful request: a repeated one resets nothing.
            GAP => {
                if let Some(mut s) = c.gap.take() {
                    self.success();
                    s.page(len);
                    // The recovery asked up to its request time: a live session that ended at or after it left a
                    // gap of its own, from its end.
                    self.gap_from_ms = self.live_ended_ms.filter(|&end| end >= s.started_ms);
                    self.ctx.end(s, Status::Interrupted, at).await;
                    if req_close(c, GAP).await.is_err() {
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
            self.ctx.end(early, Status::Interrupted, at).await;
        }
        let window = Window { t_from: 0, t_to: 0 };
        let filter = c.live.filter;
        let live = match c.live.next.take() {
            Some(next) => {
                self.ctx
                    .open(next.id, Method::Live, filter, Some(how), at, window)
                    .await
            }
            None => self.open(Method::Live, filter, Some(how), at, window).await,
        };
        c.live.session = Some(live);
        c.renew_at = Some(self.ctx.shared.clock.now() + RENEW);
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
            LIVE if c.live.subscribed => {
                c.live.unanswered = 0;
                c.live.subscribed = false;
                c.live.next = None;
                let mut live = c.live.session.take();
                if let Some(s) = live.as_mut().or(c.live.early.as_mut()) {
                    s.frame(len);
                }
                if let Some(early) = c.live.early.take() {
                    self.ctx.end(early, status, at).await;
                }
                let cause = Cause::Closed(closed_prefix(message));
                self.end_live(live, c.live.filter, status, at, cause).await;
                if status != Status::Refused {
                    // `refused_auth` (no AUTH before v0.5) and every other `CLOSED` end the socket.
                    self.close_socket(c).await;
                    return Some(After::Failure);
                }
                // The host pause; after it the subscription and the recovery of the gap
                // (docs/spec/collect.md#backoff, rule 3).
                self.ctx.refused(&answer).await;
                c.resubscribe_at = Some(self.ctx.shared.clock.now() + self.ctx.pause_left());
                None
            }
            // Only the `CLOSED` of the recovery that runs answers a request: a repeated one refuses nothing.
            GAP => {
                if let Some(mut s) = c.gap.take() {
                    s.frame(len);
                    self.ctx.end(s, status, at).await;
                    if status == Status::Refused {
                        self.ctx.refused(&answer).await;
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
        let (live, early, gap) = (c.live.session.take(), c.live.early.take(), c.gap.take());
        let status_of = |violating: bool| {
            if violating {
                Status::Violation
            } else {
                Status::Interrupted
            }
        };
        let live_violates = sub == LIVE && live.is_some();
        if let Some(s) = early {
            self.ctx
                .end(s, status_of(sub == LIVE && !live_violates), at)
                .await;
        }
        if let Some(s) = gap {
            self.ctx.end(s, status_of(sub == GAP), at).await;
        }
        if let Some(s) = live {
            let status = status_of(live_violates);
            self.end_live(Some(s), c.live.filter, status, at, Cause::Violation)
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
        let message_limit = cause == Cause::MessageLimit;
        for mut s in [c.live.early.take(), c.gap.take()].into_iter().flatten() {
            s.message_limit |= message_limit;
            self.ctx.end(s, Status::Interrupted, at).await;
        }
        let live = c.live.session.take();
        if live.is_some() || message_limit {
            self.end_live(live, c.live.filter, Status::Interrupted, at, cause)
                .await;
        }
        self.close_socket(c).await;
        After::Failure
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
    /// goodbye to the relay. The
    /// live session ends `ok` at `Stop::Clean` and `interrupted` at `Stop::Removed`; the others end `interrupted`.
    async fn goodbye(&mut self, c: &mut Conn) -> After {
        settle(c);
        let at = self.read_until(c);
        for s in [c.live.early.take(), c.gap.take()].into_iter().flatten() {
            self.ctx.end(s, Status::Interrupted, at).await;
        }
        if let Some(live) = c.live.session.take() {
            let status = match *self.stopped.borrow() {
                Some(Stop::Clean) => Status::Ok,
                Some(Stop::Removed) | None => Status::Interrupted,
            };
            if status == Status::Interrupted {
                self.log_interrupted(live.id, Cause::Stop);
            }
            self.ctx.end(live, status, at).await;
        }
        let goodbye = async {
            let _ = req_close(c, LIVE).await;
            let _ = c.socket.ws.close(None).await;
        };
        let _ = tokio::time::timeout(GOODBYE_WAIT, goodbye).await;
        After::Stopped
    }

    /// The live session ends by `cause`; a live request that ended before its session started gets a row that covers
    /// nothing.
    async fn end_live(
        &mut self,
        live: Option<Running>,
        filter: Filter,
        status: Status,
        at: i64,
        cause: Cause,
    ) {
        let mut s = match live {
            Some(s) => {
                // The coverage that a recovery asks for later: from the older start while no recovery got it.
                self.gap_from_ms = self.gap_from_ms.or(Some(at));
                self.live_ended_ms = Some(at);
                s
            }
            None => {
                let window = Window { t_from: 0, t_to: 0 };
                self.open(Method::Live, filter, None, at, window).await
            }
        };
        s.message_limit |= cause == Cause::MessageLimit;
        if status != Status::Violation {
            self.violations = 0;
        }
        if status == Status::Interrupted {
            self.log_interrupted(s.id, cause);
        }
        self.ctx.end(s, status, at).await;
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

    /// A new session with the next id of the process; its open row goes to collect.
    async fn open(
        &self,
        method: Method,
        filter: Filter,
        start: Option<&'static str>,
        at: i64,
        window: Window,
    ) -> Running {
        let id = self.ctx.shared.ids.next().await;
        self.ctx.open(id, method, filter, start, at, window).await
    }
}

/// Reading stops at `now`, when it ran.
fn stop_reading(c: &mut Conn, now: Duration, now_ms: i64) {
    if c.pauses.stop(now, now_ms) {
        c.ping.paused = true;
    }
}

/// The session of `sub` that runs now; none is opened.
fn running<'c>(c: &'c mut Conn, sub: &str) -> Option<&'c mut Running> {
    match sub {
        LIVE => c
            .live
            .session
            .as_mut()
            .or(c.live.early.as_mut())
            .or(c.live.next.as_mut()),
        GAP => c.gap.as_mut(),
        _ => None,
    }
}

/// The socket ends: the bytes of dropped messages that no mark counted (a message whose end never came) count in the
/// session of the message that ran, else in the live session, as a message that is no NIP-01.
fn settle(c: &mut Conn) {
    let left = c.socket.ws.get_ref().unmarked();
    let sub = c.dropping.take();
    if let Some(s) = running(c, sub.as_deref().unwrap_or(LIVE)) {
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
            rejected: BTreeMap::new(),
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
        s.span.in_scope(|| tracing::debug!("session open"));
        self.report(Report::SessionOpen(SessionOpen {
            session: s.id,
            relay: self.relay,
            access: s.access,
            method,
            filter: s.filter_json(),
            started_ms: at,
        }))
        .await;
        s
    }

    async fn end(&self, s: Running, status: Status, at: i64) {
        s.span.in_scope(|| {
            tracing::debug!(
                status = status.as_str(),
                found = s.found,
                messages = s.messages,
                "session end"
            );
        });
        let filter = s.filter_json();
        self.report(Report::SessionEnd(SessionEnd {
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
            // `missing`, `remote_ids` and `unserved` are NIP-77 counts: no session fills them yet.
            missing: 0,
            remote_ids: 0,
            bytes: s.bytes,
            messages: s.messages,
            pages: s.pages,
            rejected: s.rejected,
            unserved: Vec::new(),
            status,
        }))
        .await;
    }

    async fn report(&self, r: Report) {
        // A closed sink means collect stops: the read loops see it and end.
        let _ = self.sink.send(r).await;
    }

    /// `answer` of the relay, when it is a refusal (docs/spec/collect.md#backoff): the pause of the host and the
    /// halved request rate (`Table::refused`), and `Report::Refused` to collect. Whether it was one. Its text is
    /// relay input: it is counted, never logged.
    async fn refused(&self, answer: &Answer<'_>) -> bool {
        let Some(refusal) = refused::classify(answer) else {
            return false;
        };
        let own = refused::own_wait_s(answer, self.shared.clock.unix_ms());
        self.shared.table.refused(&self.url, refusal, own, spread());
        self.report(Report::Refused {
            relay: self.relay,
            refusal,
            retry_after_s: own,
        })
        .await;
        true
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

    /// The rest of the refusal pause of the host, zero when none runs.
    fn pause_left(&self) -> Duration {
        let Some(pause) = self.shared.table.paused(&self.url) else {
            return Duration::ZERO;
        };
        let left = pause.until_ms.saturating_sub(self.shared.clock.unix_ms());
        Duration::from_millis(u64::try_from(left).unwrap_or(0))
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

fn method_name(m: Method) -> &'static str {
    match m {
        Method::Live => "live",
        Method::Req => "req",
        Method::Neg => "neg",
        Method::Import => "import",
    }
}

/// Awaits the send to its end, under `SEND_WAIT`, and never inside a `select!` branch that another branch can win:
/// `tokio-tungstenite` documents cancel safety for `next` only. A send that fails or runs out of time marks the
/// socket broken; the caller ends the socket.
async fn send(c: &mut Conn, msg: Message) -> Result<(), ()> {
    match tokio::time::timeout(SEND_WAIT, c.socket.ws.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => {
            c.broken = true;
            Err(())
        }
    }
}

async fn req(c: &mut Conn, sub: &str, filter: Filter) -> Result<(), ()> {
    let text = ClientMsg::Req {
        sub: sub.to_owned(),
        filter,
    }
    .encode();
    send(c, Message::text(text)).await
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
fn spread() -> i32 {
    let s = bigbrotr_core::refusal::SPREAD_PERMILLE;
    rand::random_range(-s..=s)
}

/// Unix seconds of Unix milliseconds, rounded down.
fn unix_s(ms: i64) -> u64 {
    u64::try_from(ms.div_euclid(1000)).unwrap_or(0)
}
