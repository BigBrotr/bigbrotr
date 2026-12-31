//! The live part of an actor (docs/spec/collect.md#live, docs/spec/collect.md#backoff): one socket with the live
//! subscription and its recovery, the keepalive, the brakes of the reads and the failure ladder. `subscription`
//! keeps the live subscription as collect and the clock want it; `frames` reads each message and ends the sessions
//! of the socket. With `Shared::auth`, a live `REQ` or a recovery that the relay refused for AUTH keeps the socket
//! while its one `AUTH` waits for its `OK`, and goes out once more after `OK true`; every session that opens on the
//! socket from then on reads with `access = auth` (docs/spec/collect.md#auth).

mod frames;
mod nip42;
mod subscription;

use std::collections::VecDeque;
use std::time::Duration;

use bigbrotr_core::permit::{Permit, PoolKind};
use bigbrotr_core::policy::KindList;
use bigbrotr_core::refusal::{Closed, Pause};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::retry;
use bigbrotr_core::{Access, Method};
use bytes::Bytes;
use futures_util::{FutureExt, StreamExt};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::{self, Message, error::CapacityError};

use super::status::{Counted, Rate, ReqFilter, Socket as SocketState};
use super::{
    Control, Cost, Ctx, Deliveries, FirstAnswer, Ladder, OwnFault, Report, Running, SlotWait, Stop,
    spread, stop_signal, write,
};
use crate::addr::{Kind, RequestSlot};
use crate::auth::Nip42;
use crate::dial::{DialError, Resolve, Socket};
use crate::live::{Bucket, PAUSE_LIMIT, Pauses, Stored};
use crate::msg::{ClientMsg, Filter};

/// A WebSocket ping goes out this long after the socket opened, and again after each ping.
const PING_EVERY: Duration = Duration::from_secs(60);
/// Pings in a row that got no pong before the next ping time: the socket closes.
const MISSED_PONGS: u32 = 2;
/// The longest that a live socket can be dead before its session ends, at the frame that came last.
pub const UNHEARD: Duration = PING_EVERY.saturating_mul(MISSED_PONGS + 1);
/// With no `EOSE` this long after the live `REQ`, the live session starts at the next event.
pub(super) const EOSE_WAIT: Duration = Duration::from_secs(30);
/// A `NOTICE` names no subscription, so the `EOSE` of the `REQ` before it can still come for this long (start value);
/// with none, the relay did not take the list of the live `REQ`.
const NOTICE_WAIT: Duration = Duration::from_secs(5);
/// The recovery `REQ` starts this long before the end of the live coverage: the usual clock error of relays and
/// authors (start value).
const RECOVERY_MARGIN_S: u64 = 120;
/// The recovery `REQ` asks this far past its time: a relay takes an event dated ahead of its clock, strfry by default up
/// to 900 s, and the live `REQ`, which asks no stored event, never gives one that came during the gap.
const RECOVERY_AHEAD_S: u64 = 900;
/// The live sessions that messages above the message limit may end in `LIVE_DROPS_SPAN`: past them the running live
/// session holds the gap and reads on, so a relay cannot make session rows faster than this
/// (docs/spec/config.md#event-size). The count and the span of the no-thrash rule (docs/spec/collect.md#live, rule 3),
/// start values.
const LIVE_DROPS: usize = 2;
const LIVE_DROPS_SPAN: Duration = Duration::from_secs(3_600);
/// The fixed refusals of a filter that the relay had taken, in `LATE_REFUSALS_SPAN`, after which the next connection
/// asks it again; the next one counts as a filter that the relay does not take, or a relay that takes a `REQ` only to
/// close it would get a new connection for each (docs/spec/collect.md#live-filter, start values).
const LATE_REFUSALS: usize = 2;
const LATE_REFUSALS_SPAN: Duration = Duration::from_secs(86_400);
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

/// The live part of the actor.
pub(super) struct Actor<R> {
    ctx: Ctx<R>,
    stopped: watch::Receiver<Option<Stop>>,
    control: watch::Receiver<Control>,
    /// With `Shared::live_lists`: the filter of the next live `REQ`, across sockets (`filter`).
    step: ReqFilter,
    /// The filter that the relay took last: it sent an `EOSE` or an event of it.
    taken: Option<ReqFilter>,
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
    /// The failures of the current run, and the clock time of its first (docs/spec/collect.md#backoff). `failing_for`:
    /// how long a run that an earlier process began had lasted at the start of this one.
    failures: u32,
    first_failure: Option<Duration>,
    failing_for: Duration,
    /// The clock of the host kept an `AUTH` from going out since the last try of the known kinds (`filter`).
    unsigned: bool,
    /// The Unix milliseconds before which the first dial does not go out (`actor::Ladder`).
    not_before_ms: Option<i64>,
    /// Violations in a row.
    violations: u32,
    /// The clock times of the live sessions that messages above the limit ended, in the last `LIVE_DROPS_SPAN`.
    live_drops: VecDeque<Duration>,
    /// The clock times of the fixed refusals of a filter that the relay had taken (`LATE_REFUSALS`).
    late_refusals: VecDeque<Duration>,
    /// The messages that came while no live session ran and that no other session counts (`count`): the next live
    /// session counts them, also one of a later socket.
    held: Cost,
    /// The `EVENT` messages of the live socket in the span of the live rate that runs.
    rate: Rate,
    /// What the live socket received in the bucket that runs (`Report::Delivered`).
    delivered: Deliveries,
    /// The place of this part in `bb_net_sockets{state}`, which follows `Status::socket` (`socket`).
    counted: Counted,
}

/// What woke the read loop.
enum Next {
    Frame(Option<Result<Message, tungstenite::Error>>),
    /// The live permit of the message that waits.
    Permit(Option<Permit>),
    /// The bytes of the message pool that its frame waits for.
    Pooled(Option<Permit>),
    /// The answer to the slot that a request waits for.
    Slot(Result<RequestSlot, Pause>),
    /// A timer or a wish of collect: the next turn of the loop sees what it is.
    Turn,
    /// `stop`, or the handle dropped.
    Stop,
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
    /// The relay refuses to be read by this installation: no live socket until step 1 of a probe passes.
    Shut,
    /// A fault of this installation kept the relay from being read: no failure of the relay.
    Own(OwnFault),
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
    /// The machine did not run for longer than a live session may go unread (`Actor::slept`).
    MachineSlept,
    /// The probe flagged the relay `broad filters refused` (docs/spec/collect.md#class).
    BroadFiltersRefused,
    /// A `CLOSED` of the live subscription, by its prefix (`Closed::label`).
    Closed(Closed),
    /// The 1% rule ended another session on the socket.
    Violation,
    /// `Stop::Removed`; the handle dropped too, with no line (`goodbye`).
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
            | Cause::MachineSlept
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
            Cause::MachineSlept => "machine_slept",
            Cause::BroadFiltersRefused => "broad_filters_refused",
            Cause::Closed(closed) => return write!(f, "closed:{}", closed.label()),
            Cause::Violation => "violation",
            Cause::Stop => "stop",
            Cause::PauseLimit => "pause_limit",
            Cause::LiveClosed => "live_closed",
        };
        f.write_str(name)
    }
}

/// The live subscription of one socket.
struct Live {
    /// `REQ`s of the subscription that got no `EOSE` yet.
    unanswered: u32,
    /// The clock time and the Unix milliseconds of the last `REQ` (`EOSE_WAIT`).
    asked_at: Duration,
    asked_ms: i64,
    /// The time since the last `REQ` in which the socket was not read: a brake of ours, which no silence limit counts,
    /// and after which the delay of the answer is not known.
    unread: Duration,
    /// The events of its answer before `EOSE_WAIT`.
    stored: Stored,
    /// With `Shared::evidence`: the last `REQ` has no first answer yet (`Report::Answered`).
    awaits: bool,
    filter: Filter,
    /// Which filter it is, and its list of kinds (`Actor::filter`).
    asks: ReqFilter,
    listed: Option<KindList>,
    /// An `EOSE` or an event of the last `REQ` came: the relay took its filter.
    taken: bool,
    /// The clock time of the first `NOTICE` after the last `REQ` that refused nothing.
    noticed: Option<Duration>,
    session: Option<Running>,
    /// The `req` session of the events that came before `EOSE`.
    early: Option<Running>,
    /// The next live session before its row: after the pause limit ended one (the 60 s restart), or after a renewal
    /// until the new `EOSE`. The copies read in that time are `live` copies that carry its id, and no session covers
    /// them (docs/spec/collect.md#live, rule 2); the session opens with this id, or ends before its start
    /// (`Actor::end_waiting`).
    next: Option<Running>,
    /// `next` waits for the proof that the relay answers a broad filter (`Ctx::proven`), and for no 60 s.
    unproven: bool,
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
    /// An event of `sub` at the clock time `now` comes before the first answer: no `EOSE` came, and `EOSE_WAIT` has
    /// not passed.
    fn waits_at(&self, now: Duration) -> bool {
        self.session.is_none()
            && self.unanswered > 0
            && now.saturating_sub(self.asked_at) < EOSE_WAIT
    }

    /// The last `REQ` waits for its first answer: no `EOSE`, no `CLOSED`, no event. A `NOTICE` that reads as a refusal
    /// does not end the wait: it names no request, and one about the kinds of a list can have the same words.
    fn waits(&self) -> bool {
        self.subscribed && self.unanswered > 0 && self.session.is_none() && !self.taken
    }

    /// The last `REQ` lists kinds and waits: the relay did not take the list yet.
    fn list_waits(&self) -> bool {
        self.listed.is_some() && self.waits()
    }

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
    want_live: bool,
    want_gap: bool,
    /// The wait for the slot of the next of them; dropped with the socket, so a stop while it waits counts nothing.
    slot: Option<SlotWait>,
    /// Unix milliseconds of the last frame: proof that the relay was there.
    last_frame_ms: i64,
    /// How far the wall clock was ahead of the clock that stands still in a sleep, at the last look (`Actor::slept`).
    ahead_ms: i64,
    /// A send failed or ran out of time: what the socket holds of it is unknown, so nothing more is written on it
    /// and it only drops.
    broken: bool,
    /// The subscription of the message above the limit whose `Head` mark came and whose `Tail` did not.
    dropping: Option<String>,
    /// The spans in which the socket was not read.
    pauses: Pauses,
    /// A text message read and not yet parsed, with its arrival time: it waits for its live permit. One that waits when
    /// the socket ends is dropped, and counts (`settle`).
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
    /// The token bucket held the reads at the last check of the brakes (`braked`).
    bucket_brakes: bool,
    /// The NIP-42 state of the socket: its challenge and its one `AUTH` (`crate::auth`).
    nip42: Nip42,
    /// The access of every session that opens on the socket: `auth` from the `OK true` of its `AUTH`.
    access: Access,
    /// While the `AUTH` of the socket waits for its `OK`.
    auth_wait: Option<AuthWait>,
    /// The clock of the host kept an `AUTH` from going out.
    unsigned: bool,
}

/// The `AUTH` of a socket that waits for its `OK` (`nip42::auth_due`).
#[derive(Clone, Copy)]
struct AuthWait {
    /// The clock time at which it went out.
    at: Duration,
    /// The time since then in which the socket was not read: a brake of ours, as `Live::unread`.
    unread: Duration,
    /// The prefix of the `CLOSED` that refused the live `REQ`, when the relay refused it: it goes out once more after
    /// `OK true`. A refused recovery needs no mark: its gap is still there (`Actor::gap_from_ms`).
    live: Option<Closed>,
}

impl Conn {
    /// A request of the socket waits for its answer and got no frame and no refused `NOTICE` yet: the live `REQ`
    /// before its first event or `EOSE`, or the recovery `REQ` before its first event.
    fn waits(&self) -> bool {
        let live = self.live.unanswered > 0
            && self.live.early.is_none()
            && self.live.session.is_none()
            && !self.live.refused;
        live || (!self.gap_refused && self.gap.as_ref().is_some_and(|g| g.cost.messages == 0))
    }
}

impl<R: Resolve + Send + Sync + 'static> Actor<R> {
    /// The live part of the actor of `ctx`, with the start of the relay's gap (`spawn`).
    pub(super) fn new(
        ctx: Ctx<R>,
        stopped: watch::Receiver<Option<Stop>>,
        control: watch::Receiver<Control>,
        gap_from_ms: Option<i64>,
        ladder: Ladder,
    ) -> Self {
        // The status of an actor starts at `probe` (`Status::new`).
        let counted = Counted::new(
            ctx.shared.table.metrics().sockets.clone(),
            SocketState::Probe,
        );
        let now = ctx.shared.clock.now();
        Self {
            bucket: Bucket::new(ctx.shared.limits.live_per_s, ctx.shared.limits.burst, now),
            ctx,
            step: ReqFilter::Known,
            taken: None,
            counted,
            stopped,
            control,
            passes: VecDeque::new(),
            quiet_until: None,
            gap_from_ms,
            live_sub: 0,
            failures: ladder.failures,
            first_failure: (ladder.failures > 0).then_some(now),
            failing_for: retry::failing_for(ladder.failures),
            unsigned: false,
            not_before_ms: ladder.next_attempt_ms,
            violations: 0,
            live_drops: VecDeque::new(),
            late_refusals: VecDeque::new(),
            held: Cost::default(),
            rate: Rate::new(Duration::ZERO),
            delivered: Deliveries::default(),
        }
    }

    pub(super) async fn run(mut self) {
        loop {
            if self.ctx.sink.is_closed() {
                return;
            }
            // A relay flagged `broad filters refused` gets no live subscription, so no live socket, until a probe
            // clears the flag (docs/spec/collect.md#class); nor does one that refuses to be read.
            let mut no_live = self.ctx.no_live.subscribe();
            while no_live.borrow_and_update().is_some() {
                // A probe can set the flag while the live part waits on a ladder: that wait is over now.
                self.socket(SocketState::Probe, None);
                tokio::select! {
                    _ = no_live.changed() => {}
                    () = stop_signal(&mut self.stopped) => return,
                    () = self.ctx.sink.closed() => return,
                }
            }
            if let Some(at_ms) = self.not_before_ms.take()
                && self.waited_until(at_ms).await.is_none()
            {
                return;
            }
            // The socket state while the actor waits. A flagged relay has no live socket until a probe clears the
            // flag: it waits for its probe, at no time of its own.
            let after = self.connect().await;
            // The bucket in progress when the socket ended, or when the actor stops.
            if let Some(done) = self.delivered.0.take() {
                self.ctx.report(Report::Delivered(done)).await;
            }
            let (wait, state) = match after {
                After::Stopped => return,
                After::Flagged | After::Shut => (Duration::ZERO, SocketState::Probe),
                After::Failure => (self.failure(), SocketState::Backoff),
                After::Revisit => (self.failure(), SocketState::Revisit),
                After::Own(fault) => {
                    // The end of that fault is the time of the next attempt, and nobody knows it.
                    self.socket(SocketState::Backoff, None);
                    let failures = self.failures;
                    self.ctx.note(|s| s.attempts = failures);
                    let from = self.ctx.shared.clock.now();
                    tokio::select! {
                        () = self.ctx.own.over(fault) => {}
                        () = stop_signal(&mut self.stopped) => return,
                    }
                    // The relay did not fail in that time: a run of failures goes on where it stood.
                    let lost = self.ctx.shared.clock.now().saturating_sub(from);
                    self.first_failure = self.first_failure.map(|first| first + lost);
                    continue;
                }
                After::Violation => {
                    self.violations = self.violations.saturating_add(1);
                    let wait = retry::violation(self.violations, spread());
                    (wait, SocketState::Backoff)
                }
                After::Refused => (self.ctx.pause_left(), SocketState::Refused),
            };
            let next_ms = (state != SocketState::Probe)
                .then(|| self.ctx.shared.clock.unix_ms().saturating_add(millis(wait)));
            self.socket(state, next_ms);
            tokio::select! {
                () = self.ctx.shared.clock.sleep(wait) => {}
                () = stop_signal(&mut self.stopped) => return,
            }
        }
    }

    /// Waits for the end of the wait of an earlier process, at most the longest of the ladder ahead: a clock that was
    /// set back since makes none longer. `None`: `stop` came first.
    async fn waited_until(&mut self, at_ms: i64) -> Option<()> {
        let left = at_ms.saturating_sub(self.ctx.shared.clock.unix_ms());
        let left = Duration::from_millis(u64::try_from(left).unwrap_or(0));
        let wait = left.min(Duration::from_secs(retry::LATE_S));
        if wait.is_zero() {
            return Some(());
        }
        let next_ms = self.ctx.shared.clock.unix_ms().saturating_add(millis(wait));
        self.socket(SocketState::Backoff, Some(next_ms));
        tokio::select! {
            () = self.ctx.shared.clock.sleep(wait) => Some(()),
            () = stop_signal(&mut self.stopped) => None,
        }
    }

    /// The socket state of the live part, in the status snapshot and in `bb_net_sockets{state}`, with the time of its
    /// next attempt while it waits.
    fn socket(&mut self, state: SocketState, next_attempt_ms: Option<i64>) {
        self.counted.set(state);
        self.ctx.note(|s| {
            s.socket = state;
            s.next_attempt_ms = next_attempt_ms;
        });
    }

    /// The next wait on the failure ladder.
    fn failure(&mut self) -> Duration {
        let now = self.ctx.shared.clock.now();
        let first = *self.first_failure.get_or_insert(now);
        self.failures = self.failures.saturating_add(1);
        let since_first = self.failing_for + now.saturating_sub(first);
        retry::failure(self.failures, since_first, spread())
    }

    /// A successful request ends the run of failures; the table hears of it for the run of refusals of the host.
    fn success(&mut self) {
        self.failures = 0;
        self.first_failure = None;
        self.failing_for = Duration::ZERO;
        self.ctx.note(|s| s.attempts = 0);
        self.ctx.shared.table.on_success(&self.ctx.url);
    }

    async fn connect(&mut self) -> After {
        // A dial in a pause of the host waits for its end in the table (`Table::admit`): that end is its attempt.
        let paused = self.ctx.shared.table.paused(&self.ctx.url);
        // The bucket fills while no socket reads: its level from the start, not 0 up to the first event.
        let bucket = self.bucket.level(self.ctx.shared.clock.now());
        self.ctx.note(|s| {
            s.bucket = bucket;
            s.attempts = s.attempts.saturating_add(1);
        });
        if let Some(pause) = paused {
            self.socket(SocketState::Refused, Some(pause.until_ms));
        }
        let max = self.ctx.shared.limits.message_max;
        let Some(dialled) = self.ctx.dial(Kind::Live, max, &mut self.stopped).await else {
            return After::Stopped;
        };
        match dialled {
            Ok(open) => {
                self.ctx.dialled(None);
                self.socket(SocketState::Connected, None);
                Box::pin(self.read(open.socket)).await
            }
            Err(e) => {
                if self.ctx.refused_dial(&e).await {
                    return After::Refused;
                }
                tracing::debug!(relay_id = self.ctx.relay.0, reason = %e, "dial failed");
                // A `revisit` (no live place on the address) is no failure for health, which v0.1 does not write; the
                // ladder only paces the next attempt.
                if matches!(e.reason, DialError::Revisit) {
                    return After::Revisit;
                }
                self.ctx.dialled(Some(e.reason));
                match (e.reason, self.ctx.own.fault()) {
                    (DialError::ProxyUnreachable, _) => After::Own(OwnFault::Proxy),
                    (_, Some(OwnFault::Path)) => After::Own(OwnFault::Path),
                    _ => After::Failure,
                }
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
                asked_ms: 0,
                unread: Duration::ZERO,
                stored: Stored::default(),
                awaits: false,
                filter: Filter::default(),
                asks: ReqFilter::All,
                listed: None,
                taken: false,
                noticed: None,
                session: None,
                early: None,
                next: None,
                unproven: false,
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
            want_live: false,
            want_gap: false,
            slot: None,
            last_frame_ms: self.ctx.shared.clock.unix_ms(),
            ahead_ms: self.ctx.shared.clock.ahead_ms(),
            broken: false,
            dropping: None,
            pauses: Pauses::new(now),
            pending: None,
            wants_pool: None,
            pooled: Vec::new(),
            renew_at: None,
            bucket_brakes: false,
            nip42: Nip42::default(),
            access: Access::Anon,
            auth_wait: None,
            unsigned: false,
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
        let mut no_live = self.ctx.no_live.subscribe();
        loop {
            if self.ctx.sink.is_closed() {
                return After::Stopped;
            }
            if no_live.borrow_and_update().is_some() {
                return self.broad_refused(c).await;
            }
            if self.tick(c).await.is_err() {
                return self.lost(c).await;
            }
            if let Some(after) = self.auth_late(c).await {
                return after;
            }
            // The recovery asks the kinds of the live `REQ`, so it waits until the relay took a list that is new to it.
            let gap = c.want_gap && (!c.live.list_waits() || self.taken == Some(c.live.asks));
            if c.slot.is_none() && (c.want_live || gap) {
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
                slot = slot(&mut c.slot) => Next::Slot(slot),
                () = self.ctx.shared.clock.sleep(wake.saturating_sub(now)) => Next::Turn,
                // The handle dropped.
                changed = self.control.changed() => changed.map_or(Next::Stop, |()| Next::Turn),
                () = stop_signal(&mut self.stopped) => Next::Stop,
                // The loop ends the socket at its next turn.
                _ = no_live.changed() => Next::Turn,
            };
            // Before what woke the actor counts: no frame and no end of the socket says anything of a time in which nobody
            // read it.
            if self.slept(c) {
                let at = c.last_frame_ms;
                return self.close(c, at, Cause::MachineSlept).await;
            }
            let frame = match next {
                Next::Turn => continue,
                Next::Stop => return self.goodbye(c).await,
                Next::Slot(slot) => {
                    c.slot = None;
                    if self.asked(c, slot).await.is_err() {
                        return self.lost(c).await;
                    }
                    continue;
                }
                Next::Frame(frame) => frame,
                Next::Permit(permit) => {
                    let Some((text, at)) = c.pending.take() else {
                        continue;
                    };
                    let Some(permit) = permit else {
                        c.pending = Some((text, at));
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
            // The clock time of the read, for the delay of a first answer.
            let read_at = self.ctx.shared.clock.now();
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
                    self.deliver(c, None, at).await;
                    continue;
                }
                Message::Close(_) => return self.close(c, at, Cause::CloseFrame).await,
                Message::Binary(_) => {
                    // Every binary message is a mark: `limit::Limit` drops those of the relay, no NIP-01 messages.
                    if let Some(mark) = c.socket.ws.get_mut().mark()
                        && let Some(after) = self.dropped(c, mark, at, read_at).await
                    {
                        return after;
                    }
                    continue;
                }
                // A ping gets its pong from the WebSocket layer.
                Message::Ping(_) | Message::Frame(_) => continue,
            };
            self.deliver(c, Some(&text), at).await;
            self.first_answer(c, &text, read_at).await;
            // The bytes of the message hold a live permit from here on; without room the socket is not read until
            // one is free (`Next::Permit`).
            let bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
            let Some(permit) = self.ctx.pool.try_take(PoolKind::Live, bytes) else {
                if bytes > self.ctx.pool.size(PoolKind::Live) {
                    // Larger than the whole live pool: it can never be held, like a message above the limit.
                    c.pending = Some((text, at));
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

    /// The machine slept since the last look, for longer than a live session may go unread (`PAUSE_LIMIT`): its wall clock
    /// went on and the other one stood still (docs/spec/collect.md#sleep). A wall clock that is set forward by more looks
    /// the same, and ends the session at its last frame; one that is set back is no sleep.
    fn slept(&self, c: &mut Conn) -> bool {
        let ahead = self.ctx.shared.clock.ahead_ms();
        let before = std::mem::replace(&mut c.ahead_ms, ahead);
        ahead.saturating_sub(before) > millis(PAUSE_LIMIT)
    }

    /// What the clock and the brakes decide before the next read: the pause limit, whether the socket is read, the
    /// live subscription (closed, opened, restarted after a pause, renewed), and the keepalive. `Err` when the second
    /// pong in a row is missing or a send fails.
    async fn tick(&mut self, c: &mut Conn) -> Result<(), ()> {
        let now = loop {
            let now = self.ctx.shared.clock.now();
            let now_ms = self.ctx.shared.clock.unix_ms();
            if let Some(pass) = c.pauses.passed(now) {
                self.pause_passed(c, now, pass).await;
            }
            if self.braked(c, now) {
                stop_reading(c, now, now_ms);
                if c.bucket_brakes {
                    c.pauses.bucket_holds();
                }
            }
            self.live_state(c, now).await?;
            // After every report of this turn: a stop that `emit` set at a full channel ends here, when the report
            // is through, and not at a later wake.
            let now = self.ctx.shared.clock.now();
            if !self.braked(c, now)
                && let Some(span) = c.pauses.resume(now)
            {
                self.count_pause(span);
                c.live.unread += span.min(now.saturating_sub(c.live.asked_at));
                if let Some(w) = c.auth_wait.as_mut() {
                    w.unread += span.min(now.saturating_sub(w.at));
                }
            }
            // A report that waited past the pause limit: the limit decides before the next frame is read.
            if c.pauses.unread(now) <= PAUSE_LIMIT {
                break now;
            }
        };
        let now_ms = self.ctx.shared.clock.unix_ms();
        if list_over(c).is_some_and(|at| now >= at) {
            self.list_unanswered(c).await?;
        }
        if silence_at(c, self.ctx.silent()).is_some_and(|at| now >= at) {
            self.answered(c, FirstAnswer::Silence, now).await;
        }
        if let Some(done) = self.delivered.ended(now_ms) {
            self.emit(c, Report::Delivered(done)).await;
        }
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
            || self.control.borrow().hold_reads
            || c.bucket_brakes
    }

    /// The next clock time at which `tick` has something to do; a frame, a slot, a permit or a wish of collect wakes
    /// the actor earlier.
    fn wake(&mut self, c: &Conn, now: Duration) -> Duration {
        let bucket_end = self.delivered.ends_ms().map(|end| {
            let left = end.saturating_sub(self.ctx.shared.clock.unix_ms());
            now + Duration::from_millis(u64::try_from(left).unwrap_or(0))
        });
        let times = [
            bucket_end,
            silence_at(c, self.ctx.silent()),
            list_over(c),
            nip42::auth_due(c),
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
}

/// While the socket is read: the clock time at which the live `REQ` that waits for its first answer has had `silent`
/// (`Ctx::silent`) of reading with none. Reading that stopped is no silence of the relay: an answer can wait unread.
/// Silence on a list of kinds says nothing of the relay yet: the next filter does (`list_over`).
fn silence_at(c: &Conn, silent: Duration) -> Option<Duration> {
    let waits = c.live.awaits && !c.live.list_waits() && c.pauses.stopped_ms().is_none();
    waits.then(|| c.live.asked_at + c.live.unread + silent)
}

/// While the socket is read: the clock time at which the relay did not take the list of kinds of the live `REQ`:
/// `EOSE_WAIT` of silence, or `NOTICE_WAIT` after a `NOTICE`.
fn list_over(c: &Conn) -> Option<Duration> {
    if !c.live.list_waits() || c.pauses.stopped_ms().is_some() {
        return None;
    }
    let silent = c.live.asked_at + EOSE_WAIT;
    let over = c
        .live
        .noticed
        .map_or(silent, |at| silent.min(at + NOTICE_WAIT));
    Some(over + c.live.unread)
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
    if std::mem::take(&mut c.want_live) && !c.want_gap {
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

/// The slot that `wait` waits for; with no wait, it never comes.
async fn slot(wait: &mut Option<SlotWait>) -> Result<RequestSlot, Pause> {
    match wait {
        Some(wait) => wait.await,
        None => std::future::pending().await,
    }
}

/// `write` on the live socket: a send that fails marks the socket broken.
async fn send(c: &mut Conn, msg: Message) -> Result<(), ()> {
    let sent = write(&mut c.socket, msg).await;
    c.broken |= sent.is_err();
    sent
}

/// The live `REQ` or the recovery `REQ` of `sub`, with its slot: `request` on the live socket.
async fn req<R>(
    ctx: &Ctx<R>,
    c: &mut Conn,
    slot: RequestSlot,
    sub: &str,
    filter: Filter,
) -> Result<(), ()> {
    let text = ClientMsg::Req {
        sub: sub.to_owned(),
        filter,
    }
    .encode();
    let sent = ctx.request(&mut c.socket, slot, text).await;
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

/// The milliseconds of `wait`, for a time in Unix milliseconds.
fn millis(wait: Duration) -> i64 {
    i64::try_from(wait.as_millis()).unwrap_or(i64::MAX)
}
