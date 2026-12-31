//! The paged REQ walk of one history window (docs/spec/collect.md#req-walk), a pure state machine: it names each next
//! request from the pages received and ends with the window that the session may write; what a page proves is `proof`. The
//! actor sends what `next`
//! names and feeds back what the relay answered; silence timing, permits and the request ceiling (rules 6 to 8) stay
//! in the actor. NIP-67 `EOSE` hints are not read (rule 11).

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::mem;

use bigbrotr_core::policy::KindClass;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{EventId, Kind, Window};

use crate::proof::{Asked, Came, FEW, Proof, Seen, proves};

/// The first page of a relay that has cut no answer yet (docs/spec/collect.md#req-walk, rule 4).
pub const PAGE_START: usize = 500;
/// The most that a page grows to (docs/spec/config.md#resources, `page_max`).
pub const PAGE_MAX: usize = 5_000;
/// The least that a request reserves for each event it can get, and what a page reserves at a relay that has brought none
/// yet (docs/spec/flow.md#permits, item 3).
pub const EVENT_BYTES_START: usize = 2_500;
/// The largest page while the history pool has `cap` bytes, with `most` as the key `page_max`: a page reserves at most
/// 1/16 of them, so 16 relays with the largest page read beside each other at every memory.
pub fn page_max(cap: u64, most: usize) -> usize {
    let part = usize::try_from(cap / 16).unwrap_or(usize::MAX);
    (part / EVENT_BYTES_START).clamp(PAGE_START, most.max(PAGE_START))
}

/// A spot check of the walked stretch goes out after so many pages, or so many events, whichever comes first
/// (docs/spec/collect.md#spot-checks, start values).
pub const CHECK_EVERY: u32 = 100;
pub const CHECK_EVENTS: usize = 50_000;
/// The most questions by kind for one second that a page left in doubt (start value): with one for each kind of it a stranger
/// would hold a walk for half an hour with 500 events of 500 kinds.
const KINDS: usize = 20;
/// A second whose answer broke off alone so often in a row is a named gap, once another second came: one chance break costs
/// no second.
const ALONE: u32 = 2;

/// One NIP-01 filter. `since` and `until` are both included; `kinds: None` asks every kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub since: u64,
    pub until: u64,
    pub kinds: Option<Vec<Kind>>,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The next `REQ` of the history subscription: it replaces the one before.
    Request(Filter),
    /// The spot check of the missing known ids of `stretch` (docs/spec/collect.md#spot-checks), then `on_check`.
    /// The ids of the `saturated` seconds are left out: the walk claims nothing there.
    Check {
        stretch: Window,
        saturated: Vec<u64>,
    },
    Done(Outcome),
}

/// What the actor does with one event of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// Inside the asked filter and not returned before at the boundary second: a copy of the session.
    New,
    /// An id of the boundary second that the request before returned already (rule 2): dropped.
    Seen,
    /// Outside the asked filter (rule 9): counted and dropped.
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckResult {
    /// No sampled id was served, or there was nothing to sample.
    Passed,
    /// A missing known id was served by id: the walk's claim of absence is false.
    Served,
}

/// A second that the walk could not read whole (filter key `saturated`): it holds a page of events at least, or the relay
/// breaks off its answer. `kinds`: the kinds that still filled a page alone. The whole second is a gap: in a walk over every
/// kind, the kinds that were on no page cannot be asked (NIP-01 has no negation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    pub second: u64,
    pub kinds: Vec<Kind>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// `ok`, `interrupted`, `saturated`, `refused`, `refused_auth`, `violation`, `no_credit` or `inconsistent`.
    pub status: Status,
    /// `[t_from, t_to)` of the session row: the stretch read and checked; `t_from = t_to` when it covers nothing.
    pub window: Window,
    /// The window that the walk asked in the end: the one given, or its newest months when their events did not fit in
    /// one page (rule 12).
    pub asked: Window,
    /// The whole answer came in one page: no page was full, and none after the first with an event had a new one.
    pub whole: bool,
    /// The gaps inside `window`, newest first.
    pub saturated: Vec<Gap>,
    /// The place below `window` where nothing that came says what the relay has. No session claims it; history goes on below it,
    /// and asks it once more after the next probe.
    pub unclaimed: Option<Window>,
    /// Events outside the asked filter, counted and dropped (rule 9).
    pub out_of_filter: usize,
    /// The page that the next walk asks first (rule 4).
    pub page: usize,
    /// The count at which the relay cut an answer of this walk; the size of the last full page, when an answer to a
    /// larger one did not come.
    pub cut: Option<usize>,
    /// What this walk saw too of the relay.
    pub seen: Seen,
    pub broke: Option<Broke>,
}

/// The relay broke off an answer, for its time, its size or one event of it. Nothing says which, so the next walk asks less
/// time, down to one second, and begins with the first page of any relay (`Walk::after`). Only an answer that settles a second
/// undoes any of it: so each question is smaller than the one that broke off, or lies below it
/// (docs/spec/collect.md#broken-answer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broke {
    /// The most seconds that the next question asks.
    secs: u64,
    /// The events at which the relay is taken to break off: a question asks the time that brings three quarters of them.
    events: usize,
    /// The last second that broke off alone, until an answer settles it.
    alone: Option<Alone>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Alone {
    second: u64,
    /// How often it broke off since the last witness.
    times: u32,
    /// The witnesses that broke off too.
    lost: u32,
}

impl Alone {
    /// The second whose answer says that the relay is there, so that this one is the cause: each time further below, as its
    /// neighbours can break off as well, or above where none is below.
    fn witness(self) -> u64 {
        let far = 1 << self.lost.min(31);
        let below = self.second.checked_sub(far);
        below.unwrap_or(self.second.saturating_add(far))
    }
}

impl Broke {
    /// The answer to `from..=until` broke off after `events`, down to `oldest`; `last` is what broke off alone before it. A
    /// relay need not send the newest first, so the next question asks half of that time at most.
    fn of(
        (from, until): (u64, u64),
        (events, oldest): (usize, Option<u64>),
        last: Option<Alone>,
    ) -> Self {
        let half = (until - from).div_ceil(2);
        let came = oldest.map(|oldest| until.saturating_sub(oldest));
        let came = came.filter(|secs| *secs > 0).map(|secs| secs - secs / 4);
        let alone = match last {
            _ if from < until => last,
            Some(last) if last.second == until => Some(Alone {
                times: last.times.saturating_add(1),
                ..last
            }),
            _ => Some(Alone {
                second: until,
                times: 1,
                lost: 0,
            }),
        };
        Self {
            secs: came.map_or(half, |secs| secs.min(half)).max(1),
            // None that came says nothing of a number: half of the first page (start value).
            events: match events {
                0 => PAGE_START / 2,
                n => n.max(FEW),
            },
            alone,
        }
    }

    /// An answer with `events` settled the seconds from `read` on. The bound rises by an eighth (start value), so a chance break is
    /// forgotten, and a relay that breaks off at a number of events or bytes does it again once in some four answers.
    fn settles(mut self, read: u64, events: usize, page: usize) -> Option<Self> {
        self.alone = self.alone.filter(|alone| alone.second < read);
        self.events = self.events.saturating_add(self.events / 8);
        let fits = u64::try_from(self.events - self.events / 4).unwrap_or(u64::MAX);
        let events = u64::try_from(events.max(1)).unwrap_or(u64::MAX);
        let secs = self.secs.saturating_mul(fits) / events;
        self.secs = secs.clamp(1, self.secs.saturating_mul(2));
        (self.events < page || self.alone.is_some()).then_some(self)
    }
}

pub struct Walk {
    window: Window,
    /// The window is one of history: it rises to a month when its events do not fit in one page (rule 12).
    by_month: bool,
    /// A page had a new event.
    begun: bool,
    whole: bool,
    kinds: Option<Vec<Kind>>,
    /// The `limit` of the first request, of the next one, and the most that it grows to.
    first: usize,
    page: usize,
    most: usize,
    /// `Outcome::cut`.
    cut: Option<usize>,
    /// The largest `limit` that got its `EOSE`.
    answered: usize,
    /// The events of the last page, when they were fewer than asked and more came below them.
    short: Option<usize>,
    seen: Seen,
    /// The last page was full of the second that it asked: a larger one asks it again.
    still: bool,
    mode: Mode,
    acc: Acc,
    broke: Option<Broke>,
    /// The ids of the second that the request out asks again: they are not new.
    given: HashSet<EventId>,
    /// `[checked, to)` is read and its last spot check passed.
    checked: u64,
    pages_since_check: u32,
    events_since_check: usize,
    gaps: Vec<Gap>,
    unclaimed: Option<Window>,
    out_of_filter: usize,
}

enum Mode {
    /// The next page. Its `from` and its `limit` are set when its answer comes (`walk_page`), as both can change before.
    Walk(Asked),
    Split(Split),
    /// The witness of a second that broke off alone `ALONE` times.
    Witness(Alone),
    Check {
        stretch: Window,
        after: After,
    },
    End(Status),
}

/// What the walk does once the spot check of its stretch passes.
#[derive(Clone, Copy)]
enum After {
    Walk(Asked),
    /// The end of the window: `ok`, or `saturated` with gaps.
    End,
    /// The end with this status: something stopped the walk between two checks (`stop`).
    Stop(Status),
}

/// The questions for one second that its page left in doubt: one for each kind present, then, with a kinds list, its other kinds
/// together, and `KINDS` at most.
struct Split {
    second: u64,
    ask: Vec<Kind>,
    queue: VecDeque<Vec<Kind>>,
    asked: usize,
    filled: Vec<Kind>,
    /// Kinds not asked remain, as in a walk over every kind.
    open: bool,
}

/// One page as it arrives, until its `EOSE`.
#[derive(Default)]
struct Acc {
    received: usize,
    out: usize,
    /// Of `out`, those inside the window of the request: only their kind was not asked.
    other_kinds: usize,
    new: usize,
    oldest: Option<u64>,
    at_oldest: HashSet<EventId>,
    kinds_at_oldest: BTreeSet<Kind>,
    rejects: Rejects,
}

/// The events of one page that the record does not keep.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rejects {
    /// The time that the page asks, both ends in.
    since: u64,
    until: u64,
    count: usize,
    /// The least `created_at` inside it that one of them states.
    least: Option<u64>,
}

impl Rejects {
    pub fn of(since: u64, until: u64) -> Self {
        Self {
            since,
            until,
            ..Self::default()
        }
    }

    /// One more, with the `created_at` that it states; `None` for a message above the limit and for one that is no event.
    pub fn add(&mut self, stated: Option<u64>) {
        self.count += 1;
        let inside = stated.filter(|at| (self.since..=self.until).contains(at));
        self.least = self.least.into_iter().chain(inside).min();
    }

    /// `came` with them.
    pub fn and(&self, came: Came) -> Came {
        Came {
            events: came.events + self.count,
            oldest: came.oldest.into_iter().chain(self.least).min(),
            ..came
        }
    }
}

impl Walk {
    /// A walk of `window` for `kinds` (`None`: every kind) with the relay's `page` (docs/spec/collect.md#class). A
    /// walk of no kind asks no page: a filter with an empty `kinds` gets every kind from some relays. Its end check
    /// tests the whole window at once, where no known id is of an asked kind, and the row of such a walk notes every
    /// kind skipped, so it claims no absence.
    pub fn new(window: Window, kinds: Option<Vec<Kind>>, page: usize) -> Self {
        let kinds: Option<Vec<Kind>> =
            kinds.map(|k| k.into_iter().collect::<BTreeSet<_>>().into_iter().collect());
        let page = page.max(1);
        let mode = match window.t_to.checked_sub(1) {
            Some(_) if window.t_from >= window.t_to => Mode::End(Status::Ok),
            Some(_) if kinds.as_ref().is_some_and(Vec::is_empty) => Mode::Check {
                stretch: window,
                after: After::End,
            },
            Some(until) => Mode::Walk(Asked {
                from: window.t_from,
                until,
                limit: page,
                usual: page.min(PAGE_START),
                held: false,
                above: None,
            }),
            None => Mode::End(Status::Ok),
        };
        Self {
            window,
            by_month: false,
            begun: false,
            whole: true,
            kinds,
            first: page,
            page,
            most: page,
            cut: None,
            answered: 0,
            short: None,
            seen: Seen::default(),
            still: false,
            mode,
            acc: Acc::default(),
            broke: None,
            given: HashSet::new(),
            checked: window.t_to,
            pages_since_check: 0,
            events_since_check: 0,
            gaps: Vec::new(),
            unclaimed: None,
            out_of_filter: 0,
        }
    }

    /// The walk asks twice as much after each full page, up to `most`, until the relay cuts an answer (rule 4).
    pub fn up_to(mut self, most: usize) -> Self {
        self.most = most.max(self.page);
        self
    }

    /// What the relay was seen to do before this walk.
    pub fn knows(mut self, seen: Seen) -> Self {
        self.seen = seen;
        self
    }

    /// The last answer that the relay broke off (`Outcome::broke`) in the walks that this one goes on with. A cut that the relay
    /// was once seen to have can be more than it takes now, so it is only how far the page may grow.
    pub fn after(mut self, broke: Option<Broke>) -> Self {
        self.broke = broke;
        if broke.is_some() {
            self.page = self.page.min(PAGE_START);
        }
        if let Some(alone) = broke.and_then(|broke| broke.alone)
            && alone.times >= ALONE
            && matches!(self.mode, Mode::Walk(asked) if asked.until == alone.second)
        {
            self.mode = Mode::Witness(alone);
        }
        self
    }

    /// The first page asks at most `events`, as more did not fit in what a page reserves; the next ones grow as any other.
    /// Never one event alone: an answer with it is a full one, and proves nothing of its second.
    pub fn starts_at(mut self, events: usize) -> Self {
        self.page = self.page.min(events.max(2));
        self
    }

    /// The window is a range of history: when its events do not fit in one page, the walk ends at the start of the
    /// month that it reached (rule 12).
    pub fn by_month(mut self) -> Self {
        self.by_month = true;
        self
    }

    /// What the actor does next. The same until the next input.
    pub fn next(&self) -> Step {
        match &self.mode {
            Mode::Walk(asked) => Step::Request(Filter {
                since: self.from(asked.until),
                until: asked.until,
                kinds: self.kinds.clone(),
                limit: self.page,
            }),
            Mode::Witness(alone) => Step::Request(Filter {
                since: alone.witness(),
                until: alone.witness(),
                kinds: self.kinds.clone(),
                limit: self.page,
            }),
            Mode::Split(s) => Step::Request(Filter {
                since: s.second,
                until: s.second,
                kinds: Some(s.ask.clone()),
                limit: self.page,
            }),
            Mode::Check { stretch, .. } => Step::Check {
                stretch: *stretch,
                saturated: self
                    .gaps
                    .iter()
                    .map(|g| g.second)
                    .filter(|s| stretch.contains(*s))
                    .collect(),
            },
            Mode::End(status) => Step::Done(self.outcome(*status)),
        }
    }

    /// The first second that a page up to `until` asks. One that broke off alone is asked alone until it is settled.
    fn from(&self, until: u64) -> u64 {
        let secs = self.broke.map_or(u64::MAX, |broke| match broke.alone {
            Some(alone) if alone.second == until => 1,
            _ => broke.secs,
        });
        let from = until.saturating_sub(secs - 1);
        from.max(self.window.t_from)
    }

    /// Events of the request out, in the order received; `eose`: this call ends the page (rule 3: only `EOSE` does).
    /// Returns the fate of each event: only a `New` one is a copy of the session.
    pub fn on_page(&mut self, events: &[(EventId, u64, Kind)], eose: bool) -> Vec<Fate> {
        let Step::Request(asked) = self.next() else {
            return vec![Fate::Out; events.len()];
        };
        let keep = events
            .iter()
            .map(|&(id, created_at, kind)| self.read(&asked, id, created_at, Some(kind)))
            .collect();
        if eose {
            self.end_page();
        }
        keep
    }

    /// An event of the request out of a kind at `skip` (docs/spec/collect.md#verification): never a copy, but it passed
    /// steps 1 to 4 of admission, so the walk reads its `created_at` and its id. Inside the window of the request it is
    /// an event of the page as any other (rules 2 and 3): a page of only such events is no empty page, and it moves
    /// `until` below them. Its kind is never asked: the kinds of a walk are kept kinds, and a saturated second is asked
    /// by the kept kinds on its pages. Outside the window it moves no boundary, as a rejected event; it is counted
    /// `skipped`, never out of the filter (rule 9 reads the copies). `Seen`: the request before returned it at the
    /// boundary second, so the session does not count it again.
    pub fn on_skipped(&mut self, id: EventId, created_at: u64) -> Fate {
        let Step::Request(asked) = self.next() else {
            return Fate::Out;
        };
        self.read(&asked, id, created_at, None)
    }

    /// The events of the request out that failed admission. The relay sent them, so they count in its answer.
    pub fn on_rejected(&mut self, rejects: Rejects) {
        self.acc.rejects = rejects;
    }

    /// One event of the request `asked` into the page; `kind` is `None` for an event of a kind at `skip`. An event of
    /// an ephemeral kind that admission kept is inside the kinds of any request: history lists no ephemeral kind, by
    /// rule and not by the policy, so a relay that ignores `kinds` sends it as a walk over every kind gets it
    /// (docs/spec/collect.md#levels; docs/spec/collect.md#req-walk, rule 9).
    fn read(&mut self, asked: &Filter, id: EventId, created_at: u64, kind: Option<Kind>) -> Fate {
        let boundary = match self.mode {
            Mode::Walk(asked) => Some(asked.until),
            _ => None,
        };
        let in_time = (asked.since..=asked.until).contains(&created_at);
        let inside = in_time
            && kind.is_none_or(|kind| {
                kind.class() == Some(KindClass::Ephemeral)
                    || asked
                        .kinds
                        .as_ref()
                        .is_none_or(|k| k.binary_search(&kind).is_ok())
            });
        let a = &mut self.acc;
        a.received += 1;
        if !inside {
            // Rule 9 counts a copy; an event of a kind at `skip` is counted `skipped` instead.
            if kind.is_some() {
                a.out += 1;
                a.other_kinds += usize::from(in_time);
            }
            return Fate::Out;
        }
        // A witness says that the relay is there, and nothing of the window.
        let is_witness = matches!(self.mode, Mode::Witness(_));
        let is_given = boundary == Some(created_at) && self.given.contains(&id);
        let fate = if is_witness || is_given {
            Fate::Seen
        } else {
            a.new += 1;
            Fate::New
        };
        if a.oldest.is_none_or(|o| created_at < o) {
            a.oldest = Some(created_at);
            a.at_oldest.clear();
            a.kinds_at_oldest.clear();
        }
        if a.oldest == Some(created_at) {
            a.at_oldest.insert(id);
            // A split of the second asks its kinds by name, and history names no ephemeral kind.
            a.kinds_at_oldest
                .extend(kind.filter(|k| k.class() != Some(KindClass::Ephemeral)));
        }
        fate
    }

    pub fn on_check(&mut self, result: CheckResult) {
        if let Mode::Check { stretch, after } = self.mode {
            self.mode = match result {
                CheckResult::Served => Mode::End(Status::Inconsistent),
                CheckResult::Passed => {
                    self.checked = stretch.t_from;
                    match after {
                        After::Walk(asked) => Mode::Walk(asked),
                        After::End => Mode::End(self.finished()),
                        After::Stop(status) => Mode::End(status),
                    }
                }
            };
        }
    }

    /// The answer to the request out broke off: 30 s of silence, a socket that closed, two missed pongs (rule 8). The walk ends,
    /// and the next one asks less time at once. One that asks a second alone comes to its witness: when that breaks off too,
    /// the relay can be gone, so the second begins anew.
    pub fn on_break(&mut self) {
        self.no_page();
        let acc = mem::take(&mut self.acc);
        let last = self.broke.and_then(|broke| broke.alone);
        let asked = match &self.mode {
            Mode::Walk(asked) => Some((self.from(asked.until), asked.until)),
            Mode::Split(split) => Some((split.second, split.second)),
            Mode::Witness(_) | Mode::Check { .. } | Mode::End(_) => None,
        };
        if let Some(asked) = asked {
            self.broke = Some(Broke::of(asked, (acc.received, acc.oldest), last));
        }
        if let (Mode::Witness(alone), Some(broke)) = (&self.mode, &mut self.broke) {
            broke.alone = Some(Alone {
                times: 0,
                lost: alone.lost.saturating_add(1),
                ..*alone
            });
        }
        self.stop(Status::Interrupted);
    }

    /// Our own side ended the answer to the request out, or no socket opened for the next one: it says nothing of the relay.
    pub fn on_unsent(&mut self) {
        self.stop(Status::Interrupted);
    }

    /// `CLOSED`, by its NIP-01 prefix (`Closed::status`).
    pub fn on_closed(&mut self, closed: Closed) {
        match closed.status() {
            Status::Interrupted => self.on_break(),
            status => self.stop(status),
        }
    }

    /// The host is paused: the next request, or the answer to the request out, is refused
    /// (docs/spec/collect.md#backoff, rule 3).
    pub fn on_refused(&mut self) {
        self.stop(Status::Refused);
    }

    /// A `NOTICE` of the refused class came for the request out: its words fit a rate and a `limit` too large.
    pub fn on_notice(&mut self) {
        self.no_page();
        self.stop(Status::Refused);
    }

    /// The history pool has no room now for the page that `next` names: the page halves, down to the first one, and grows
    /// again after a full page. `false`: the walk needs that page and waits for the room.
    pub fn on_no_room(&mut self) -> bool {
        let walks = matches!(self.mode, Mode::Walk(_));
        let halves = walks && self.page > PAGE_START && !self.still;
        if halves {
            self.page = (self.page / 2).max(PAGE_START);
        }
        halves
    }

    /// The next page or a check cannot go out, for the credit, the monthly cap or the quarter of its host, or the answer of
    /// the request out is cut by it, and what came of it counts in no page (docs/spec/collect.md#req-walk, rule 7). A check
    /// of what the whole pages read goes out at credit 0 from what is left of the reservation of the last page
    /// (docs/spec/collect.md#spot-checks).
    pub fn on_no_credit(&mut self) {
        self.stop(Status::NoCredit);
    }

    /// Invalid ids or signatures above 1% of the copies (docs/spec/collect.md#verification): the session covers
    /// nothing.
    pub fn on_violation(&mut self) {
        self.stop(Status::Violation);
    }

    /// The page that is out got no answer: the relay can be one that takes no such `limit`, so no walk grows above the largest
    /// page that it answered (rule 4).
    fn no_page(&mut self) {
        let asks = matches!(self.mode, Mode::Walk(_) | Mode::Split(_));
        if asks && self.page > self.answered.max(PAGE_START) {
            self.page = self.answered.max(PAGE_START);
            self.cut = self.cut.or(Some(self.answered).filter(|page| *page > 0));
        }
    }

    /// Something stops the walk: what its whole pages read since the last spot check gets its check first, whatever the
    /// cause, and the walk ends with `status`. A check that does not come proves nothing of its stretch. A second that is asked
    /// again for its events stays with the next walk; for want of credit it is named instead, as each walk can have the credit
    /// of one page, and would come no further.
    fn stop(&mut self, status: Status) {
        let is_spent = status == Status::NoCredit;
        let read = match mem::replace(&mut self.mode, Mode::End(status)) {
            Mode::End(status) => {
                self.mode = Mode::End(status);
                return;
            }
            Mode::Check { after, .. } => {
                // The credit says nothing of the relay, so what stopped the walk before is the word.
                if let After::Stop(first) = after
                    && is_spent
                {
                    self.mode = Mode::End(first);
                }
                return;
            }
            Mode::Walk(asked) if is_spent && self.still => {
                self.name(asked.until, Vec::new());
                asked.until
            }
            Mode::Walk(asked) => asked.until.saturating_add(1),
            Mode::Split(split) if is_spent => {
                self.name(split.second, split.filled);
                split.second
            }
            Mode::Split(split) => split.second.saturating_add(1),
            Mode::Witness(alone) => alone.second.saturating_add(1),
        };
        if !status.covers_nothing() && read < self.checked {
            self.check(read, After::Stop(status));
        }
    }

    fn end_page(&mut self) {
        let mut acc = mem::take(&mut self.acc);
        let rejects = mem::take(&mut acc.rejects);
        self.answered = self.answered.max(self.page);
        let came = rejects.and(Came {
            events: acc.received,
            oldest: acc.oldest,
            unnamed: false,
        });
        self.pages_since_check = self.pages_since_check.saturating_add(1);
        self.events_since_check = self.events_since_check.saturating_add(came.events);
        self.out_of_filter += acc.out;
        let is_forged = |out: usize| out >= FEW && out > came.events / 100;
        match mem::replace(&mut self.mode, Mode::End(Status::Violation)) {
            Mode::Walk(asked) if !is_forged(acc.out) => self.walk_page(asked, acc, &came),
            Mode::Witness(alone) if !is_forged(acc.out) => {
                self.name(alone.second, Vec::new());
                let next = alone.second.checked_sub(1).map(|until| self.asks(until));
                self.goes_on(next, came.events);
            }
            // The split of a second is our question and not the filter of the session: a relay that ignores `kinds` cannot
            // answer it.
            Mode::Split(mut split)
                if acc.other_kinds > 0 && !is_forged(acc.out - acc.other_kinds) =>
            {
                split.open = true;
                self.end_split(split, came.events);
            }
            Mode::Split(split) if !is_forged(acc.out) => self.split_page(split, &acc, &came),
            _ => {}
        }
    }

    /// The page up to `until`, when nothing is known of it.
    fn asks(&self, until: u64) -> Asked {
        Asked {
            from: self.window.t_from,
            until,
            limit: self.page,
            usual: self.page,
            held: false,
            above: None,
        }
    }

    fn walk_page(&mut self, asked: Asked, acc: Acc, came: &Came) {
        let asked = Asked {
            from: self.from(asked.until),
            limit: self.page,
            usual: self.first.min(PAGE_START).min(self.most),
            ..asked
        };
        let is_part = asked.from > self.window.t_from;
        let proof = proves(&asked, self.seen, came);
        self.seen.learns(&asked, came);
        // What lies below a part was not asked: it shows no cut.
        if !is_part {
            self.measures(came.events, acc.new > 0);
        }
        let is_full = came.events >= self.page;
        if is_full || (self.begun && acc.new > 0) {
            self.outgrows(came.oldest.unwrap_or(asked.until));
        }
        self.begun |= acc.new > 0;
        let grows = is_full && self.page < self.most;
        if grows {
            // From a smaller first page (`starts_at`) it comes to the usual one, and not past it.
            let most = if self.page < self.first {
                self.first
            } else {
                self.most
            };
            self.page = self.page.saturating_mul(2).min(most).min(self.most);
        }
        self.still = false;
        let next = match proof {
            Proof::All if is_part => asked.from.checked_sub(1).map(|until| self.asks(until)),
            _ => {
                let whole = Asked {
                    from: self.window.t_from,
                    ..asked
                };
                let next = whole.next(proof, came);
                next.map(|next| Asked {
                    above: next.above.filter(|_| !is_part),
                    ..next
                })
            }
        };
        match proof {
            Proof::Nothing => {
                self.page = self.page.max(asked.usual);
                self.mode = Mode::Walk(asked);
            }
            Proof::Unclaimed | Proof::SetIsCut => {
                let left = Window {
                    t_from: self.window.t_from,
                    t_to: asked.until.saturating_add(1),
                };
                self.unclaimed = Some(left).filter(|w| !w.is_empty());
                self.mode = Mode::Walk(asked);
                self.stop(Status::Interrupted);
            }
            Proof::InDoubt if grows => {
                self.still = true;
                self.given.extend(acc.at_oldest);
                self.mode = Mode::Walk(asked);
            }
            // More of the second comes only by kind.
            Proof::InDoubt => {
                let mut split = Split {
                    second: asked.until,
                    ask: Vec::new(),
                    queue: VecDeque::new(),
                    asked: 0,
                    filled: Vec::new(),
                    open: false,
                };
                split.divide(self.kinds.as_deref(), &acc.kinds_at_oldest);
                self.split_next(split, came.events);
            }
            Proof::Above(second) => {
                self.given.clear();
                if acc.oldest == Some(second) {
                    self.given = acc.at_oldest;
                }
                self.goes_on(next, came.events);
            }
            Proof::Second | Proof::All => self.goes_on(next, came.events),
        }
    }

    /// Two answers in a row with as many events, fewer than asked, and new ones in the second: the relay cuts there. Two counts
    /// that differ show no cut, as the relay leaves events out, or got one since (rule 4); at a relay that leaves events out two
    /// equal ones are chance, and the next such pair would come below them.
    fn measures(&mut self, events: usize, has_new: bool) {
        let is_full = events >= self.page;
        if has_new && events >= FEW && self.short == Some(events) && !self.seen.leaves_out {
            self.most = self.most.min(events);
            self.page = self.page.min(self.most);
            self.cut = Some(self.most);
        }
        self.short = (!is_full).then_some(events);
    }

    /// The events of the window do not fit in one page (rule 12), which reached `oldest`: a range of several months
    /// ends at the start of the month of that second.
    fn outgrows(&mut self, oldest: u64) {
        self.whole = false;
        if self.by_month {
            let month = Partition::of(oldest).start();
            self.window.t_from = self.window.t_from.max(month);
        }
    }

    fn split_page(&mut self, mut split: Split, acc: &Acc, came: &Came) {
        let asked = Asked {
            from: split.second,
            until: split.second,
            limit: self.page,
            usual: self.page,
            held: false,
            above: None,
        };
        if !matches!(proves(&asked, self.seen, came), Proof::Second | Proof::All) {
            let ask = mem::take(&mut split.ask);
            split.divide(Some(&ask), &acc.kinds_at_oldest);
        }
        self.split_next(split, came.events);
    }

    /// `events`: of the last answer.
    fn split_next(&mut self, mut split: Split, events: usize) {
        match split.queue.pop_front() {
            Some(ask) if split.asked < KINDS => {
                split.asked += 1;
                split.ask = ask;
                self.mode = Mode::Split(split);
            }
            left => {
                split.open |= left.is_some();
                self.end_split(split, events);
            }
        }
    }

    /// Nothing more is asked of the second of `split`.
    fn end_split(&mut self, split: Split, events: usize) {
        if split.open || !split.filled.is_empty() {
            self.name(split.second, split.filled);
        }
        let next = split.second.checked_sub(1).map(|until| self.asks(until));
        self.goes_on(next, events);
    }

    /// `second` is a gap; `kinds` are those of it that are known to lack events.
    fn name(&mut self, second: u64, mut kinds: Vec<Kind>) {
        kinds.sort_unstable();
        self.gaps.push(Gap { second, kinds });
    }

    /// The spot check of what is read from `t_from` on and not checked yet.
    fn check(&mut self, t_from: u64, after: After) {
        self.pages_since_check = 0;
        self.events_since_check = 0;
        self.mode = Mode::Check {
            stretch: Window {
                t_from,
                t_to: self.checked,
            },
            after,
        };
    }

    /// An answer with `events` settled what lies above `next`: the walk goes on there, or ends when it lies below the window; a
    /// spot check comes first at the end and every `CHECK_EVERY` pages or `CHECK_EVENTS` events.
    fn goes_on(&mut self, next: Option<Asked>, events: usize) {
        let next = next.filter(|asked| asked.until >= self.window.t_from);
        let read = next.map_or(self.window.t_from, |asked| asked.until.saturating_add(1));
        let due = self.pages_since_check >= CHECK_EVERY || self.events_since_check >= CHECK_EVENTS;
        self.broke =
            (self.broke).and_then(|broke| broke.settles(read, events, self.first.max(PAGE_START)));
        match next {
            Some(asked) if !due || read >= self.checked => self.mode = Mode::Walk(asked),
            _ if read >= self.checked => self.mode = Mode::End(self.finished()),
            next => self.check(read, next.map_or(After::End, After::Walk)),
        }
    }

    fn finished(&self) -> Status {
        if self.gaps.is_empty() {
            Status::Ok
        } else {
            Status::Saturated
        }
    }

    fn outcome(&self, status: Status) -> Outcome {
        let (page, cut) = match self.cut {
            Some(cut) => (cut, Some(cut)),
            // A first page that was smaller (`starts_at`) says nothing of what the relay gives.
            None => (self.page.max(self.first.min(PAGE_START)), None),
        };
        let from = if status.covers_nothing() {
            self.window.t_to
        } else {
            self.checked
        };
        let window = Window {
            t_from: from.min(self.window.t_to),
            t_to: self.window.t_to,
        };
        Outcome {
            status,
            window,
            asked: self.window,
            whole: self.whole,
            saturated: self
                .gaps
                .iter()
                .filter(|g| g.second >= window.t_from)
                .cloned()
                .collect(),
            unclaimed: self.unclaimed.filter(|_| !status.covers_nothing()),
            out_of_filter: self.out_of_filter,
            page,
            cut,
            seen: self.seen,
            broke: self.broke,
        }
    }
}

impl Split {
    /// The answer to `ask` (`None`: every kind) leaves the second in doubt, with the kinds `present`, never one at `skip`
    /// (`Walk::on_skipped`) or an ephemeral one (`Walk::read`): each is asked alone.
    fn divide(&mut self, ask: Option<&[Kind]>, present: &BTreeSet<Kind>) {
        match ask {
            // One kind alone; or none asked was in the answer, and the same question gets the same one.
            Some(ask) if ask.len() == 1 || present.is_empty() => {
                self.filled.extend_from_slice(ask);
            }
            Some(ask) => {
                let others = ask.iter().filter(|k| !present.contains(k));
                let others: Vec<Kind> = others.copied().collect();
                self.queue.extend(present.iter().map(|k| vec![*k]));
                self.queue.extend(Some(others).filter(|k| !k.is_empty()));
            }
            None => {
                self.queue.extend(present.iter().map(|k| vec![*k]));
                self.open = true;
            }
        }
    }
}
