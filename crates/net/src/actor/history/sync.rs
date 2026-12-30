//! The NIP-77 session of one window (docs/spec/collect.md#nip77, "Windows"), on the history socket of the actor.
//! A `COUNT` sizes each piece of the window before its `NEG-OPEN`; a piece above the largest set the relay serves is
//! cut by its count, and a piece that the relay refuses with `NEG-ERR blocked` is cut by the maximum it names, else
//! halved, down to 1 h. A `blocked` that the relay's own numbers show is not for size is for age: the piece's proven
//! size is at most the maximum the relay names, or at most a set it reconciled in the session, by its `COUNT` before
//! the `NEG-OPEN` and again by a second `COUNT` after the refusal, as the set can grow between the two. A count proves
//! a size only when it is 0 or below another count of the session, since relays cut `COUNT` at a limit that no answer
//! names.
//! A reconciliation keeps its need ids and its have ids in RAM, so it runs only with room for them in the share of the
//! lists (docs/spec/flow.md#neg-lists), waited for with no history permit held (`History::lists`).
//! One whose lists pass that room, or that takes more than `TURN` of the relay's time, is cut as one that the relay
//! refuses for its size. One that the relay does not answer within the silence limit goes on with its newest hour, and
//! the later pieces of the session are at most half as long; an hour without an answer ends the session.
//! Each piece is one reconciliation of `neg::Client`. Its need list goes to collect as `Need`, which takes it whole or
//! not at all (`Sized`): a piece with too many ids is asked again shorter, down to one second. Then come its have list as
//! `Have`, and its bounds, its `COUNT` and the sizes of its lists as `Piece`. Then the session asks the bodies of its ids on
//! the same socket, those that collect names (`Report::Bodies`). When none is left to ask, one `REQ` from the oldest second of
//! the relay's set down says whether the set is all that the relay has there (`History::below`): some relays compare only
//! their newest events. The piece is then finished, or the part of it above that second.
//!
//! A refusal of a `COUNT`, a `NEG-OPEN`, a body request or the dial of the history socket pauses the host
//! (`Ctx::refused`) and ends the session `refused`. At credit 0 the session waits for no credit: a request, a round or an
//! answer past its reservation stops, and the session ends `no_credit` (docs/spec/collect.md#scheduler, "Budget"). Such
//! an end, and a lost socket, covers nothing, but the actor keeps the place that the session had (`Course`): the next one
//! asks what is left of the open piece, with no `COUNT` and no `NEG-OPEN` for it. The session ends `ok` with the stretch
//! of the pieces that it finished: the asked window, or the newest part of it once it had the relay for `Limits::visit`.

use std::collections::VecDeque;
use std::time::Duration;

use bigbrotr_core::permit::Permit;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::verify::{Admitted, Reject};
use bigbrotr_core::{EventId, Kind, Method, SessionId, Window};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Message;

use super::{Answer, Bodies, History, Outcomes, Read, Request};
use crate::actor::{
    BELOW, Fit, HistoryAsks, IdOutcome, Judged, Limits, LocalSet, Missed, Next, Note, Oldest,
    Report, Running, SAMPLE_MAX, Samples, Took, stop_signal, write,
};
use crate::addr::Table;
use crate::dial::{Resolve, Socket};
use crate::msg::{ClientMsg, Filter, RelayMsg};
use crate::neg::{self, Client, ListPermit, Local, NegError, Step};
use crate::refused;
use crate::walk::{EVENT_BYTES_START, Fate, Gap};

/// A piece of at most this many seconds that the relay still refuses for its size ends the session `refused_size`;
/// a cut by count makes no piece shorter.
const HOUR: u64 = 3_600;
/// The most time of the relay that one reconciliation takes, summed over its answers, while others wait for the room
/// that it holds (start value, docs/spec/flow.md#neg-lists).
const TURN: Duration = Duration::from_secs(600);
/// A session that waits for the room of its lists looks this often whether the credit is gone.
const CREDIT_LOOK: Duration = Duration::from_secs(1);
/// The attempts of the need sample: an id not served by the last is not served (docs/spec/collect.md#spot-checks).
const NEED_ATTEMPTS: usize = 3;
/// The reservation of the answers of the three samples: one event of the p95 size per id
/// (docs/spec/collect.md#spot-checks, docs/spec/flow.md#permits, item 3).
const SAMPLE_BYTES: usize = 3 * SAMPLE_MAX * EVENT_BYTES_START;

/// A piece has as many ids without a body as the relay serves in this time (start value).
const PIECE_TIME: Duration = Duration::from_secs(120);
/// The least that it is to have: one request.
const PIECE_LEAST: u64 = 500;
/// A piece that has more than so many times these ids is asked again shorter: its size comes from a `COUNT` and from the
/// piece before it, so it is seldom exact, and a second `NEG-OPEN` costs more than a longer piece (start value).
const PIECE_OVER: u64 = 4;

/// A part of the asked window on `created_at`, with the relay's `COUNT` of it once asked.
#[derive(Clone, Copy, Debug)]
pub(super) struct Piece {
    pub(super) w: Window,
    pub(super) count: Option<Count>,
    /// It is what a piece left from the oldest second of its set down, as no request told whether the relay has more there
    /// (`Below::Unknown`): the ids that the set had in that second, its top one.
    unsure: Option<u64>,
    /// It is what a piece left where nothing says that its set is cut: its length says nothing of the events of the relay,
    /// so it sizes no piece after it (`Sized`).
    rest: bool,
}

impl Piece {
    pub(super) fn of(w: Window) -> Piece {
        Piece {
            w,
            count: None,
            unsure: None,
            rest: false,
        }
    }
}

/// The pieces of a session that it has not asked yet. A stack: the newest is last, so it goes first.
#[derive(Clone, Debug)]
struct Todo {
    pieces: Vec<Piece>,
    /// What the session asks: its range of history, or the newest month of it once the answer did not fit in one list
    /// (docs/spec/collect.md#ranges).
    w: Window,
    /// The window can rise to a month: it is no revisit.
    by_month: bool,
    fit: Fit,
}

impl Todo {
    fn new(w: Window, by_month: bool) -> Todo {
        Todo {
            pieces: vec![Piece::of(w)],
            w,
            by_month,
            fit: Fit::Whole,
        }
    }

    /// The newest month of a range of several months, whole, takes the place of the range: `false` when there is one
    /// month, or a revisit. Such a range is one piece until then, so nothing of it was taken. `fit`: why it falls.
    fn falls(&mut self, fit: Fit) -> bool {
        let month = Partition::of(self.w.t_to.saturating_sub(1)).start();
        if !self.by_month || month <= self.w.t_from {
            return false;
        }
        self.fit = fit;
        self.w.t_from = month;
        self.pieces = vec![Piece::of(self.w)];
        true
    }

    /// `parts` of the piece out, the oldest first, go before the other pieces. The first cut of a range of several
    /// months leaves its newest month alone.
    fn cut(&mut self, parts: Vec<Piece>) {
        if parts.len() > 1 {
            if self.falls(Fit::Cut) {
                return;
            }
            if self.fit == Fit::Whole {
                self.fit = Fit::Cut;
            }
        }
        self.pieces.extend(parts);
    }
}

/// The relay's `COUNT` of a piece.
#[derive(Clone, Copy, Debug)]
pub(super) struct Count {
    n: u64,
    /// NIP-45 marks it `approximate`: it sizes a cut and proves nothing.
    approximate: bool,
}

impl Piece {
    /// The whole hours of the piece, at least 1: the most pieces a cut by count makes of it.
    fn hours(&self) -> u64 {
        (self.length() / HOUR).max(1)
    }

    /// No cut for size makes the piece shorter.
    fn shortest(&self) -> bool {
        self.length() <= HOUR
    }

    /// Its length in seconds.
    fn length(&self) -> u64 {
        self.w.t_to - self.w.t_from
    }

    /// Its newest `length` seconds, at least one, after the rest of it: the stack of the session takes the newest first.
    /// The piece itself when it is no longer.
    fn newest(self, length: u64) -> Vec<Piece> {
        let at = self.w.t_to.saturating_sub(length.max(1));
        if at <= self.w.t_from {
            return vec![self];
        }
        let part = |t_from, t_to| Piece::of(Window { t_from, t_to });
        vec![part(self.w.t_from, at), part(at, self.w.t_to)]
    }

    /// The size of the relay's set in the piece, when its count proves it (docs/spec/collect.md#nip77, "Windows").
    /// A relay cuts `COUNT` at a limit of its own and answers that one number for every set above it, so a count
    /// below `top`, the largest count of the session, is below the limit, and 0 is no limit. A count that none
    /// exceeds can be the limit: it proves nothing.
    fn size(&self, top: u64) -> Option<u64> {
        self.count
            .filter(|c| !c.approximate && (c.n == 0 || c.n < top))
            .map(|c| c.n)
    }

    /// `k` pieces of equal length, the oldest first, so that the stack of the session takes the newest first; none is
    /// empty while `k` is at most the length.
    fn cut(&self, k: u64) -> Vec<Piece> {
        let span = u128::from(self.w.t_to - self.w.t_from);
        let k = u128::from(k).clamp(1, span.max(1));
        let at = |i: u128| self.w.t_from + u64::try_from(span * i / k).unwrap_or(0);
        (0..k)
            .map(|i| {
                Piece::of(Window {
                    t_from: at(i),
                    t_to: at(i + 1),
                })
            })
            .collect()
    }
}

/// `n` × `a` ÷ `b`; `u64::MAX` for a `b` of 0.
fn scaled(n: u64, a: u64, b: u64) -> u64 {
    let of = (u128::from(n) * u128::from(a)).checked_div(u128::from(b));
    of.and_then(|x| u64::try_from(x).ok()).unwrap_or(u64::MAX)
}

/// What sizes the next piece of a session (docs/spec/collect.md#nip77, "Pieces"): the bodies that the relay serves in
/// `PIECE_TIME`, and what the pieces that collect took named.
#[derive(Clone, Copy, Debug)]
struct Sized {
    /// The most ids without a body for which collect has memory.
    room: u64,
    pace: u64,
    /// The need ids of the pieces taken, and those of them without a body.
    named: u64,
    wanted: u64,
    /// The last piece taken: its length and its need ids.
    last: Option<(u64, u64)>,
    /// Twice its length, once, when it named at most half of the ids that it could.
    sparse: Option<u64>,
}

impl Sized {
    fn new(room: u64, first: u64) -> Sized {
        Sized {
            room,
            pace: first,
            named: 0,
            wanted: 0,
            last: None,
            sparse: None,
        }
    }

    /// Collect took a piece of `length` with `named` need ids.
    fn took(&mut self, length: u64, named: u64, took: &Took) {
        let sparse = named.saturating_mul(2) <= self.most();
        self.sparse = sparse.then_some(length.saturating_mul(2));
        self.room = took.room;
        self.named = self.named.saturating_add(named);
        self.wanted = self.wanted.saturating_add(took.wanted);
        self.last = Some((length, named));
    }

    /// The relay served `n` bodies in `time`.
    fn served(&mut self, n: u64, time: Duration) {
        let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        self.pace = scaled(n, ms(PIECE_TIME), ms(time).max(1)).max(PIECE_LEAST);
    }

    /// The ids without a body that the next piece is to have.
    fn bodies(&self) -> u64 {
        self.pace.min(self.room).max(1)
    }

    /// The most that a piece of `length` may have; one second is not cut, but for the memory.
    fn over(&self, length: u64) -> u64 {
        if length <= 1 {
            return u64::MAX;
        }
        self.bodies().saturating_mul(PIECE_OVER)
    }

    /// The need ids of the next piece at the share of missing bodies so far.
    fn at_share(&self) -> u64 {
        scaled(self.bodies(), self.named, self.wanted)
    }

    /// The most ids new here that the next piece may name by its `COUNT`: `bodies` with no body known; after a piece also
    /// twice as many as it named, up to those at the share of missing bodies so far.
    fn most(&self) -> u64 {
        let more = self
            .last
            .map_or(0, |(_, named)| named.saturating_mul(2).min(self.at_share()));
        self.bodies().max(more)
    }

    /// The most length of the next piece on a relay with no `COUNT`, or after a piece without an answer, by the same rule
    /// on the density of the last piece; `None` for no limit.
    fn length(&self) -> Option<u64> {
        let (length, named) = self.last?;
        Some(
            length
                .saturating_mul(2)
                .min(scaled(length, self.at_share(), named))
                .max(1),
        )
    }
}

/// With as many ids in the oldest second of a set, an answer that has just these can be one that the relay cut at a limit of
/// its own: it says nothing (start value).
const SURE: usize = 20;
/// A piece whose set brings fewer ids than this above the second at which it is cut costs more requests than a page of
/// a walk does (start value).
const CUT_LEAST: u64 = 200;
/// After so many of them in one course the relay is not read by its sets.
const CUTS: u32 = 3;
/// After so many questions below its sets in a row that got no answer, the relay gets none in this course: each can cost
/// a connection, and a session has few of them.
const LOST: u32 = 2;

/// The piece whose bodies the session asks: collect took it, and holds its ids.
#[derive(Clone, Debug)]
struct Open {
    w: Window,
    /// The size of the relay's set in it.
    remote: u64,
    /// The `COUNT` of the relay proves that its set is whole.
    whole: bool,
    /// `Piece::unsure` and `Piece::rest`.
    unsure: Option<u64>,
    rest: bool,
    /// The oldest ids of the set: those that the local set holds too, and with `done` those of every id of the piece.
    oldest: Option<Oldest>,
    /// Each id has its body, or its last attempt.
    done: bool,
    /// It was compared again (`Next::Again`), or cannot be.
    compared: bool,
    /// The bodies that came, and the time that they took.
    served: u64,
    time: Duration,
}

/// The place of a NIP-77 session in its window. One that a refusal, credit 0 or a lost socket ends leaves it to the next
/// one: a relay whose pauses come more often than a piece ends still gets to the end
/// (docs/spec/collect.md#nip77, "An open piece").
pub(super) struct Course {
    /// The kinds that its pieces were compared with.
    asks: HistoryAsks,
    todo: Todo,
    /// The pieces that it finished, from the top of its window down.
    stretch: Window,
    open: Option<Open>,
    sized: Sized,
    /// The largest set that the relay serves: strfry's `maxSyncEvents`, until a `NEG-ERR` names a lower one.
    cap: u64,
    /// The relay answers `COUNT`.
    counts: bool,
    /// The largest count, not approximate, that the relay answered.
    top: u64,
    /// The largest set that the relay reconciled.
    served: u64,
    /// No piece is longer than half of one that the relay left without an answer.
    longest: u64,
    /// The size of the relay's set in the pieces that collect took.
    remote_ids: u64,
    /// The pieces whose cut set brought fewer than `CUT_LEAST` ids.
    cuts: u32,
    /// The questions below its sets in a row that the relay left without an answer (`LOST`).
    lost: u32,
    /// The seconds of the stretch in which a set can be cut and no request tells.
    saturated: Vec<Gap>,
    /// The spot checks of the stretch, once collect gave their ids.
    checks: Option<Checks>,
    /// The start of the first session that worked on it, once that has ended.
    started_ms: Option<i64>,
}

impl Course {
    fn new((w, asks): (Window, HistoryAsks), by_month: bool, room: u64, limits: &Limits) -> Course {
        Course {
            asks,
            todo: Todo::new(w, by_month),
            stretch: Window {
                t_from: w.t_to,
                t_to: w.t_to,
            },
            open: None,
            sized: Sized::new(room, limits.piece_first),
            cap: u64::try_from(limits.neg_set_max).unwrap_or(u64::MAX),
            counts: true,
            top: 0,
            served: 0,
            longest: u64::MAX,
            remote_ids: 0,
            cuts: 0,
            lost: 0,
            saturated: Vec::new(),
            checks: None,
            started_ms: None,
        }
    }

    /// It goes on in a session that is asked `w`, whose top can be a later second: up to its own top, and down to the
    /// bottom of `w`, but for the open piece, which it finishes. `None` when `w` does not meet what it has, and when the
    /// session asks other kinds: its row would claim them for pieces that nobody compared with them.
    fn resumed(mut self, w: Window, asks: &HistoryAsks, room: u64) -> Option<Course> {
        let open = self.open.as_ref();
        let at = open.map_or(self.stretch.t_from, |o| o.w.t_from);
        let top = self.stretch.t_to;
        if w.t_from >= top || w.t_to < at || self.asks != *asks {
            return None;
        }
        self.sized.room = room;
        if self.checks.is_some() {
            return Some(self);
        }
        // The relay's answer to a longer range did not fit.
        let least = match self.todo.fit {
            Fit::Whole => w.t_from,
            Fit::Cut | Fit::Silent => w.t_from.max(self.todo.w.t_from),
        };
        let bottom = least.min(at);
        self.todo.pieces.retain(|p| p.w.t_to > bottom);
        match self.todo.pieces.first_mut() {
            // The oldest piece.
            Some(p) if p.w.t_from != bottom => {
                p.w.t_from = bottom;
                p.count = None;
            }
            None if at > bottom => self.todo.pieces.push(Piece::of(Window {
                t_from: bottom,
                t_to: at,
            })),
            _ => {}
        }
        self.todo.w.t_from = bottom;
        Some(self)
    }

    /// The open piece is finished, down to `t_from`.
    fn finished(&mut self, t_from: u64) {
        if let Some(open) = self.open.take() {
            self.stretch.t_from = t_from;
            if open.served > 0 && !open.rest {
                self.sized.served(open.served, open.time);
            }
        }
    }
}

/// The length of the newest part of `p`, a piece of which `room` ids of `ids` find room: that share of it, and at most
/// half of it, so that a set that lies in bursts is not asked again and again a little shorter.
fn shorter(p: &Piece, room: u64, ids: u64) -> u64 {
    scaled(p.length(), room, ids).min(p.length() / 2).max(1)
}

/// How a `COUNT` ended.
enum Counted {
    Of(Count),
    /// No count from this relay: a `CLOSED`, a `NOTICE`, silence, or a `COUNT` that breaks NIP-45. The session goes
    /// on without `COUNT`, with whole pieces and halving.
    Unsupported,
    /// The socket ended before an answer.
    Lost,
    End(Status),
}

/// The spot checks of one session while it asks.
#[derive(Default)]
struct Checks {
    requests: VecDeque<Ids>,
    outcomes: Outcomes,
    /// A have or a held-elsewhere id was served.
    inconsistent: bool,
}

/// The ids of one request of the spot checks: those asked until `NEED_ATTEMPTS` answers served none of them, and those
/// asked once.
#[derive(Default)]
struct Ids {
    need: Vec<EventId>,
    once: Vec<EventId>,
    attempts: usize,
    /// They went out.
    asked: bool,
}

impl Checks {
    /// `given`: the three samples of one month go out in one request, at most `each` ids of a sample. The have and the
    /// held-elsewhere ids of the other months of a range follow, each asked once, `most` a request: all of them, also
    /// after one served, as each month with a served id is asked again alone.
    fn new(given: Samples, each: usize, most: usize) -> Checks {
        let mut need = given.need;
        need.truncate(each);
        let mut once = given.have;
        once.extend(given.elsewhere);
        let more = once.split_off(once.len().min(2 * each));
        let first = Ids {
            need,
            once,
            ..Ids::default()
        };
        let more = more.chunks(most.max(1)).map(|ids| Ids {
            once: ids.to_vec(),
            ..Ids::default()
        });
        Checks {
            requests: std::iter::once(first).chain(more).collect(),
            ..Checks::default()
        }
    }

    /// No session goes on with them: the ids that went out and got no verdict are not checkable.
    fn leaves(&mut self, at: i64) {
        for ids in self.requests.iter_mut().filter(|ids| ids.asked) {
            let left = std::mem::take(&mut ids.need);
            let left = left.into_iter().chain(std::mem::take(&mut ids.once));
            self.outcomes.add(left, IdOutcome::NotCheckable, at);
        }
    }

    /// The need ids that collect names after its sample, `most` a request.
    fn more(&mut self, need: &[EventId], most: usize) {
        self.requests
            .extend(need.chunks(most.max(1)).map(|ids| Ids {
                need: ids.to_vec(),
                ..Ids::default()
            }));
    }
}

/// What the relay has beside the set of a piece, from its oldest second down (`History::below`).
enum Below {
    /// Nothing: the set is whole.
    Nothing,
    /// An event that the set lacks: the `created_at` of the newest one.
    More(u64),
    /// Events that prove nothing alone, down to this second: the set lacks nothing above it.
    Past(u64),
    /// No answer tells: the relay refuses the request, gave none twice in a row, left out ids of its own set, or can have cut
    /// the answer (`SURE`).
    Unknown,
}

/// How the reconciliation of one piece ended.
pub(super) enum Reconciled {
    Done {
        need: Vec<EventId>,
        have: Vec<(EventId, u64)>,
        remote_ids: u64,
        /// The largest `NEG-MSG` payload of the relay, in bytes before hex: the probe measures the frame limit by it.
        largest: u64,
        /// The `NEG-MSG`s of the relay.
        rounds: u32,
        /// The room of the two lists.
        room: ListPermit,
    },
    /// The lists passed their room, or the relay took more than `TURN`: the piece is too large to reconcile here.
    Above,
    /// `NEG-ERR blocked`, with the largest set the relay serves when it names it.
    Blocked(Option<u64>),
    /// Nothing within the silence limit; the socket is gone.
    Silent,
    End(Status),
}

/// The local set of a session, and the window that it holds.
struct Set {
    w: Window,
    ids: Local,
}

impl Set {
    /// The sizes of the two sets of a reconciliation of `w`, whose have list is `have`.
    fn beside(&self, w: Window, remote: u64, have: &[(EventId, u64)]) -> Sizes {
        Sizes {
            remote,
            local: u64::try_from(self.ids.within(w).len()).unwrap_or(u64::MAX),
            oldest: self.ids.oldest_beside(w, have),
        }
    }
}

/// `remote_ids` and `local` of `Report::Need`, and the oldest ids that both sets hold.
struct Sizes {
    remote: u64,
    local: u64,
    oldest: Option<Oldest>,
}

impl<R: Resolve + Send + Sync + 'static> History<R> {
    /// One window of a NIP-77 relay against `local`: its session opens, the pieces are reconciled and their bodies asked,
    /// newest first, as a walk goes back from the end of its window, and the session ends with `remote_ids` summed over
    /// those that collect took. It goes on from the place that the last session of its kind left (`Course::resumed`).
    /// With `Shared::samples` the answers of its samples hold a history permit to the end, but for the waits of
    /// `Standing`; at credit 0 before that permit comes, the session ends `no_credit`.
    pub(super) async fn sync(
        &mut self,
        w: Window,
        session: SessionId,
        local: LocalSet,
        note: Option<Note>,
    ) {
        // The kinds of the history sessions when they are listed (docs/spec/config.md#filters): collect gives a local
        // set of those kinds only, so a local id of another kind is no `have` id.
        let asks = local.asks.unwrap_or_else(|| match note {
            Some(Note::Present) => self.ctx.history.present(),
            _ => self.ctx.history.now(),
        });
        let no_kind = asks.kinds().is_some_and(|k| k.is_empty());
        self.unanswered = false;
        // An audit goes on with nothing and leaves nothing (`Handle::audit`).
        let is_audit = note == Some(Note::Audit);
        let is_history = matches!(note, None | Some(Note::Present | Note::Sync));
        let place = usize::from(!is_history);
        let parked = match is_audit {
            true => None,
            false => self.courses[place].take(),
        };
        let parked = parked.and_then(|c| c.resumed(w, &asks, local.room));
        let resumes = parked.as_ref().and_then(|c| c.started_ms);
        let limits = &self.ctx.shared.limits;
        let mut c = match parked {
            Some(c) => c,
            None => Course::new((w, asks.clone()), is_history, local.room, limits),
        };
        let asked = Window {
            t_from: c.todo.w.t_from,
            t_to: c.stretch.t_to,
        };
        let mut s = self
            .open_window(asked, (session, None), Method::Neg, asks, (note, resumes))
            .await;
        if no_kind {
            // No history kind is kept (each kept kind is ephemeral, or none is): no `COUNT` and no `NEG-OPEN`, as a walk
            // of no kind asks no page (`Walk::new`), since some relays read `"kinds":[]` as every kind. The window holds
            // nothing to ask, so the session covers it, with the note of its kinds, and asks no sample.
            if w.t_from < w.t_to {
                s.window = w;
            }
            let ended = self.ctx.shared.clock.unix_ms();
            self.ctx.end(s, Status::Ok, ended).await;
            return;
        }
        let set = Set {
            w,
            ids: Local::from(local.ids),
        };
        if self.ctx.shared.samples {
            // The answers of the samples are reserved from the start, so the checks go out at credit 0 too, on a socket
            // that needs no dial (docs/spec/collect.md#spot-checks).
            self.samples.bytes = u64::try_from(SAMPLE_BYTES).unwrap_or(u64::MAX);
        }
        let ended = match self.reserve(0).await {
            Err(answer) => Err(unsent(&answer)),
            Ok(_) if c.checks.is_some() => Ok(()),
            Ok(_) => self.pieces(&mut c, &set, &mut s).await,
        };
        self.set_max(self.ctx.shared.limits.message_max);
        // The spot checks take the reservation; every other end gives it back. The local set goes with it: no later
        // step reads it, and the end of the session can wait for room in the channel of collect.
        drop(set);
        let answers = std::mem::take(&mut self.samples).permit;
        let ended = match (ended, answers) {
            (Ok(()), Some(answers)) if !c.stretch.is_empty() => {
                self.spot(&mut c, &mut s, answers).await
            }
            (ended, _) => ended.map(|()| Status::Ok),
        };
        let status = match ended {
            Ok(status) => {
                if status == Status::Ok && !c.stretch.is_empty() {
                    s.window = c.stretch;
                    s.saturated = std::mem::take(&mut c.saturated);
                }
                status
            }
            Err(status) => {
                let goes_on = matches!(
                    status,
                    Status::Refused | Status::NoCredit | Status::Interrupted
                );
                // What a fault of this installation cut is asked again once it is over (`own::Own`), from the top.
                let cut = self.stopping() || self.unanswered || self.ctx.own.fault().is_some();
                s.parked = goes_on && !is_audit && !cut;
                status
            }
        };
        s.remote_ids = c.remote_ids;
        if s.parked {
            c.started_ms.get_or_insert(s.started_ms);
            self.courses[place] = Some(c);
        }
        self.credit(&None);
        let ended = self.ctx.shared.clock.unix_ms();
        self.ctx.end(s, status, ended).await;
    }

    /// The answer of collect on a reply; `Err`: `stop`, or collect ended.
    async fn reply<T>(&mut self, given: oneshot::Receiver<T>) -> Result<T, Status> {
        tokio::select! {
            biased;
            () = stop_signal(&mut self.stopped) => Err(Status::Interrupted),
            given = given => {
                self.unanswered = given.is_err();
                given.map_err(|_| Status::Interrupted)
            }
        }
    }

    /// The pieces that `c` has not finished, the newest first, each sized by the pace of the relay and by its `COUNT`,
    /// reconciled, and its bodies asked: `Course::stretch` is then the stretch of those that it finished, the whole window
    /// when it finished every one. `Err`: the status of a session that covers nothing. An empty window asks nothing.
    async fn pieces(&mut self, c: &mut Course, set: &Set, s: &mut Running) -> Result<(), Status> {
        let mut b = self.bodies_of(s.id, s.asked);
        let started = self.ctx.shared.clock.now();
        let ended = loop {
            s.filter.since = Some(c.todo.w.t_from);
            if c.open.is_none() && (c.todo.pieces.is_empty() || c.todo.w.is_empty()) {
                s.fit = c.todo.fit;
                break Ok(());
            }
            // Until it finished every piece.
            s.fit = match c.todo.fit {
                Fit::Whole => Fit::Cut,
                fit => fit,
            };
            let before = c.stretch;
            if c.open.is_some() {
                b.r.asked = s.asked;
                let done = match self.piece_bodies(c, set, s, &mut b).await {
                    Ok(()) => self.ends_piece(c, set, s, &mut b).await,
                    failed => failed,
                };
                // One subscription at a time on the socket.
                self.unsubscribe(&b.sub).await;
                b.sub = self.sub();
                if let Err(status) = done {
                    break Err(status);
                }
            } else {
                match self.piece(c, set, s).await {
                    Ok(()) => {}
                    // What the session finished above it is covered; the next one starts with it.
                    Err(Status::RefusedSize) if !c.stretch.is_empty() => break Ok(()),
                    Err(status) => break Err(status),
                }
            }
            let turn = self.ctx.shared.clock.now().saturating_sub(started);
            if c.stretch != before
                && turn >= self.ctx.shared.limits.visit
                && !c.todo.pieces.is_empty()
            {
                break Ok(());
            }
        };
        if ended.is_ok() && s.note == Some(Note::Audit) && !c.stretch.is_empty() {
            // The next audit asks what is below, so this one is whole: what it finds gone counts.
            s.filter.since = Some(c.stretch.t_from);
        }
        // The bytes of the bodies are not those of the comparison (docs/spec/data.md#session-bytes).
        b.r.cost = Default::default();
        s.takes(b.r);
        ended
    }

    /// The bodies of the open piece: collect names the ids of each request, until none is left
    /// (`Report::Bodies`). `Err`: another end of the session, once collect has what came of the last request.
    async fn piece_bodies(
        &mut self,
        c: &mut Course,
        set: &Set,
        s: &mut Running,
        b: &mut Bodies,
    ) -> Result<(), Status> {
        self.set_max(self.ctx.shared.limits.message_max);
        let mut asked: Option<Missed> = None;
        while let Some(open) = c.open.as_ref().filter(|open| !open.done) {
            let compared = open.compared;
            let (reply, next) = oneshot::channel();
            let bodies = Report::Bodies {
                session: s.id,
                asked: asked.take(),
                compared,
                reply,
            };
            self.ctx.report(bodies).await;
            let ids = match self.reply(next).await? {
                Next::Ask(ids) => ids,
                Next::Again => {
                    self.compare_again(c, set, s).await?;
                    self.set_max(self.ctx.shared.limits.message_max);
                    continue;
                }
                Next::Done(oldest) => {
                    if let Some(open) = c.open.as_mut() {
                        if let Some(Oldest { at, ids }) = oldest {
                            ids.into_iter()
                                .for_each(|id| Oldest::holds(&mut open.oldest, at, id));
                        }
                        open.done = true;
                    }
                    break;
                }
                Next::Listed => {
                    if let Some(open) = c.open.as_mut() {
                        (open.done, open.whole) = (true, true);
                    }
                    break;
                }
            };
            let n = u64::try_from(ids.len()).unwrap_or(u64::MAX);
            let clock = self.ctx.shared.clock.clone();
            let before = clock.now();
            let came = self.bodies(ids, b).await;
            s.asked = b.r.asked;
            let left = came.of.missed.len() + came.of.unsent.len();
            let served = n.saturating_sub(u64::try_from(left).unwrap_or(u64::MAX));
            if let Some(open) = c.open.as_mut() {
                open.served = open.served.saturating_add(served);
                open.time += clock.now().saturating_sub(before);
            }
            // A lost socket ends no session while the relay has a new connection for it: each answer of a relay that
            // closes after it brings bodies.
            let lost = came.end == Some(Status::Interrupted) && came.of.unsent.is_empty();
            match came.end {
                Some(status) if !lost || self.stopping() => {
                    let (reply, closed) = oneshot::channel();
                    drop(closed);
                    let bodies = Report::Bodies {
                        session: s.id,
                        asked: Some(came.of),
                        compared,
                        reply,
                    };
                    self.ctx.report(bodies).await;
                    return Err(status);
                }
                _ => asked = Some(came.of),
            }
        }
        Ok(())
    }

    /// The open piece compared again: collect gets the need list as that of the piece. It is not compared a third time,
    /// also when this one gave no list, or the local set of the session does not hold all of the piece.
    async fn compare_again(
        &mut self,
        c: &mut Course,
        set: &Set,
        s: &mut Running,
    ) -> Result<(), Status> {
        let Some(open) = c.open.as_mut() else {
            return Ok(());
        };
        let w = open.w;
        if set.w.t_from <= w.t_from {
            match self.reconcile(&Piece::of(w), &set.ids, s).await {
                Reconciled::Done {
                    need,
                    have,
                    remote_ids,
                    room,
                    ..
                } => {
                    let sizes = set.beside(w, remote_ids, &have);
                    self.need(s.id, (w, sizes), need, u64::MAX, room).await?;
                }
                Reconciled::End(status) => return Err(status),
                Reconciled::Above | Reconciled::Blocked(_) | Reconciled::Silent => {}
            }
        }
        if let Some(open) = c.open.as_mut() {
            open.compared = true;
        }
        Ok(())
    }

    /// The end of the open piece of `c`, whose ids came: it is finished whole when the relay has nothing there that its set
    /// lacks. Else the set was cut, or nobody knows, and the next piece is what lies from its oldest second down, as a set
    /// that is cut can lack ids of that second too. A second that no request and no set tells whole is passed over: the row
    /// claims nothing there, and the next piece ends below it. So each one is shorter than the last, however many events a
    /// second has (docs/spec/collect.md#neg-cut).
    async fn ends_piece(
        &mut self,
        c: &mut Course,
        set: &Set,
        s: &mut Running,
        b: &mut Bodies,
    ) -> Result<(), Status> {
        let Some(open) = c.open.as_ref() else {
            return Ok(());
        };
        let (w, remote, whole, unsure) = (open.w, open.remote, open.whole, open.unsure);
        let top = w.t_to.saturating_sub(1);
        let oldest = open.oldest.clone();
        let full = oldest.as_ref().filter(|o| o.is_full()).map(|o| o.at);
        // A set that was cut above it had room for more ids of that second than these.
        let told = unsure.is_some_and(|ids| remote <= ids);
        let below = match whole || told {
            true => Below::Nothing,
            false => {
                let below = self.below(w, oldest.as_ref(), &mut c.lost, s, b);
                below.await?
            }
        };
        let past = matches!(below, Below::Past(_));
        // The second at which the set is cut, or can be; and whether the relay said so.
        let (at, cut) = match (&below, &oldest) {
            (Below::More(newest), None) => (*newest, true),
            (Below::More(_), Some(o)) => (o.at, true),
            (Below::Past(second), _) => (*second, false),
            (Below::Unknown, Some(o)) => (o.at, false),
            // The relay lists nothing, and no answer speaks against it.
            (Below::Unknown, None) | (Below::Nothing, _) => {
                if let Some(second) = full.filter(|_| !whole) {
                    self.passes(c, s.id, second, set).await;
                }
                c.finished(w.t_from);
                return Ok(());
            }
        };
        let passes = at == top || full.is_some_and(|second| second == at);
        if let Some(second) = full.filter(|second| *second != at) {
            self.passes(c, s.id, second, set).await;
        }
        let there = oldest.as_ref().filter(|o| o.at == at);
        let ids = there.map_or(0, Oldest::len);
        // The ids that the next piece names again.
        let again = if passes { 0 } else { ids };
        let above = remote.saturating_sub(again);
        if above < CUT_LEAST && !past && (cut || unsure.is_some()) {
            c.cuts += 1;
            tracing::debug!(
                relay_id = self.ctx.relay.0,
                session = s.id.0,
                at,
                ids = remote,
                cuts = c.cuts,
                "the relay has more than its NIP-77 set lists"
            );
            if c.cuts >= CUTS {
                return Err(Status::Inconsistent);
            }
        }
        let rest = Window {
            t_from: w.t_from,
            t_to: if passes { at } else { at + 1 },
        };
        let unsaid = Window {
            t_to: at + 1,
            ..rest
        };
        self.unsaid(s.id, unsaid, again, set).await;
        if passes {
            c.saturated.push(Gap::whole(at));
        }
        c.remote_ids = c.remote_ids.saturating_sub(again);
        c.finished(rest.t_to);
        if !rest.is_empty() {
            c.todo.pieces.push(Piece {
                unsure: (!cut && !past && !passes).then_some(ids),
                rest: !cut,
                ..Piece::of(rest)
            });
        }
        Ok(())
    }

    /// The row of the session `session` claims nothing in `second`.
    async fn passes(&self, c: &mut Course, session: SessionId, second: u64, set: &Set) {
        c.saturated.push(Gap::whole(second));
        let second = Window {
            t_from: second,
            t_to: second + 1,
        };
        self.unsaid(session, second, 0, set).await;
    }

    /// Tells collect that the lists of the last piece say nothing of `window`; the relay's set names `ids` of it again.
    async fn unsaid(&self, session: SessionId, window: Window, ids: u64, set: &Set) {
        let cut = Report::Cut {
            session,
            window,
            ids,
            local: u64::try_from(set.ids.within(window).len()).unwrap_or(u64::MAX),
        };
        self.ctx.report(cut).await;
    }

    /// Asks the relay what it has in `w` from the `oldest` second of its set down, by one request beside that set: `BELOW`
    /// events more than the ids of that second. It goes out as a request for bodies does. `Err`: the session ends, and the
    /// next one asks again.
    async fn below(
        &mut self,
        w: Window,
        oldest: Option<&Oldest>,
        lost: &mut u32,
        s: &mut Running,
        b: &mut Bodies,
    ) -> Result<Below, Status> {
        // One page does not hold a full second: it asks below it.
        let there = oldest.filter(|o| !o.is_full());
        let until = match oldest {
            Some(o) if o.is_full() => o.at.saturating_sub(1),
            Some(o) => o.at,
            None => w.t_to - 1,
        };
        if until < w.t_from {
            return Ok(Below::Nothing);
        }
        let ids = there.map_or(0, |o| o.ids.len());
        let limit = BELOW + ids;
        let filter = Filter {
            kinds: s.kinds.asked(),
            since: Some(w.t_from),
            until: Some(until),
            limit: Some(u32::try_from(limit).unwrap_or(u32::MAX)),
        };
        let claimed = s.kinds.skipped();
        let claims =
            |k: Kind| !k.is_restricted() && !claimed.iter().any(|kinds| kinds.contains(&k.0));
        self.set_max(self.ctx.shared.limits.message_max);
        loop {
            if *lost >= LOST {
                return Ok(Below::Unknown);
            }
            if self.paused() {
                return Err(Status::Refused);
            }
            let reserve = self.reserve(limit.saturating_mul(EVENT_BYTES_START)).await;
            let mut reserve = Some(reserve.map_err(|answer| unsent(&answer))?);
            // The ids of the oldest second that did not come again; the newest event that the set lacks; the oldest and the
            // number of those that prove nothing; whether others came, of which no time is known.
            let mut left = there.map(|o| o.ids.clone()).unwrap_or_default();
            let (mut more, mut others) = (None, false);
            let (mut low, mut n) = (None, 0);
            b.r.past = limit;
            let filter = filter.clone();
            let answer = self
                .ask(
                    |sub| ClientMsg::Req { sub, filter },
                    &mut b.sub,
                    &mut b.r,
                    &mut reserve,
                    |copy| {
                        let mut nothing = |at: u64| {
                            low = Some(low.map_or(at, |low: u64| low.min(at)));
                            n += 1;
                        };
                        let event = match copy.map(Admitted::event) {
                            Ok(event) => event,
                            Err(Reject::Skipped { id, created_at }) => {
                                if !left.remove(&id) && (w.t_from..=until).contains(&created_at) {
                                    nothing(created_at);
                                }
                                return Fate::Seen;
                            }
                            Err(_) => {
                                others = true;
                                return Fate::Seen;
                            }
                        };
                        let at = event.created_at;
                        if !(w.t_from..=until).contains(&at) {
                            others = true;
                            return Fate::Out;
                        }
                        if there.is_some_and(|o| o.ids.contains(&event.id)) {
                            left.remove(&event.id);
                            return Fate::Seen;
                        }
                        if claims(event.kind) {
                            more = more.max(Some(at));
                        } else {
                            nothing(at);
                        }
                        Fate::New
                    },
                )
                .await;
            s.asked = b.r.asked;
            others |= b.r.past < limit;
            if more.is_some() || matches!(answer, Answer::Eose | Answer::Closed(_)) {
                *lost = 0;
            }
            if let Some(newest) = more {
                return Ok(Below::More(newest));
            }
            return match answer {
                Answer::Eose if left.is_empty() && !others => Ok(match low {
                    _ if ids + n < SURE => Below::Nothing,
                    Some(second) => Below::Past(second),
                    None => Below::Unknown,
                }),
                Answer::Eose | Answer::Closed(_) => Ok(Below::Unknown),
                Answer::Lost if self.stopping() => Err(Status::Interrupted),
                // Also over a session: the next one goes on with the count.
                Answer::Lost => {
                    *lost += 1;
                    continue;
                }
                Answer::Violation => Err(Status::Violation),
                Answer::Budget => Err(Status::NoCredit),
                other => Err(unsent(&other)),
            };
        }
    }

    /// Gives collect the need list of the piece `window`, and gets its answer.
    async fn need(
        &mut self,
        session: SessionId,
        (window, of): (Window, Sizes),
        ids: Vec<EventId>,
        most: u64,
        room: ListPermit,
    ) -> Result<Took, Status> {
        let (reply, took) = oneshot::channel();
        let list = Report::Need {
            session,
            window,
            remote_ids: of.remote,
            local: of.local,
            shared: of.oldest.map(|o| o.at),
            ids,
            most,
            room,
            reply,
        };
        self.ctx.report(list).await;
        self.reply(took).await
    }

    /// The next piece of `c`: its `COUNT`, then its reconciliation, then its lists to collect. It is the open one when
    /// collect took it; else it stays the next one, or parts of it do.
    async fn piece(&mut self, c: &mut Course, set: &Set, s: &mut Running) -> Result<(), Status> {
        let Some(mut p) = c.todo.pieces.pop() else {
            return Ok(());
        };
        // The most ids that the two lists of a piece keep before the piece is cut.
        let kept = u64::try_from(self.kept().0.max(1)).unwrap_or(u64::MAX);
        // After a silence the pieces grow from the hour that follows it, also with `COUNT`: at most one more silence
        // finds the length that the relay serves, and the session fits the connections that history has in a row.
        let grows = !c.counts || c.longest < u64::MAX;
        let by_pace = if grows { c.sized.length() } else { None };
        let length = by_pace.map_or(c.longest, |l| l.min(c.longest));
        if p.length() > length {
            c.todo.cut(p.newest(length));
            return Ok(());
        }
        if c.counts && p.count.is_none() {
            let counted = self.count(&p, Some(s)).await;
            // It stays the next one, whatever ends the session here.
            let Counted::Of(n) = counted else {
                c.todo.pieces.push(p);
                return match counted {
                    Counted::Unsupported => {
                        c.counts = false;
                        Ok(())
                    }
                    Counted::End(status) => Err(status),
                    _ => Err(Status::Interrupted),
                };
            };
            p.count = Some(n);
            if !n.approximate {
                c.top = c.top.max(n.n);
                self.counted = self.counted.max(n.n);
            }
            // The ids that only the relay can have, at least: they come as need ids, and what the lists cannot keep, or
            // the relay does not serve soon, is cut before its first round.
            let ours = u64::try_from(set.ids.within(p.w).len()).unwrap_or(u64::MAX);
            let new = n.n.saturating_sub(ours);
            let k = n.n.div_ceil(c.cap).max(new.div_ceil(kept)).min(p.hours());
            let most = c.sized.most();
            let length = if new > most {
                // The events of the last weeks are here already on many relays: by the share alone each piece of those
                // weeks would be as short as one that is full.
                let sparse = c.sized.sparse.take().unwrap_or(0);
                shorter(&p, most, new).max(sparse.min(p.length() / 2))
            } else {
                u64::MAX
            };
            if length < p.length() / k.max(1) {
                c.todo.cut(p.newest(length));
                return Ok(());
            }
            if k > 1 {
                c.todo.cut(p.cut(k));
                return Ok(());
            }
        }
        match self.reconcile(&p, &set.ids, s).await {
            Reconciled::Done {
                need,
                have,
                remote_ids,
                room,
                ..
            } => {
                let sizes = set.beside(p.w, remote_ids, &have);
                self.lists_of(c, p, (need, have), (sizes, room), s).await
            }
            // A range of several months: the relay is asked its newest month before it is taken at its word.
            Reconciled::Blocked(_) | Reconciled::Above if c.todo.falls(Fit::Cut) => {
                note(&p, "months");
                Ok(())
            }
            Reconciled::Silent if c.todo.falls(Fit::Silent) => {
                note(&p, "silence");
                Ok(())
            }
            Reconciled::Blocked(max) => self.blocked(c, p, max, s).await,
            Reconciled::Above if p.shortest() => Err(Status::RefusedSize),
            Reconciled::Above => {
                note(&p, "lists");
                c.todo.cut(p.cut(2));
                Ok(())
            }
            // The relay needs longer than the silence limit for so large a set, or it is down: its newest hour
            // tells which, at the cost of one more silence.
            Reconciled::Silent => {
                note(&p, "silence");
                let shortest = p.shortest();
                c.longest = (p.length() / 2).max(HOUR);
                c.todo.cut(p.newest(HOUR));
                if shortest {
                    Err(Status::Interrupted)
                } else {
                    Ok(())
                }
            }
            Reconciled::End(status) => {
                c.todo.pieces.push(p);
                Err(status)
            }
        }
    }

    /// The lists of the reconciled piece `p` go to collect.
    async fn lists_of(
        &mut self,
        c: &mut Course,
        p: Piece,
        (need, have): (Vec<EventId>, Vec<(EventId, u64)>),
        (sizes, mut room): (Sizes, ListPermit),
        s: &mut Running,
    ) -> Result<(), Status> {
        let remote_ids = sizes.remote;
        let oldest = sizes.oldest.clone();
        let named = u64::try_from(need.len()).unwrap_or(u64::MAX);
        let piece = Report::Piece {
            session: s.id,
            window: p.w,
            count: p.count.map(|c| c.n),
            need: named,
            have: u64::try_from(have.len()).unwrap_or(u64::MAX),
        };
        let of_need = room.split(need.len());
        let of_have = room.split(have.len());
        // What the lists did not fill goes back before the reports, which can wait for collect.
        drop(room);
        c.served = c.served.max(remote_ids);
        let over = c.sized.over(p.length());
        let list = self.need(s.id, (p.w, sizes), need, over, of_need);
        let took = match list.await {
            Ok(took) => took,
            Err(status) => {
                c.todo.pieces.push(p);
                return Err(status);
            }
        };
        if !took.taken {
            // A second is not cut: the window goes to pages (docs/spec/collect.md#nip77, "Pieces").
            if p.length() == 1 {
                return Err(Status::RefusedSize);
            }
            c.sized.room = took.room;
            let length = shorter(&p, c.sized.bodies(), took.wanted);
            c.todo.cut(p.newest(length));
            return Ok(());
        }
        if !have.is_empty() {
            let list = Report::Have {
                session: s.id,
                ids: have,
                room: of_have,
            };
            self.ctx.report(list).await;
        }
        self.ctx.report(piece).await;
        c.remote_ids = c.remote_ids.saturating_add(remote_ids);
        if p.rest {
            c.sized.room = took.room;
        } else {
            c.sized.took(p.length(), named, &took);
        }
        c.open = Some(Open {
            w: p.w,
            remote: remote_ids,
            // A count that the set does not have is of another time, or wrong.
            whole: p.size(self.counted) == Some(remote_ids),
            unsure: p.unsure,
            rest: p.rest,
            oldest,
            done: false,
            compared: false,
            served: 0,
            time: Duration::ZERO,
        });
        Ok(())
    }

    /// The relay refused the piece `p` for its size, or for its age: `max` is the largest set that it serves, when it
    /// names it.
    async fn blocked(
        &mut self,
        c: &mut Course,
        mut p: Piece,
        max: Option<u64>,
        s: &mut Running,
    ) -> Result<(), Status> {
        // The relay's own numbers rule out the size: the refusal is for the age of the window. It needs
        // proof, since `refused_age` asks nothing further back. An empty piece is at most `served`.
        let served = c.served;
        let age = |p: &Piece, top: u64| {
            p.size(top)
                .is_some_and(|n| n <= served || max.is_some_and(|m| n <= m))
        };
        if age(&p, c.top) {
            // The set can grow past the proof between its `COUNT` and its `NEG-OPEN`: its count of now
            // must prove it again. One request, at the end of the session.
            match self.count(&p, Some(s)).await {
                Counted::Of(n) => {
                    p.count = Some(n);
                    if !n.approximate {
                        c.top = c.top.max(n.n);
                    }
                    if age(&p, c.top) {
                        return Err(Status::RefusedAge);
                    }
                }
                // No count now: no proof, and the piece is cut as one refused for its size.
                Counted::Unsupported => c.counts = false,
                Counted::Lost => {
                    c.todo.pieces.push(p);
                    return Err(Status::Interrupted);
                }
                Counted::End(status) => {
                    c.todo.pieces.push(p);
                    return Err(status);
                }
            }
        }
        if p.shortest() {
            return Err(Status::RefusedSize);
        }
        if let Some(m) = max {
            c.cap = c.cap.min(m.max(1));
        }
        let k = match (p.count, max) {
            (Some(n), Some(_)) => n.n.div_ceil(c.cap).min(p.hours()).max(2),
            _ => 2,
        };
        note(&p, "blocked");
        c.todo.cut(p.cut(k));
        Ok(())
    }

    /// The relay's `COUNT` of `w` for `Handle::count`: `reply` drops when the request did not go out or was refused.
    pub(super) async fn count_of(&mut self, w: Window, reply: oneshot::Sender<Option<u64>>) {
        let counted = self.count(&Piece::of(w), None).await;
        self.set_max(self.ctx.shared.limits.message_max);
        let _ = match counted {
            Counted::Of(c) => reply.send(Some(c.n)),
            Counted::Unsupported | Counted::Lost => reply.send(None),
            Counted::End(_) => return,
        };
    }

    /// The relay's `COUNT` of the piece, inside the host ceiling, for the NIP-77 session `s`; with none, its messages
    /// count in the next session.
    async fn count(&mut self, p: &Piece, mut s: Option<&mut Running>) -> Counted {
        if let Err(status) = self.may_ask() {
            return Counted::End(status);
        }
        let sub = self.sub().id;
        let msg = ClientMsg::Count {
            sub: sub.clone(),
            filter: Filter {
                kinds: (s.as_ref())
                    .map_or_else(|| self.ctx.history.now().kinds(), |s| s.kinds.asked()),
                since: Some(p.w.t_from),
                until: Some(p.w.t_to - 1),
                limit: None,
            },
        };
        let method = s.as_ref().map_or(Method::Req, |s| s.method);
        let mut socket = match self
            .request(msg.encode(), method, s.as_deref_mut(), &mut None)
            .await
        {
            Ok(socket) => socket,
            Err(status) => return Counted::End(status),
        };
        let mut deadline = self.deadline();
        let mut none = None;
        loop {
            let read = self
                .read(&mut socket, s.as_deref_mut(), &mut none, &mut deadline)
                .await;
            let (text, _permit) = match read {
                Read::Text(text, permit, _) => (text, permit),
                Read::Silent => {
                    // The socket is sound: the relay only does not answer `COUNT`.
                    self.keep(socket);
                    return Counted::Unsupported;
                }
                // At credit 0 the answer does not wait for credit, and the socket drops with it.
                Read::NoCredit => return Counted::End(Status::NoCredit),
                Read::Closed | Read::Limit => return Counted::Lost,
                Read::Stopped => return Counted::End(Status::Interrupted),
                Read::Unsent(answer) => return Counted::End(unsent(&answer)),
            };
            let answer = match RelayMsg::parse_neg(&text) {
                Ok(RelayMsg::Count {
                    sub: of,
                    count,
                    approximate,
                }) if of == sub => Counted::Of(Count {
                    n: count,
                    approximate,
                }),
                // A refusal pauses the host (docs/spec/collect.md#backoff); any other `CLOSED` or `NOTICE` makes a
                // relay without `COUNT`.
                Ok(RelayMsg::Closed {
                    sub: of,
                    message,
                    params,
                }) if of == sub => {
                    let answer = refused::Answer::Closed {
                        message: &message,
                        params: params.as_deref(),
                    };
                    if self.ctx.refused(&answer).await {
                        Counted::End(Status::Refused)
                    } else {
                        Counted::Unsupported
                    }
                }
                // The `COUNT` has no other answer yet: its answer ends this read.
                Ok(RelayMsg::Notice { message }) => {
                    let answer = refused::Answer::Notice {
                        text: &message,
                        answered: false,
                    };
                    if self.ctx.refused(&answer).await {
                        Counted::End(Status::Refused)
                    } else {
                        Counted::Unsupported
                    }
                }
                // A `COUNT` or a `NOTICE` that is not of its shape is still the answer.
                Err(_) if matches!(RelayMsg::kind(&text).as_deref(), Some("COUNT" | "NOTICE")) => {
                    Counted::Unsupported
                }
                // A late frame of an earlier request.
                _ => continue,
            };
            self.keep(socket);
            return answer;
        }
    }

    /// The most ids that the lists of a reconciliation keep before its piece is cut, and at 1 h, where no cut is left:
    /// there the largest set of a window, or the whole share.
    fn kept(&self) -> (usize, usize) {
        let limits = &self.ctx.shared.limits;
        let most = limits.neg_set_max.min(self.ctx.shared.lists.ids());
        (limits.neg_kept_max.min(most), most)
    }

    /// Room for `ids` ids in the share of the lists, behind the sessions that wait already. A session that waits holds
    /// no history permit, so the one with the room gets the permits of its rounds. The history socket is read
    /// meanwhile, each frame with a permit of its own bytes that goes with it: the relay gets its pongs and keeps the
    /// socket open. One that the relay closes is gone, and the session keeps its place. `Err`: `no_credit` at credit 0,
    /// `interrupted` at `stop`.
    async fn lists(&mut self, ids: usize, s: &mut Running) -> Result<ListPermit, Status> {
        let lists = self.ctx.shared.lists.clone();
        if let Some(room) = lists.try_take(ids) {
            return Ok(room);
        }
        // Set aside for the wait: `Ctx::take` takes the reservation of the samples again with each frame.
        let samples = std::mem::take(&mut self.samples).bytes;
        self.credit(&None);
        let clock = self.ctx.shared.clock.clone();
        let mut socket = self.socket.take();
        let turn = lists.take(ids);
        tokio::pin!(turn);
        let got = loop {
            let mut look = clock.now() + CREDIT_LOOK;
            let read = async {
                match socket.as_mut() {
                    Some(socket) => self.read(socket, Some(s), &mut None, &mut look).await,
                    None => tokio::select! {
                        biased;
                        () = stop_signal(&mut self.stopped) => Read::Stopped,
                        () = clock.sleep(CREDIT_LOOK) => Read::Silent,
                    },
                }
            };
            let read = tokio::select! {
                biased;
                room = &mut turn => break Ok(room),
                read = read => read,
            };
            match read {
                Read::Stopped => return Err(Status::Interrupted),
                // No request is out, so none goes out again.
                Read::Closed | Read::Limit | Read::Unsent(_) => socket = None,
                // A late frame of an earlier request, or none.
                Read::Text(..) | Read::Silent | Read::NoCredit => {}
            }
            if self.ctx.pool.credit().get() == 0 {
                break Err(Status::NoCredit);
            }
        };
        self.samples.bytes = samples;
        if let Some(socket) = socket {
            self.keep(socket);
        }
        got
    }

    /// The history socket and the room for the lists of a reconciliation of `ids` ids. The dial comes first and holds
    /// nothing, as it can wait for a connection (`History::open`), and so does the wait for the ceiling of the host and for a
    /// hold of collect. The slot itself comes with the request, after the room: it counts the request at the time that
    /// it is given. When the relay closed the socket while the session waited for our room, one more dial goes out with
    /// the room in hand, so the wait was not for nothing, for at most the time of an answer.
    async fn room(&mut self, ids: usize, s: &mut Running) -> Result<ListPermit, Status> {
        let socket = self
            .open(Some(s), &mut None)
            .await
            .map_err(|a| unsent(&a))?;
        self.keep(socket);
        let free = self.unheld(Table::history_request_room).await;
        free.ok_or(Status::Interrupted)?;
        // The pause of the host, or credit 0, that came during the wait.
        self.may_ask()?;
        let room = self.lists(ids, s).await?;
        if self.socket.is_none() {
            let (clock, silent) = (self.ctx.shared.clock.clone(), self.ctx.silent());
            let socket = tokio::select! {
                biased;
                socket = self.dial() => socket.map_err(|a| unsent(&a))?,
                () = clock.sleep(silent) => return Err(Status::Interrupted),
            };
            self.keep(socket);
        }
        Ok(room)
    }

    /// The reconciliation of the piece against the local ids inside it. One whose lists pass `neg_kept_max` is
    /// `Above`; at 1 h, where no cut makes it smaller, it runs once more with all the room that it can get.
    pub(super) async fn reconcile(
        &mut self,
        p: &Piece,
        local: &Local,
        s: &mut Running,
    ) -> Reconciled {
        let (kept, most) = self.kept();
        match self.rounds(p, local, s, kept).await {
            Reconciled::Above if p.shortest() && kept < most => {
                self.rounds(p, local, s, most).await
            }
            reconciled => reconciled,
        }
    }

    /// One reconciliation of the piece whose lists keep at most `kept` ids. Its `NEG-OPEN` counts in the host ceiling,
    /// its `NEG-MSG` rounds do not; each goes out with the permit for its answer: twice the last answer, at most
    /// the NIP-77 message limit (docs/spec/flow.md#permits, item 3). At credit 0 that permit does not come, and an
    /// answer past it is not read: `no_credit`.
    async fn rounds(
        &mut self,
        p: &Piece,
        local: &Local,
        s: &mut Running,
        kept: usize,
    ) -> Reconciled {
        if let Err(status) = self.may_ask() {
            return Reconciled::End(status);
        }
        // Held to the end of the reconciliation, whatever ends it.
        let room = match self.room(kept, s).await {
            Ok(room) => room,
            Err(status) => return Reconciled::End(status),
        };
        let kept = kept.min(room.ids());
        // A frame goes out as hex: two bytes for each of its own.
        let frame = self.frame_limit.min(self.ctx.message_room() / 2);
        let Ok(mut client) = Client::new(p.w, local.clone(), frame, kept) else {
            return Reconciled::End(Status::Interrupted);
        };
        let sub = client.sub().to_owned();
        let most = self.ctx.shared.limits.neg_message_max;
        let mut reserve = match self.reserve(most).await {
            Ok(permit) => Some(permit),
            Err(answer) => return Reconciled::End(unsent(&answer)),
        };
        let open = client.open(s.kinds.asked()).encode();
        let mut socket = match self.request(open, Method::Neg, Some(s), &mut reserve).await {
            Ok(socket) => socket,
            Err(status) => return Reconciled::End(status),
        };
        // No frame of the relay came since our last NIP-77 frame: a close or a `NOTICE` now answers that frame.
        let mut fresh = true;
        // A frame of the reconciliation came: the `NEG-OPEN`, the request, is answered, so a `NOTICE` refuses nothing.
        let mut answered = false;
        let mut deadline = self.deadline();
        let mut largest = 0;
        let mut rounds = 0u32;
        // The time that the relay took for its answers.
        let mut turn = Duration::ZERO;
        loop {
            let (text, frame) = match self
                .read(&mut socket, Some(s), &mut reserve, &mut deadline)
                .await
            {
                Read::Text(text, permit, _) => (text, permit),
                Read::Closed => {
                    if fresh {
                        self.halve();
                    }
                    return Reconciled::End(Status::Interrupted);
                }
                Read::Silent => {
                    self.ctx.silence();
                    return Reconciled::Silent;
                }
                // At credit 0 a frame past the reservation is not read, and the socket drops with it.
                Read::NoCredit => return Reconciled::End(Status::NoCredit),
                Read::Unsent(answer) => return Reconciled::End(unsent(&answer)),
                Read::Limit | Read::Stopped => {
                    return Reconciled::End(Status::Interrupted);
                }
            };
            let answers = std::mem::replace(&mut fresh, false);
            let msg = match RelayMsg::parse_neg(&text).map_err(|_| RelayMsg::kind(&text)) {
                Ok(msg @ (RelayMsg::NegMsg { .. } | RelayMsg::NegErr { .. })) => msg,
                Ok(RelayMsg::Notice { message }) => {
                    // A `NOTICE` of the refused class while the `NEG-OPEN` waits refuses it
                    // (docs/spec/collect.md#backoff, rule 5): the relay may still hold the reconciliation, so it is
                    // closed. A refusal says nothing of the frame size, so it leaves the frame limit.
                    let answer = refused::Answer::Notice {
                        text: &message,
                        answered,
                    };
                    if self.ctx.refused(&answer).await {
                        self.neg_close(socket, &sub).await;
                        return Reconciled::End(Status::Refused);
                    }
                    if answers {
                        self.halve();
                    }
                    continue;
                }
                // Its subscription is unread: the frame of a reconciliation that cannot go on.
                Err(Some(kind)) if kind == "NEG-MSG" || kind == "NEG-ERR" => {
                    self.neg_close(socket, &sub).await;
                    return Reconciled::End(Status::Interrupted);
                }
                // A `NOTICE` that is not of its shape refuses nothing.
                Err(Some(kind)) if kind == "NOTICE" => {
                    if answers {
                        self.halve();
                    }
                    continue;
                }
                // A late frame of an earlier request.
                _ => continue,
            };
            match &msg {
                RelayMsg::NegMsg { sub: of, payload } if *of == sub => {
                    largest = largest.max(u64::try_from(payload.len()).unwrap_or(u64::MAX));
                    rounds = rounds.saturating_add(1);
                    s.cost.pages += 1;
                }
                RelayMsg::NegErr { sub: of, .. } if *of == sub => {}
                // A late frame of an earlier reconciliation.
                _ => continue,
            }
            answered = true;
            // Our own waits moved the deadline, so they are not in the time of the answer.
            let now = self.ctx.shared.clock.now();
            turn += (now + self.ctx.silent()).saturating_sub(deadline);
            let step = client.on_msg(&msg);
            // The frame goes before any wait for the next answer: sessions that each kept one while they wait for the
            // pool would wait for each other.
            let read = text.len();
            drop(msg);
            drop((text, frame));
            match step {
                Step::Send(_) if turn > TURN => {
                    self.neg_close(socket, &sub).await;
                    return Reconciled::Above;
                }
                // The rounds of an open reconciliation are no new requests: no host pause stops them, and the permit
                // of each answer waits for room under the credit. At credit 0 it does not come: the relay still holds
                // the reconciliation, which is closed.
                Step::Send(next) => {
                    drop(reserve.take());
                    let permit = match self.reserve(read.saturating_mul(2).min(most)).await {
                        Ok(permit) => permit,
                        Err(answer) => {
                            if matches!(answer, Answer::NoPermit) {
                                self.neg_close(socket, &sub).await;
                            }
                            return Reconciled::End(unsent(&answer));
                        }
                    };
                    // A `NEG-MSG` is a request of its own for the budget: what the answer before it did not read
                    // goes back, and its first take is its permit.
                    socket.ws.get_mut().settle();
                    let Some(take) = self.budget(permit.bytes()).await else {
                        return Reconciled::End(Status::Interrupted);
                    };
                    reserve = Some(permit);
                    if write(&mut socket, Message::text(next.encode()))
                        .await
                        .is_err()
                    {
                        return Reconciled::End(Status::Interrupted);
                    }
                    if let Some(take) = take {
                        socket.ws.get_mut().allow(take);
                    }
                    fresh = true;
                    deadline = self.deadline();
                }
                Step::Done {
                    need,
                    have,
                    remote_ids,
                } => {
                    // A complete NIP-77 round is a successful request (docs/spec/collect.md#backoff).
                    self.ctx.shared.table.on_success(&self.ctx.url);
                    self.neg_close(socket, &sub).await;
                    return Reconciled::Done {
                        need,
                        have,
                        remote_ids,
                        largest,
                        rounds,
                        room,
                    };
                }
                Step::Blocked { max, .. } => {
                    // The relay closed the subscription with its `NEG-ERR` (NIP-77).
                    self.keep(socket);
                    return Reconciled::Blocked(max);
                }
                // A `NEG-ERR` closes the reconciliation as a `CLOSED` closes a subscription (NIP-77), and refuses as
                // one: with `rate-limited:` the host pauses, and without a key the relay asks for a login in vain. With
                // a key it counts as an error of NIP-77: a new probe answers the challenge (docs/spec/collect.md#class).
                Step::Error(NegError::Closed { reason }) => {
                    self.keep(socket);
                    let answer = refused::Answer::Closed {
                        message: &reason,
                        params: None,
                    };
                    let login = Closed::parse(&reason).status() == Status::RefusedAuth;
                    let status = if self.ctx.refused(&answer).await {
                        Status::Refused
                    } else if login && self.ctx.shared.auth.is_none() {
                        Status::RefusedAuth
                    } else {
                        Status::Interrupted
                    };
                    return Reconciled::End(status);
                }
                Step::Error(NegError::TooManyIds) => {
                    self.neg_close(socket, &sub).await;
                    return Reconciled::Above;
                }
                Step::Error(_) => {
                    self.neg_close(socket, &sub).await;
                    return Reconciled::End(Status::Interrupted);
                }
            }
        }
    }

    /// The spot checks of the stretch that `c` finished (docs/spec/collect.md#spot-checks): collect gives the ids of its
    /// three samples on the reply of `Report::Samples`, and the actor asks them by id on one subscription, the first
    /// request out of `answers`, the reservation of the session: also at credit 0, where a message past it ends the
    /// request (`Answer::Budget`). Collect gets what came of each id (`Report::Checked`), judges the need ids, and can name
    /// more of them (`Judged::Ask`), which are asked with permits of their own. The copies are `req` copies of the session,
    /// as its bodies: their sightings stay whatever the status. The status of the session: `violation` by the verdict of
    /// collect, else `inconsistent` for a served have or held-elsewhere id, else `ok`. `Err`: a request could not go out,
    /// as one of the walk: `refused` in a host pause or at a refusal, `no_credit` at credit 0 with the reservation spent or
    /// given back for a dial (`History::open`), `interrupted` for a failed dial or send and at `stop`; the 1% rule
    /// `violation`. After the first three the next session asks the ids that are left (`Course::checks`), and collect
    /// gets what came of all of them then.
    async fn spot(
        &mut self,
        c: &mut Course,
        s: &mut Running,
        answers: Permit,
    ) -> Result<Status, Status> {
        let session = s.id;
        let most = self.ctx.ids_per_request();
        let mut checks = match c.checks.take() {
            Some(checks) => checks,
            None => {
                let (reply, given) = oneshot::channel();
                let samples = Report::Samples {
                    session,
                    window: c.stretch,
                    saturated: c.saturated.iter().map(|gap| gap.second).collect(),
                    reply,
                };
                self.ctx.report(samples).await;
                let given = tokio::select! {
                    biased;
                    () = stop_signal(&mut self.stopped) => return Err(Status::Interrupted),
                    given = given => given.unwrap_or_default(),
                };
                Checks::new(given, SAMPLE_MAX.min(most / 3).max(1), most)
            }
        };
        let mut b = self.bodies_of(session, s.asked);
        b.r.bad = None;
        let mut reserve = Some(answers);
        let status = loop {
            let asked = self.ask_checks(&mut checks, &mut b, &mut reserve).await;
            reserve = None;
            let outcomes = &mut checks.outcomes;
            let reply = match asked {
                Err(Status::Violation) => {
                    self.checked(session, std::mem::take(outcomes)).await;
                    break Err(Status::Violation);
                }
                Err(status) => {
                    // The next session of the relay has them, but after `stop` and after an audit (`Handle::audit`).
                    if self.stopping() || s.note == Some(Note::Audit) {
                        checks.leaves(b.r.sent_ms);
                        self.checked(session, std::mem::take(&mut checks.outcomes))
                            .await;
                    }
                    break Err(status);
                }
                Ok(()) if outcomes.0.is_empty() => Judged::Passed,
                Ok(()) => {
                    let (reply, judged) = oneshot::channel();
                    let checked = Report::Checked {
                        session,
                        ids: std::mem::take(outcomes).0,
                        reply: Some(reply),
                    };
                    self.ctx.report(checked).await;
                    match self.reply(judged).await {
                        Err(status) => break Err(status),
                        Ok(judged) => judged,
                    }
                }
            };
            break match reply {
                Judged::Violation => Ok(Status::Violation),
                // A served have or held-elsewhere id fails the session already.
                _ if checks.inconsistent => Ok(Status::Inconsistent),
                Judged::Passed => Ok(Status::Ok),
                Judged::Ask(more) => {
                    checks.more(&more, most);
                    continue;
                }
            };
        };
        if status.is_err() {
            c.checks = Some(checks);
        }
        s.asked = b.r.asked;
        s.takes(b.r);
        if matches!(status, Ok(Status::Ok | Status::Inconsistent)) {
            self.ask_targets(session, &mut b.sub, s).await;
        }
        self.unsubscribe(&b.sub).await;
        status
    }

    /// Asks the requests of `checks`, the first one out of `reserve` when it holds one, each other with a permit of its
    /// own. An answer that leaves need ids not checkable stops those after it: the ids asked so far give the verdict.
    /// `Err`: another end stopped the session, and `checks` keeps the ids left.
    async fn ask_checks(
        &mut self,
        checks: &mut Checks,
        b: &mut Bodies,
        reserve: &mut Option<Permit>,
    ) -> Result<(), Status> {
        while let Some(mut ids) = checks.requests.pop_front() {
            if reserve.is_none() {
                let n = ids.need.len().saturating_add(ids.once.len());
                match self.reserve(n.saturating_mul(EVENT_BYTES_START)).await {
                    Ok(permit) => *reserve = Some(permit),
                    Err(answer) => {
                        checks.requests.push_front(ids);
                        return Err(unsent(&answer));
                    }
                }
            }
            let asked = self.ask_ids(&mut ids, checks, b, reserve).await;
            *reserve = None;
            match asked {
                Ok(()) => {}
                Err(Status::Violation) => return Err(Status::Violation),
                Err(status) => {
                    checks.requests.push_front(ids);
                    return Err(status);
                }
            }
            let last = checks.outcomes.0.last();
            if checks
                .requests
                .front()
                .is_some_and(|next| !next.need.is_empty())
                && last.is_some_and(|c| c.outcome == IdOutcome::NotCheckable)
            {
                checks.requests.clear();
            }
        }
        Ok(())
    }

    /// Asks `ids` in one request; then the need ids that it did not serve again, up to `NEED_ATTEMPTS` answers that serve
    /// none of them: an answer that served some can be a cut (docs/spec/collect.md#class, "Limits from
    /// measurement"). A copy that passes admission proves its id served, whatever ends the answer; a `CLOSED` that
    /// refuses nothing (`auth-required:`, `restricted:` or another prefix) and an answer with no `EOSE` (silence, a
    /// closed socket, a message above the limit) leave the ids of the request not checkable. `Err`: another end stopped
    /// the session, and `ids` keeps those left, but for the 1% rule.
    async fn ask_ids(
        &mut self,
        ids: &mut Ids,
        checks: &mut Checks,
        b: &mut Bodies,
        reserve: &mut Option<Permit>,
    ) -> Result<(), Status> {
        let mut left = IdOutcome::NotServed;
        while ids.attempts < NEED_ATTEMPTS && !(ids.need.is_empty() && ids.once.is_empty()) {
            let of = ids.need.iter().chain(&ids.once).copied().collect();
            let (answer, served) = self.by_ids(of, &mut b.sub, &mut b.r, reserve).await;
            let at = b.r.sent_ms;
            let stops = match answer {
                Answer::Lost if !self.stopping() => None,
                Answer::Lost | Answer::Unsent => Some(Status::Interrupted),
                Answer::Refused { .. } | Answer::Paused => Some(Status::Refused),
                Answer::Budget | Answer::NoPermit => Some(Status::NoCredit),
                Answer::Violation => Some(Status::Violation),
                Answer::Eose | Answer::Closed(_) => None,
            };
            if let Some(served) = &served {
                ids.asked = true;
                checks.inconsistent |= ids.once.iter().any(|id| served.contains(id));
                if stops.is_none() {
                    let once = std::mem::take(&mut ids.once);
                    checks.outcomes.once(&once, served, &answer, at);
                } else {
                    let came = ids.once.extract_if(.., |id| served.contains(id));
                    checks.outcomes.add(came, IdOutcome::Served, at);
                }
                let before = ids.need.len();
                let came = ids.need.extract_if(.., |id| served.contains(id));
                checks.outcomes.add(came, IdOutcome::Served, at);
                // Some of the need ids: the relay can have cut the answer, so the ids left count no attempt.
                if ids.need.len() == before {
                    ids.attempts += 1;
                }
            }
            match stops {
                None => {}
                Some(Status::Violation) => {
                    // The 1% rule ends an answer whose bodies failed the verification: those ids were not served.
                    let need = std::mem::take(&mut ids.need);
                    checks.outcomes.add(need, IdOutcome::NotServed, at);
                    let once = std::mem::take(&mut ids.once);
                    checks.outcomes.add(once, IdOutcome::NotCheckable, at);
                    return Err(Status::Violation);
                }
                Some(status) => return Err(status),
            }
            if !matches!(answer, Answer::Eose) {
                left = IdOutcome::NotCheckable;
                break;
            }
        }
        if ids.asked {
            let need = std::mem::take(&mut ids.need);
            checks.outcomes.add(need, left, b.r.sent_ms);
        }
        Ok(())
    }

    /// The message limit of the history socket, when it is open.
    fn set_max(&mut self, max: usize) {
        if let Some(socket) = self.socket.as_mut() {
            socket.ws.get_mut().set_max(max);
        }
    }

    /// Whether a new request may go out: a host pause that stops it is a refusal (docs/spec/collect.md#backoff), and
    /// no credit is `no_credit`.
    fn may_ask(&self) -> Result<(), Status> {
        if self.paused() {
            Err(Status::Refused)
        } else if self.ctx.pool.credit().get() == 0 {
            Err(Status::NoCredit)
        } else {
            Ok(())
        }
    }

    /// A `COUNT` or a `NEG-OPEN` for the session `s` of `method`, that reads its answer from `reserve` (`History::send`).
    /// `Err`: `refused` for a refused upgrade (the host pause began), for a pause that the dial met, or for one that began
    /// while the request waited for its slot (the socket stays); `no_credit` when the permits that the dial gave back do
    /// not come back at credit 0, or when the credit fell to 0 while the request waited for its slot, as a new request
    /// does not go out at credit 0 (`may_ask`; the socket stays); else `interrupted`: the dial or the send failed, or
    /// `stop`, and the socket is gone.
    async fn request(
        &mut self,
        text: String,
        method: Method,
        s: Option<&mut Running>,
        reserve: &mut Option<Permit>,
    ) -> Result<Socket, Status> {
        let request = Request {
            text,
            method,
            neg: true,
        };
        let sent = self.send(request, s, reserve).await;
        sent.map_err(|answer| unsent(&answer))
    }

    /// `NEG-CLOSE` of a reconciliation that the relay still holds; a send that fails drops the socket.
    async fn neg_close(&mut self, mut socket: Socket, sub: &str) {
        let close = ClientMsg::NegClose {
            sub: sub.to_owned(),
        };
        if write(&mut socket, Message::text(close.encode()))
            .await
            .is_ok()
        {
            self.keep(socket);
        }
    }

    /// The relay closed the socket or sent a `NOTICE` that refuses nothing right after one of our NIP-77 frames: the
    /// frame limit halves, down to the smallest the negentropy reference takes (docs/spec/collect.md#class).
    fn halve(&mut self) {
        let min = usize::try_from(neg::FRAME_MIN).unwrap_or(usize::MAX);
        self.frame_limit = (self.frame_limit / 2).max(min);
    }
}

/// A piece that the session asks again in shorter ones, and why.
fn note(p: &Piece, why: &str) {
    tracing::debug!(t_from = p.w.t_from, t_to = p.w.t_to, why, "piece cut");
}

/// The status of a session whose request did not go out for `answer`: `refused` in a host pause or at a refusal,
/// `no_credit` with no permit at credit 0, else `interrupted` (a failed dial, `stop`).
fn unsent(answer: &Answer) -> Status {
    match answer {
        Answer::Refused { .. } | Answer::Paused => Status::Refused,
        Answer::NoPermit => Status::NoCredit,
        _ => Status::Interrupted,
    }
}
