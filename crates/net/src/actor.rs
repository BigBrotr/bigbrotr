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

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use bigbrotr_core::asks::Asks;
use bigbrotr_core::doc::Limitation;
use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::policy::{KindClass, KindList, Kinds, LiveLists};
use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_core::verify::{Admitted, Reject, admit};
use bigbrotr_core::{
    Access, Class, Event, EventId, KindPolicy, Method, Received, RelayId, SessionId, Window, parse,
};
use futures_util::SinkExt;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tracing::Span;

use crate::addr::{Clock, Kind, REQUESTS_PER_MINUTE_MAX, RequestSlot, Table};
use crate::auth::Identity;
use crate::bandwidth::Bandwidth;
use crate::dial::{self, DialError, Family, Guard, Kept, Phases, Resolve, Socket};
use crate::msg::{Filter, RelayMsg};
use crate::neg::{self, ListPermit, ListRoom};
use crate::probe::Probed;
use crate::refused::{self, Answer};
use crate::verify::Verify;
use crate::walk::{Gap, PAGE_MAX, PAGE_START, Rejects, page_max};
pub use asks::HistoryAsks;
use asks::HistoryFilter;
use history::{Check, History, Work};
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
    /// The most events that a page of a walk asks for; a small history pool gives less (docs/spec/collect.md#req-walk,
    /// rule 4).
    pub page_max: usize,
    /// The most that the pace of a host grows to (`addr::Part::requests_per_minute_max`).
    pub requests_per_minute: u32,
    /// The largest relay set of one NIP-77 window: a larger window is cut (docs/spec/collect.md#nip77, "Windows").
    pub neg_set_max: usize,
    /// The need and have ids that a reconciliation keeps at most before its window is cut
    /// (docs/spec/flow.md#neg-lists).
    pub neg_kept_max: usize,
    /// A NIP-77 session that asks its relay for longer ends after its piece, so that other relays get its place
    /// (docs/spec/collect.md#nip77, "Pieces").
    pub visit: Duration,
    /// The ids without a body that the first piece of a NIP-77 session is to have, before the relay served one
    /// (docs/spec/collect.md#nip77, "Pieces").
    pub piece_first: u64,
    /// Seconds without an answer inside a request: a history request ends `interrupted`
    /// (docs/spec/collect.md#req-walk, rule 8). `silent_tor_s` is the limit of a Tor relay.
    pub silent_s: u32,
    pub silent_tor_s: u32,
    /// The 1% rule (docs/spec/collect.md#verification), in thousandths of the copies received: an integer, so that
    /// 10 bad of 1,000 is exactly at the limit and not above it.
    pub invalid_permille: u32,
}

/// `Limits::visit` (start value).
const VISIT: Duration = Duration::from_secs(900);
/// `Limits::piece_first` (start value).
const PIECE_FIRST: u64 = 2_000;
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
            page_max: PAGE_MAX,
            requests_per_minute: REQUESTS_PER_MINUTE_MAX,
            neg_set_max: neg::SET_MAX,
            neg_kept_max: neg::KEPT_MAX,
            visit: VISIT,
            piece_first: PIECE_FIRST,
            silent_s: 30,
            silent_tor_s: 90,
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
    /// The history session whose window this one asks once more after AUTH (`Retry::Auth`): the relay refused that
    /// one, and its end came before. `None` for every other session.
    pub retries: Option<SessionId>,
    /// The session has its row from here on. A history session opens before its first request, and has none until its
    /// `Report::Asked`.
    pub asked: bool,
    /// It goes on with the open piece that the last session of its kind left (`SessionEnd::parked`).
    pub resumes: bool,
}

/// Why history asks a window once more that the relay refused for AUTH (docs/spec/collect.md#auth): its row has the key
/// `retry`, and stops no history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retry {
    /// The relay took the `AUTH`: the session with this id asks the window with `access = auth`.
    Auth(SessionId),
    /// The clock of the host kept the `AUTH` from going out.
    Clock,
    /// The answer to the `AUTH` was not read: `stop` or credit 0 came first.
    Unread,
}

/// How a relay answered the range of a history session (docs/spec/collect.md#ranges).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    /// Its whole answer came in one page or one list.
    Whole,
    /// It is more than one page or one list, or the session ended before it showed.
    #[default]
    Cut,
    /// The relay left a range of several months in silence.
    Silent,
}

/// The final row of a session: every field that collect writes (docs/spec/collect.md#sessions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEnd {
    pub session: SessionId,
    pub relay: RelayId,
    pub access: Access,
    pub method: Method,
    /// The filter asked, with its notes; the asked window of a history session is here. What the session read is not: that
    /// is `window`, `unclaimed`, `cut` and `read`, and the row says it once every verdict is given.
    pub filter: String,
    /// The bottom of the window that a history session asked in the end, `since` of `filter`: a range of several months
    /// whose answer did not fit in one page or one list ends at the start of a month (docs/spec/collect.md#ranges).
    pub asked_from: u64,
    /// How the range of a history session was answered.
    pub fit: Fit,
    /// The written window: `[t_from, t_to)` covered on `created_at`, never the asked one. Empty for `live`, and
    /// empty for a `req` session that ran no spot check (docs/spec/collect.md#sessions, "Partial coverage, one rule").
    pub window: Window,
    /// What the session read below `window` and does not claim: a page with nothing but events that fail admission
    /// (docs/spec/collect.md#req-walk, rule 13), or sets of a relay that refuses the question that shows whether they are
    /// whole (docs/spec/collect.md#set-proof). History asks it again after the next probe.
    pub unclaimed: Option<Window>,
    /// `neg`: the last piece, whose set is not shown to be whole (docs/spec/collect.md#set-proof): pages ask it.
    pub cut: Option<Window>,
    /// Of a walk of joined kinds, which claims no window: the second down to which it read
    /// (docs/spec/collect.md#joined-kinds).
    pub read: Option<u64>,
    /// When the session ran; for `live`, `[started_ms, ended_ms)` is exactly the time the actor read the socket.
    pub started_ms: i64,
    pub ended_ms: i64,
    /// Copies admitted.
    pub found: u64,
    /// `neg`: ids announced and never served.
    pub missing: u64,
    /// `neg`: the size of the relay's set for the finished pieces; 0 for `live` and `req`.
    pub remote_ids: u64,
    /// The payload bytes of `messages`, the text messages of the relay that count in this session
    /// (docs/spec/data.md#session-bytes).
    pub bytes: u64,
    pub messages: u64,
    /// Requests answered with `EOSE`, and the `NEG-MSG`s of the relay.
    pub pages: u64,
    /// Copies not admitted, by reject reason; `too_large` per kind as `too_large:<kind>`.
    pub rejected: BTreeMap<String, u32>,
    /// `neg`: up to 100 ids announced and never served.
    pub unserved: Vec<EventId>,
    pub status: Status,
    /// Of a history session that ended `refused_auth`, when the refusal is not the last word.
    pub retry: Option<Retry>,
    /// The session had its `Report::Asked`: without it, it says nothing of the relay (docs/spec/collect.md#sessions).
    pub asked: bool,
    /// The start of the relay's oldest live gap that no recovery answered, as this end leaves it: `Some` for a live
    /// session or a live recovery, with `None` inside when the relay has no such gap; `None` for every other session,
    /// which changes no gap (docs/spec/collect.md#live, "the kept start of a gap").
    pub gap_from_ms: Option<Option<i64>>,
    /// Why a live session ended `interrupted`, a name of ours and never text of the relay; `None` for every other end.
    pub cause: Option<String>,
    /// `neg`: a refusal, credit 0 or a lost socket ended it, and the actor keeps its place in the window until
    /// `Handle::forget`. The next NIP-77 session of its kind, history or revisit, goes on from there
    /// (docs/spec/collect.md#nip77, "An open piece").
    pub parked: bool,
}

impl SessionEnd {
    /// What it read below `top` does not count, claimed or not: it is asked again. `false`: it read nothing there.
    pub fn takes_back(&mut self, top: u64) -> bool {
        let read = (self.window, self.unclaimed);
        self.window.t_from = self.window.t_from.max(top).min(self.window.t_to);
        self.unclaimed = self.unclaimed.filter(|w| w.t_from >= top);
        (self.window, self.unclaimed) != read
    }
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

/// What an actor sends to collect: copies, the NIP-77 lists, refusals, and the open and end of each session.
#[derive(Debug)]
pub enum Report {
    /// A copy that passed `admit`, with the permit of the bytes it was read in: the permit travels with the copy to
    /// the acknowledged epoch (docs/spec/flow.md#permits). A copy that failed never leaves the actor, only its count.
    Copy {
        copy: Admitted,
        permit: Permit,
    },
    /// NIP-77: the piece `window` of `session` is reconciled. The relay has `ids` and we did not see them there; NIP-77
    /// sends ids only, so no `created_at`. `remote_ids`: the size of the relay's set in the piece; `local`: that of the
    /// local set; `shared`: the `created_at` of the oldest id that both hold. Collect takes the piece whole or not at all,
    /// at most `most` ids whose body is not known, and says so on `reply`: the session waits for it, and one dropped
    /// unanswered ends it `interrupted`. `room`: their room in the share of the lists (docs/spec/flow.md#neg-lists), which
    /// travels with the ids and is free when collect has read them. A second list of the piece whose bodies the session
    /// asks is the answer to `Next::Again`.
    Need {
        session: SessionId,
        window: Window,
        remote_ids: u64,
        local: u64,
        shared: Option<u64>,
        ids: Vec<EventId>,
        most: u64,
        room: ListPermit,
        reply: oneshot::Sender<Took>,
    },
    /// NIP-77: `session` asks the bodies of the piece that collect took last, and waits on `reply` for its next step.
    /// `asked`: what came of the ids that collect gave last; their copies came before. `compared`: the piece was compared
    /// again (`Next::Again`), so it is not once more. A session that ends in the piece waits for no answer: its `reply`
    /// is closed.
    Bodies {
        session: SessionId,
        asked: Option<Missed>,
        compared: bool,
        reply: oneshot::Sender<Next>,
    },
    /// NIP-77: we saw these ids there, and the relay no longer has them. `room` as in `Need`.
    Have {
        session: SessionId,
        ids: Vec<(EventId, u64)>,
        room: ListPermit,
    },
    /// NIP-77: collect took one piece of the window of `session`; its `Need` and `Have` came before it. `window` is
    /// its bounds `[t_from, t_to)` on `created_at`; `count` the relay's `COUNT` of it, `None` when the session asked
    /// none (docs/spec/collect.md#nip77, "Windows"); `need` and `have` the sizes of its two lists.
    Piece {
        session: SessionId,
        window: Window,
        count: Option<u64>,
        need: u64,
        have: u64,
    },
    /// A copy of a kind at `skip` whose id a NIP-77 set can hold: a body that a fetch asked, of any kind, and in every
    /// other session one of a kind that relays store, so no ephemeral one. Its signature and its id are not checked:
    /// collect holds the id as skipped only when it is the SHA-256 of the content (docs/spec/collect.md#dedupe-map, fill
    /// rule 4), so a NIP-77 session does not fetch it again.
    Skipped(Skipped),
    /// The end of one body fetch of `session` (`Handle::fetch`), which asks stored ids again for a richer body
    /// (docs/spec/collect.md#refetch); its copies came before it. `missed`: the ids of a
    /// request that went out and that no admitted copy answered (an `EOSE` that is no cut, a `CLOSED` that is no
    /// refusal, silence, a lost socket). `unsent`: the ids of a request that never went out (a host pause, a failed dial
    /// or send, credit 0), that the relay refused (docs/spec/collect.md#backoff), or that did not come in an answer that
    /// credit 0 cut. An id that came as a kind at `skip` is in one of the two all the same: only collect knows whether it
    /// is the id of its content (`Skipped`), so whether it came. `refused`: a refusal or a
    /// host pause stopped the fetch. `budget`: credit 0 stopped it, and the relay failed nothing
    /// (docs/spec/collect.md#scheduler, "Budget"); never with `refused`. An id is in one list at most; an answered id
    /// is in none. `rejected`: the copies of the fetch that it did not keep, but the first copy of a bad body in each
    /// repeat (docs/spec/collect.md#verification, "The 1% rule"), by reason, with the keys of `SessionEnd::rejected`
    /// (`out_of_filter` for an id not asked, `skipped`); a fetch has no row of its own, so this is the one report of
    /// these counts (docs/spec/collect.md#verification, "Where counters go"). `violation`: that rule ended the fetch;
    /// the ids of that request that did not come are `missed`, those of the requests after it `unsent`. No `Fetched`
    /// after `stop`.
    Fetched {
        session: SessionId,
        relay: RelayId,
        missed: Vec<EventId>,
        unsent: Vec<EventId>,
        refused: bool,
        budget: bool,
        rejected: BTreeMap<String, u32>,
        violation: bool,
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
    /// NIP-77, with `Shared::samples`: `session` finished the stretch `window` of its window, the reports of its pieces came
    /// before, and it waits for the ids of its three samples on `reply` (docs/spec/collect.md#spot-checks); an id of its
    /// `saturated` seconds proves nothing, as in a `Checkpoint`. It asks
    /// them by id, reports what came of them (`Checked`), then ends with their result. A `reply` dropped unanswered
    /// gives no ids: nothing to test, so the checks pass.
    Samples {
        session: SessionId,
        window: Window,
        saturated: Vec<u64>,
        reply: oneshot::Sender<Samples>,
    },
    /// What came of each id of a spot check of `session` that collect gave (`Handle::check`, the reply of `Samples`, or
    /// `Judged::Ask`) and whose request went out, each id once (docs/spec/collect.md#spot-checks). It comes before the
    /// next `Checkpoint` and before the end of the session; a check that sent no request gives none. `reply`: a NIP-77
    /// session waits for the verdict of collect on its need sample, and one dropped unanswered ends it `interrupted`;
    /// `None` for a walk, and for a session that another end stopped in its check.
    Checked {
        session: SessionId,
        ids: Vec<CheckedId>,
        reply: Option<oneshot::Sender<Judged>>,
    },
    /// What came of each target that collect gave `session` (`Handle::targets`), when their request went out: before the
    /// next `Checkpoint` and before the end of the session.
    Targets {
        session: SessionId,
        ids: Vec<CheckedId>,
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
    SessionOpen(SessionOpen),
    /// The first request of a history session went out, and an answer or its silence came, no stop: the session has a row
    /// from now on.
    Asked {
        session: SessionId,
    },
    SessionEnd(SessionEnd),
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
    pub session: SessionId,
    pub event: Event,
    pub recv_ms: i64,
    pub permit: Permit,
}

/// What collect did with a piece of a NIP-77 session (`Report::Need`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Took {
    /// It took every id of the piece; else none, and the piece is cut.
    pub taken: bool,
    /// The ids of the piece whose body is not known.
    pub wanted: u64,
    /// The most such ids that a piece may have now (`LocalSet::room`).
    pub room: u64,
    /// Collect holds as many ids of the session as one session may: it ends with this piece, and the next one asks what
    /// is below it.
    pub full: bool,
}

/// The ids of a body request that no copy answered (`Report::Bodies`); each other one was served.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Missed {
    /// The request went out, and its answer has none of them.
    pub missed: Vec<EventId>,
    /// They were not asked, or the relay refused, or credit 0 cut the answer: no attempt.
    pub unsent: Vec<EventId>,
}

/// What a NIP-77 session does next with its piece (`Report::Bodies`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// It asks these ids, at most one request of them.
    Ask(Vec<EventId>),
    /// The relay did not serve too many of them: the piece is compared again, and an id that the relay lists no more says
    /// nothing against it (docs/spec/collect.md#nip77, "Unserved ids").
    Again,
    /// Each id of the piece has its body or was asked three times: the piece is finished. With the `created_at` of its
    /// oldest id that was here already.
    Done(Option<u64>),
    /// The caller wants the lists alone: the piece is finished, and nothing asks whether its set is whole.
    Listed,
}

/// The verdict of collect on the need sample of a NIP-77 session (docs/spec/collect.md#nip77, "Unserved ids").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Judged {
    /// Not more unserved ids than the rule allows.
    Passed,
    /// One id of the sample was not served: these known need ids are asked too, and reported in one more `Checked`.
    Ask(Vec<EventId>),
    /// The session ends `violation`.
    Violation,
}

/// The ids of the three samples of a NIP-77 session that collect gives on the reply of `Report::Samples`
/// (docs/spec/collect.md#spot-checks), random, none of a kind of the restricted set: at most 20 need ids, and at most
/// 20 of the two others for each month of the session. The first request takes 20 of each list, the most that the
/// reservation of the session covers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Samples {
    /// Need ids whose body is known, asked until 3 answers served none of those left: collect judges what came of them
    /// (`Judged`).
    pub need: Vec<EventId>,
    /// Have ids, asked once: one served ends the session `inconsistent`.
    pub have: Vec<EventId>,
    /// Ids of the stretch that the archive holds from other relays and that neither list names, asked once: one
    /// served ends the session `inconsistent`.
    pub elsewhere: Vec<EventId>,
}

/// An id of a spot check whose request went out (`Report::Checked`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckedId {
    pub id: EventId,
    pub outcome: IdOutcome,
    /// When the last request for the id went out, in Unix milliseconds.
    pub asked_ms: i64,
}

/// What the relay did with the requests for an id of a spot check (docs/spec/collect.md#spot-checks).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdOutcome {
    /// A copy of the id passed the verification.
    Served,
    /// The relay answered to its `EOSE` without the id, a need id 3 times or with a body that failed the 1% rule.
    NotServed,
    /// Its request got no `EOSE`: a `CLOSED`, a refusal, silence, a closed socket, an answer that credit 0 cut.
    NotCheckable,
}

/// One dial of the actor, for the `open` row of collect (docs/spec/census.md#check-result).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dial {
    pub relay: RelayId,
    pub kind: Kind,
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

/// The most ids of one sample (docs/spec/collect.md#spot-checks).
const SAMPLE_MAX: usize = 20;

/// What a NIP-77 session starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSet {
    /// The local set: the ids this installation saw on the relay in the window, with their `created_at`
    /// (docs/spec/collect.md#nip77). The actor sorts it by `(created_at, id)`, so the slice of each piece of the window
    /// is found by its bounds. Collect counts its bytes for the session's life (docs/spec/flow.md#history-memory).
    pub ids: Vec<(u64, EventId)>,
    /// The kinds of the set, so of the session (`Handle::asks`).
    pub asks: Option<HistoryAsks>,
    /// The most ids without a body that a piece may have (docs/spec/collect.md#nip77, "Pieces").
    pub room: u64,
}

/// An empty set, and no limit.
impl Default for LocalSet {
    fn default() -> LocalSet {
        LocalSet::from(Vec::new())
    }
}

impl From<Vec<(u64, EventId)>> for LocalSet {
    fn from(ids: Vec<(u64, EventId)>) -> LocalSet {
        LocalSet {
            ids,
            asks: None,
            room: u64::MAX,
        }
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
    pub ids: Arc<dyn Ids>,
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
    /// Each NIP-77 session asks collect for the ids of its samples (`Report::Samples`) before it ends, and reserves
    /// their answers at its start. `false`: no samples, as with `provenance = "off"` (docs/spec/collect.md#nip77).
    pub samples: bool,
    /// Each actor reports its dials (`Report::Dial`), the first answer of each live `REQ` (`Report::Answered`) and
    /// the deliveries of its sockets (`Report::Delivered`): collect's evidence for the census, from v0.3
    /// (docs/spec/collect.md#backoff). `false`: none of the three.
    pub evidence: bool,
    /// The requests that went out and the refusals, for the day counters of the status rows: collect writes them at its
    /// tick (docs/spec/flow.md#status).
    pub asks: Asks,
    /// The key that answers a NIP-42 challenge after the relay refused a read with `auth-required:` or `restricted:`
    /// (docs/spec/collect.md#auth): the identity key with `[collect] auth = "on"`. `None`: no actor ever sends
    /// `AUTH`. With a key, a history window that the relay refused is walked once more as a new session, with the next
    /// id of `ids`, `access = auth` and `SessionOpen::retries`: its checkpoints and its end come as those of the window
    /// that collect asked. A probe asks its steps 1 and 3 once more behind it. A NIP-77 session and a body fetch answer
    /// no challenge: no `CLOSED` ends one of them `refused_auth`.
    pub auth: Option<Identity>,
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
            lists: self.lists.clone(),
            policy: Arc::clone(&self.policy),
            live_lists: self.live_lists.clone(),
            fingerprints: Arc::clone(&self.fingerprints),
            verify: self.verify.clone(),
            bandwidth: self.bandwidth.clone(),
            samples: self.samples,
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
    checks: mpsc::UnboundedSender<Check>,
    targets: mpsc::UnboundedSender<Check>,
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

    /// A history window from the scheduler, for session `session`. It waits in the history queue of the actor:
    /// one history subscription per relay, the windows and fetches in turn, at most one request in flight
    /// (docs/spec/collect.md#req-walk, rule 5). Class `nip77`: a NIP-77 session against `local`, which reports
    /// `Need`, `Have`, `Piece` and `Bodies` per piece of the window with the copies of the bodies that it asks
    /// (docs/spec/collect.md#nip77), then, with `Shared::samples`, `Samples` and the copies of its spot checks; no `local`
    /// is an empty set. It goes on with what the last one left (`SessionEnd::parked`) when the windows meet.
    /// Every other class: a paged REQ walk, which at each spot check step sends `Report::Checkpoint` and waits for
    /// `check`; `local` is not read.
    pub fn history(&self, w: Window, class: Class, session: SessionId, local: Option<LocalSet>) {
        self.window(w, class, session, local, None, None);
    }

    /// A revisit of the recent window `w` (docs/spec/collect.md#recent-walk), for `session`: as `history`, and the row
    /// says so in its `filter` (`revisit`). A walk asks no page once `pages` requests of it had their `EOSE`: it then
    /// ends `no_credit` at the point reached, after the spot check of what it walked, and the `since` of its final row
    /// is that point, as nothing asked what is older. A NIP-77 session does not read `pages`.
    pub fn recent(
        &self,
        w: Window,
        class: Class,
        session: SessionId,
        local: Option<LocalSet>,
        pages: u64,
    ) {
        self.window(w, class, session, local, Some(Note::Revisit), Some(pages));
    }

    /// A window below the bottom of history (docs/spec/collect.md#present-state), for `session`: as `history`, but it asks
    /// the kinds of `asks_present` alone, and the row says so in its `filter` (`present`).
    pub fn present(&self, w: Window, class: Class, session: SessionId, local: Option<LocalSet>) {
        self.window(w, class, session, local, Some(Note::Present), None);
    }

    /// A walk of `w` for `session` that asks `kinds` alone (`HistoryAsks::joined`), which it counts from `since`, Unix
    /// milliseconds (docs/spec/collect.md#joined-kinds). It claims no window, and the row says so in its `filter`
    /// (`joined`). `pages` as in `recent`.
    pub fn joined(
        &self,
        w: Window,
        session: SessionId,
        (kinds, since): (HistoryAsks, i64),
        pages: u64,
    ) {
        // As in `window`.
        let _ = self.work.send(Work::Window {
            w,
            session,
            kinds: Some(kinds),
            note: Some(Note::Joined(since)),
            pages: Some(pages),
        });
    }

    /// A window that the operator asks (`relay sync`, docs/spec/collect.md#relay-sync), for `session`: as `history`, and
    /// the row says so in its `filter` (`sync`).
    pub fn sync(&self, w: Window, class: Class, session: SessionId, local: Option<LocalSet>) {
        self.window(w, class, session, local, Some(Note::Sync), None);
    }

    /// The audit of `w`, which history covered (docs/spec/collect.md#audit), for `session`, by NIP-77 against `local`: as
    /// a revisit, and the row says that it is an audit too. It leaves nothing for a next session: what it says of the ids
    /// that the relay gave before comes from one comparison. One whose visit ends before its window ends `ok` there: the
    /// `since` of its final row is that point, as nothing asked what is older.
    pub fn audit(&self, w: Window, session: SessionId, local: LocalSet) {
        // As in `window`.
        let _ = self.work.send(Work::Sync {
            w,
            session,
            local,
            note: Some(Note::Audit),
        });
    }

    fn window(
        &self,
        w: Window,
        class: Class,
        session: SessionId,
        local: Option<LocalSet>,
        note: Option<Note>,
        pages: Option<u64>,
    ) {
        let work = match class {
            Class::Nip77 => Work::Sync {
                w,
                session,
                local: local.unwrap_or_default(),
                note,
            },
            Class::Paged | Class::Live => Work::Window {
                w,
                session,
                kinds: None,
                note,
                pages,
            },
        };
        // A send fails only when the actor ended: then nothing is asked, and no row claims anything.
        let _ = self.work.send(work);
    }

    /// Collect keeps the ids no more that the last NIP-77 session of history, or the last revisit, left
    /// (`SessionEnd::parked`): the next one compares its window from the top. In the same queue as the sessions.
    pub fn forget(&self, revisit: bool) {
        let _ = self.work.send(Work::Forget { revisit });
    }

    /// The relay's `COUNT` (NIP-45) of the events of the history kinds in `w`, in the same queue, on the history socket:
    /// one request, under the host ceiling, which writes no session row; its messages count in the next session. `None`:
    /// the relay gave no count, by a `CLOSED`, a `NOTICE`, silence, a closed socket or a `COUNT` that is not of its
    /// shape, as one whose number is not whole. The receiver gets no result (`RecvError`) when the request did not go
    /// out or the relay refused it (the host pause began), as for `probe`.
    pub fn count(&self, w: Window) -> oneshot::Receiver<Option<u64>> {
        let (reply, result) = oneshot::channel();
        let _ = self.work.send(Work::Count { w, reply });
        result
    }

    /// The answer to the `Report::Checkpoint` of `session`: each id is asked once by id; the served ones come as
    /// `Copy`, and one served id ends the walk `inconsistent` (docs/spec/collect.md#spot-checks). No ids: nothing
    /// to test, the check passes.
    pub fn check(&self, session: SessionId, ids: Vec<EventId>) {
        let _ = self.checks.send(Check { session, ids });
    }

    /// The targets of deletion requests that `session` asks once by id (docs/spec/collect.md#spot-checks), named before the
    /// answer to one of its checks: a walk asks them with that check, a NIP-77 session after its last one. What came of
    /// them is `Report::Targets`; one that is served contradicts no claim. A session that ends before its request can go
    /// out asks none.
    pub fn targets(&self, session: SessionId, ids: Vec<EventId>) {
        let _ = self.targets.send(Check { session, ids });
    }

    /// A body fetch by id for `session`, in the same queue: at most 500 ids per filter, one filter at a time. The ids
    /// that a cut answer left are asked again (docs/spec/collect.md#class, "Limits from measurement"). Its copies come
    /// as `Copy` of `session`, then one `Fetched` with the ids that did not come and the counts of the copies that it
    /// did not keep.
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

    /// What the next history session of the relay asks. The local set of a NIP-77 session has these kinds only: a local
    /// id of another kind would read as one that the relay does not have.
    pub fn asks(&self) -> HistoryAsks {
        self.history.now()
    }

    /// The list of the known kinds as it is now; `None`: the policy alone says what live asks.
    pub fn known(&self) -> Option<KindList> {
        self.history.known()
    }

    /// What the next session of `present` asks, as `asks`.
    pub fn asks_present(&self) -> HistoryAsks {
        self.history.present()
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
    /// The start of the relay's oldest live gap that no recovery answered (its live `pos` after a restart): the first
    /// live subscription asks the gap from there (docs/spec/collect.md#live, "Recovery after a gap").
    pub gap_from_ms: Option<i64>,
    /// What the relay refuses of what live asks, by its last probe or its last actor of this run: the actor opens no live
    /// socket until a probe takes it back (docs/spec/collect.md#no-live).
    pub no_live: Option<NoLive>,
    /// `relay_status.broad_filters_refused`: `Status::broad_filters_refused` starts from it.
    pub broad_filters_refused: Option<bool>,
    /// `relay_status.history_filter`: the filter that the relay took at its last probe.
    pub history_filter: Option<ReqFilter>,
    pub ladder: Ladder,
    /// `relay_status.page`: the walks ask no more until a probe forgets it.
    pub page: Option<u32>,
    /// `relay_status.leaves_out_at`.
    pub leaves_out_ms: Option<i64>,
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
    let (checks, answers) = mpsc::unbounded_channel();
    let (targets, targeted) = mpsc::unbounded_channel();
    let kinds = Arc::new(Kinds::of(&shared.policy));
    let history_filter = Arc::new(HistoryFilter::new(
        stored.history_filter.unwrap_or(ReqFilter::All),
        Arc::new(Kinds::history(&shared.policy)),
        shared.live_lists.clone(),
    ));
    let skips_stored = shared.policy.leaves_out();
    let mut first = status::Status::new(shared.clock.unix_ms());
    first.no_live = stored.no_live;
    first.auth_required = (stored.no_live == Some(NoLive::AuthRequired)).then_some(true);
    first.broad_filters_refused = stored.broad_filters_refused;
    first.attempts = stored.ladder.failures;
    first.page = stored.page;
    first.leaves_out_ms = stored.leaves_out_ms;
    let status = Arc::new(watch::channel(first).0);
    let (clock, table) = (Arc::clone(&shared.clock), shared.table.clone());
    let limit_zero_ignored = Arc::new(AtomicBool::new(false));
    let stated = Arc::new(watch::channel(stored.stated).0);
    // The cut can be of a time with a larger `page_max` or more memory.
    let page = stored
        .page
        .map_or(PAGE_START, |cut| usize::try_from(cut).unwrap_or(usize::MAX))
        .min(shared.limits.page_max);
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
        page: Arc::new(AtomicUsize::new(page)),
        stated: Arc::clone(&stated),
        kinds,
        history: Arc::clone(&history_filter),
        skips_stored,
        status: Arc::clone(&status),
        own: own.clone(),
    };
    let history = History::new(
        ctx.clone(),
        queue,
        (answers, targeted),
        stopped.clone(),
        control.subscribe(),
    );
    let actor = live
        .filter(|_| ctx.kinds.asked().is_none_or(|k| !k.is_empty()))
        .map(|sink| {
            let ctx = Ctx { sink, ..ctx };
            Actor::new(ctx, stopped, controls, stored.gap_from_ms, stored.ladder)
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
        targets,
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
    /// The `limit` of the first page of the next walk (docs/spec/collect.md#req-walk, rule 4), and of the live recovery,
    /// at most `PAGE_START` there: the end of each walk sets it.
    page: Arc<AtomicUsize>,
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
            page: Arc::clone(&self.page),
            stated: Arc::clone(&self.stated),
            kinds: Arc::clone(&self.kinds),
            history: Arc::clone(&self.history),
            skips_stored: self.skips_stored,
            status: Arc::clone(&self.status),
            own: self.own.clone(),
        }
    }
}

/// What the row of a session says of it in its `filter`, so that a reader of the record tells it from a session of the
/// relay's history of every kind, which has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Note {
    /// The recent window (`Handle::recent`).
    Revisit,
    /// The audit of a month (`Handle::audit`), a revisit too: it is no part of the history.
    Audit,
    /// A window below the bottom of history (`Handle::present`).
    Present,
    /// A window of the operator (`Handle::sync`), anywhere below the clock: it says nothing of where the history of the
    /// relay begins.
    Sync,
    /// The kinds that joined a list (`Handle::joined`), a revisit too, with the clock at which their lists were read.
    Joined(i64),
}

/// One session while it runs.
struct Running {
    id: SessionId,
    /// `SessionOpen::retries`.
    retries: Option<SessionId>,
    access: Access,
    method: Method,
    filter: Filter,
    /// The `kept` or `skipped` note of the row: the live kinds for a live row, the history kinds for a `req` or `neg`
    /// row, the recovery and the early events of the live socket too. Admission drops a skipped kind in every method,
    /// so a `req` or `neg` row without the note would prove the absence of a kind it never kept
    /// (docs/spec/data.md#presence); and an ephemeral kind kept at `full` or `meta` is skipped in the note of a `req`
    /// or `neg` row, as its history coverage stays unknown (docs/spec/collect.md#levels).
    kinds: Arc<Kinds>,
    /// The list of the kinds of `filter`: the row names it, as its kinds are too many for a row.
    listed: Option<KindList>,
    /// The levels of admission: `Shared::policy`, but in a spot check of the probe, whose copies pass the full
    /// verification whatever their kind (`history::probe`).
    policy: Arc<KindPolicy>,
    /// How a live session started; `None` for `req`.
    start: Option<&'static str>,
    note: Option<Note>,
    /// `SessionEnd::retry`: the row has the key `retry`.
    retry: Option<Retry>,
    /// It goes on with the lists of the sessions before it (`SessionOpen::resumes`): the start of the first of them.
    resumes: Option<i64>,
    /// `SessionEnd::parked`.
    parked: bool,
    /// A message above the message limit came for this session (docs/spec/config.md#event-size): the gap.
    message_limit: bool,
    /// `SessionEnd::cause`.
    cause: Option<String>,
    /// The saturated seconds of a walk inside its written window (docs/spec/collect.md#req-walk).
    saturated: Vec<Gap>,
    /// `SessionEnd::unclaimed`, `SessionEnd::cut`, `SessionEnd::read`.
    unclaimed: Option<Window>,
    cut: Option<Window>,
    read: Option<u64>,
    started_ms: i64,
    window: Window,
    fit: Fit,
    found: u64,
    cost: Cost,
    received: u64,
    invalid: u64,
    /// `neg`: the size of the relay's set for the pieces that it finished.
    remote_ids: u64,
    rejected: BTreeMap<String, u32>,
    /// `Ctx::skips_stored`.
    skips_stored: bool,
    /// The last copy at `skip` that `admit` read for collect, until the caller takes it (`Ctx::skip`).
    skip: Option<Skipped>,
    /// A body fetch: the id of each body that `admit` rejected and that parses as an event, with the `pages` at its
    /// last copy, and whether one counted as `invalid`. A cut answer leaves such an id, so the fetch asks it again and
    /// gets the same body: the first copy of it in a later request counts nothing (docs/spec/collect.md#verification, "The
    /// 1% rule"), but the first one that is invalid. A body that does not parse gives no id: each repeat counts it again in
    /// `rejected`. `None` in every other session.
    bad: Option<HashMap<EventId, (u64, bool)>>,
    /// The clock time at which the last request of this session went out: the probe times its steps from it.
    sent: Option<Duration>,
    /// The same time in Unix milliseconds: the `asked_at` of the ids of a spot check.
    sent_ms: i64,
    /// A history request that got an event ends as answered this long after its send: step 1 of the probe, whose
    /// answer has no end on a relay that sends live events and no `EOSE` (docs/spec/collect.md#class).
    within: Option<Duration>,
    /// How many messages above the message limit the request reads past, one for each event that it asks: a body fetch and
    /// a page. Such a message holds an event that the record does not keep, and the others of the answer come after it.
    past: usize,
    /// A page of a walk: the events of its answer that the record does not keep. `None` outside a page.
    lost: Option<Rejects>,
    /// A history session: it had its `Report::Asked`. `None` in every other session.
    asked: Option<bool>,
    span: Span,
}

impl Running {
    /// Counts the copies, the cost and the rejects of `other`, a request beside the ones of this session.
    fn takes(&mut self, other: Running) {
        self.cost += other.cost;
        self.found = self.found.saturating_add(other.found);
        for (reason, n) in other.rejected {
            let count = self.rejected.entry(reason).or_default();
            *count = count.saturating_add(n);
        }
    }

    /// The end of `within` for the request that went out last.
    fn until(&self) -> Option<Duration> {
        self.within
            .zip(self.sent)
            .map(|(within, sent)| sent + within)
    }

    /// The `filter` column: the members of the filter asked, then the notes.
    fn filter_json(&self) -> String {
        let mut members = match &self.listed {
            Some(list) => {
                let rest = Filter {
                    kinds: None,
                    ..self.filter.clone()
                };
                vec![rest.members(), format!(r#""listed":"{}""#, list.name())]
            }
            None => vec![self.filter.members()],
        };
        members.push(self.kinds.note());
        if let Some(start) = self.start {
            members.push(format!(r#""start":"{start}""#));
        }
        match self.note {
            Some(Note::Revisit) => members.push(r#""revisit":true"#.to_owned()),
            Some(Note::Audit) => members.push(r#""revisit":true,"audit":true"#.to_owned()),
            Some(Note::Present) => members.push(r#""present":true"#.to_owned()),
            Some(Note::Sync) => members.push(r#""sync":true"#.to_owned()),
            Some(Note::Joined(at)) => members.push(format!(r#""revisit":true,"joined":{at}"#)),
            None => {}
        }
        if self.retry.is_some() {
            members.push(r#""retry":true"#.to_owned());
        }
        if let Some(at) = self.resumes {
            members.push(format!(r#""lists_ms":{at}"#));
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

    /// One `EVENT` of this session through `admit` on the verify pool, waited for: the admitted copy with the permit of
    /// its bytes, or why it is none; a copy that is none drops its permit here. `Err(())` when the 1% rule ends the
    /// session. A reject is counted here by its reason, but a copy of a kind at `skip`, which the caller counts
    /// (`skipped`): a walk reads the copies of its boundary second twice and counts each once
    /// (docs/spec/collect.md#req-walk, rule 2). A bad body that a fetch asked again is not counted again (`bad`). The
    /// caller counts an admitted copy in `found` when it keeps it. A copy at `skip` of a stored kind, or of any kind in a
    /// fetch, waits in `skip` with its permit for the caller to report it (`Ctx::skip`): it is parsed again on the
    /// verify pool for it, as `Reject::Skipped` holds no kind and no content.
    async fn admit<R>(
        &mut self,
        r: Received,
        shared: &Shared<R>,
    ) -> Result<Result<(Admitted, Permit), Reject>, ()> {
        self.received += 1;
        let limits = &shared.limits;
        let (policy, fingerprints) = (Arc::clone(&self.policy), Arc::clone(&shared.fingerprints));
        let max_event_size = limits.max_event_size;
        let (skips, fetch) = (self.skips_stored, self.bad.is_some());
        let states = fetch || self.lost.is_some();
        let (r, verdict, event) = shared
            .verify
            .run(move || {
                let verdict = admit(&r, &policy, max_event_size, &*fingerprints);
                let event = match verdict {
                    // A relay can list the ephemeral events of the last minutes in its NIP-77 set, so a fetch asks
                    // for them. Every other ephemeral copy stays here: they come at about 31 M a day.
                    Err(Reject::Skipped { .. }) if skips || fetch => parse(&r.raw)
                        .ok()
                        .map(|p| p.event)
                        .filter(|e| fetch || e.kind.class() != Some(KindClass::Ephemeral)),
                    Err(Reject::Skipped { .. }) | Ok(_) => None,
                    Err(_) if states => parse(&r.raw).ok().map(|p| p.event),
                    Err(_) => None,
                };
                (r, verdict, event)
            })
            .await;
        let reject = match verdict {
            Ok(copy) => return Ok(Ok((copy, r.permit))),
            Err(skip @ Reject::Skipped { .. }) => {
                if let Some(event) = event {
                    self.skip = Some(Skipped {
                        relay: r.relay,
                        session: r.session,
                        event,
                        recv_ms: r.recv_ms,
                        permit: r.permit,
                    });
                }
                return Ok(Err(skip));
            }
            Err(reject) => reject,
        };
        if let Some(lost) = &mut self.lost {
            lost.add(event.as_ref().map(|e| e.created_at));
        }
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
        let key = match reject {
            Reject::TooLarge(kind) => format!("too_large:{}", kind.0),
            other => other.reason().to_owned(),
        };
        *self.rejected.entry(key).or_default() += 1;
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

    /// A copy of a kind at `skip`: counted and dropped (docs/spec/collect.md#verification).
    fn skipped(&mut self) {
        *self.rejected.entry(Reject::SKIPPED.to_owned()).or_default() += 1;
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
    /// The largest page of a walk that starts now: the history pool gets smaller while collect finds relays.
    fn page_max(&self) -> usize {
        let cap = self.pool.size(PoolKind::History);
        page_max(cap, self.shared.limits.page_max)
    }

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

    /// A session that runs and counts from `at` with `access`, with no row of its own yet, no window and no `start`
    /// note; its row notes the kinds of its method (`Running::kinds`).
    fn running(
        &self,
        id: SessionId,
        access: Access,
        method: Method,
        filter: Filter,
        at: i64,
    ) -> Running {
        let span = tracing::info_span!(
            "session",
            id = id.0,
            relay_id = self.relay.0,
            method = method.as_str()
        );
        let kinds = match method {
            Method::Live => Arc::clone(&self.kinds),
            _ => self.history.own(),
        };
        Running {
            id,
            retries: None,
            access,
            method,
            filter,
            kinds,
            listed: None,
            policy: Arc::clone(&self.shared.policy),
            start: None,
            note: None,
            retry: None,
            resumes: None,
            parked: false,
            message_limit: false,
            cause: None,
            saturated: Vec::new(),
            unclaimed: None,
            cut: None,
            read: None,
            started_ms: at,
            window: Window::EMPTY,
            fit: Fit::Cut,
            found: 0,
            cost: Cost::default(),
            received: 0,
            invalid: 0,
            remote_ids: 0,
            rejected: BTreeMap::new(),
            skips_stored: self.skips_stored,
            skip: None,
            bad: None,
            past: 0,
            lost: None,
            sent: None,
            sent_ms: 0,
            within: None,
            asked: None,
            span,
        }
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
            retries: s.retries,
            asked: s.asked != Some(false),
            resumes: s.resumes.is_some(),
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
                messages = s.cost.messages,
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
            asked_from: s.filter.since.unwrap_or(0),
            fit: s.fit,
            window: s.window,
            unclaimed: s.unclaimed,
            cut: s.cut,
            read: s.read,
            started_ms: s.started_ms,
            // A session that got no frame ends at its start when the socket ends at an earlier last frame: it ran
            // for no time, never backwards.
            ended_ms: at.max(s.started_ms),
            found: s.found,
            // `missing` and `unserved` are counts of the ids of the pieces, which collect holds.
            missing: 0,
            remote_ids: s.remote_ids,
            bytes: s.cost.bytes,
            messages: s.cost.messages,
            pages: s.cost.pages,
            rejected: s.rejected,
            unserved: Vec::new(),
            status,
            retry: s.retry,
            asked: s.asked != Some(false),
            gap_from_ms,
            cause: s.cause,
            parked: s.parked,
        })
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

    /// The wait for the slot of one live request to the relay under the ceiling of its host (`Table::request`); a
    /// history request waits in `History::slot`. It holds nothing while it waits: a wait that drops counts no request.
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

    /// Sets `no_live`, for the live part and for the status.
    fn refuses(&self, why: Option<NoLive>) {
        self.note(|s| s.no_live = why);
        self.no_live.send_replace(why);
    }

    /// Whether the relay is known to answer a question that names no id, so that "nothing" is an answer of it.
    fn answers(&self) -> bool {
        self.status.borrow().broad_filters_refused == Some(false)
    }

    /// An event came to a question that names no id. A refusal that a probe found stands until the next one.
    fn gave_event(&self) {
        if self.status.borrow().broad_filters_refused.is_none() {
            self.note(|s| s.broad_filters_refused = Some(false));
        }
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
        kind: Kind,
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

/// The wait for the slot of one request (`Table::request`): `Err` with the pause of the host when it runs.
type SlotWait = Pin<Box<dyn Future<Output = Result<RequestSlot, Pause>> + Send>>;

/// Sends one request, only with the slot that the ceiling of its host gave for it, used up by the send
/// (docs/spec/collect.md#req-walk, rule 6). An actor sends through `Ctx::request`, which counts it. `Err` as `write`.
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
