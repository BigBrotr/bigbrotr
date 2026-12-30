//! The paged REQ walk of one history window (docs/spec/collect.md#req-walk), a pure state machine: it names each next
//! request from the pages received and ends with the window that the session may write. The actor sends what `next`
//! names and feeds back what the relay answered; silence timing, permits and the request ceiling (rules 6 to 8) stay
//! in the actor. NIP-67 `EOSE` hints are not read (rule 11).

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::mem;

use bigbrotr_core::policy::KindClass;
use bigbrotr_core::refusal::Closed;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{EventId, Kind, Window};

/// The first page of a relay that has cut no answer yet (docs/spec/collect.md#req-walk, rule 4).
pub const PAGE_START: usize = 500;
/// The most that a page grows to (docs/spec/config.md#resources, `page_max`).
pub const PAGE_MAX: usize = 5_000;
/// The least count that the next walks keep as the cut of a relay: in a window of a few events, an old event that comes
/// between two requests gives equal counts too. A walk finds a smaller cut again in two answers.
const CUT_MIN: usize = 20;
/// What a walk asks below a second in doubt before the credit stops it (docs/spec/collect.md#req-walk, rule 7).
const LOOK: usize = 20;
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

/// A second with at least a page of events that the walk could not read whole (filter key `saturated`). `kinds`: the
/// kinds that still filled a page alone. The whole second is a gap: in a walk over every kind, the kinds that were
/// on no page cannot be asked (NIP-01 has no negation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    pub second: u64,
    pub kinds: Vec<Kind>,
}

impl Gap {
    /// `second` with no kind that fills it alone.
    pub(crate) fn whole(second: u64) -> Gap {
        Gap {
            second,
            kinds: Vec::new(),
        }
    }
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
    /// Events outside the asked filter, counted and dropped (rule 9).
    pub out_of_filter: usize,
    /// The page that the next walk asks first (rule 4).
    pub page: usize,
    /// The count at which the relay cut an answer of this walk; the size of the last full page, when an answer to a
    /// larger one did not come.
    pub cut: Option<usize>,
    /// Of a walk that the credit stopped: what the next one has to know (`Walk::goes_on`).
    pub seam: Option<Seam>,
}

/// The second at which the credit stopped a walk, and what its last whole page got of it. Rule 2 asks each such second
/// twice, so walks that get one page each would ask the last second of a window without end if the next one knew nothing
/// of the page before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seam {
    second: u64,
    kinds: Option<Vec<Kind>>,
    ids: Ids,
    /// The size of that page, when it was short.
    short: Option<usize>,
    /// `Walk::given`: a larger answer shows that no later one was cut at fewer events.
    given: Option<usize>,
}

/// The ids of one second, of any number, in 40 bytes: how many they are, and the XOR of them, which no order changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ids {
    count: usize,
    xor: [u8; 32],
}

impl Ids {
    fn of(ids: &HashSet<EventId>) -> Self {
        let mut xor = [0; 32];
        for id in ids {
            for (sum, byte) in xor.iter_mut().zip(id.0) {
                *sum ^= byte;
            }
        }
        Self {
            count: ids.len(),
            xor,
        }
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
    /// The largest page that came full, and the largest `limit` that got its `EOSE`.
    full: usize,
    answered: usize,
    /// The most events of one answer, also in the walks before; `None`: the cut of the relay is known.
    given: Option<usize>,
    /// The last page was full of ids already seen: only a larger one gets on.
    still: bool,
    /// A page above every one that got its `EOSE` went out and got none: the relay can be one that takes no such `limit`
    /// (rule 4).
    refused: bool,
    mode: Mode,
    acc: Acc,
    /// The ids of the boundary second, the `until` of the request out: asked twice, so they are not new.
    seen: HashSet<EventId>,
    /// `Seam::ids` of the top second of the window, for the first page: no news of that second, but copies of this session.
    before: Option<Ids>,
    seam: Option<Seam>,
    /// The request out, or the next one, is the small page below a second in doubt (`on_no_credit`).
    looks: bool,
    /// A short page; a next page with new ids shows that there was more, and one of the same size that the relay cut both
    /// (rule 4).
    short: Option<Short>,
    /// `[checked, to)` is read and its last spot check passed.
    checked: u64,
    pages_since_check: u32,
    events_since_check: usize,
    gaps: Vec<Gap>,
    out_of_filter: usize,
}

enum Mode {
    Walk { until: u64 },
    Split(Split),
    Check { stretch: Window, after: After },
    End(Status),
}

/// What the walk does once the spot check of its stretch passes.
#[derive(Clone, Copy)]
enum After {
    /// The next request, at this `until`.
    Walk(u64),
    /// The end of the window: `ok`, or `saturated` with gaps.
    End,
    /// `no_credit`: the credit stopped the next page (`on_no_credit`).
    NoCredit,
}

/// The requests of one saturated second: one per kind present, then, with a kinds list, its other kinds together.
struct Split {
    second: u64,
    ask: Vec<Kind>,
    queue: VecDeque<Vec<Kind>>,
    filled: Vec<Kind>,
    /// Kinds not asked remain: a walk over every kind.
    open: bool,
    /// The count at which an answer is a full one, and what is left of it when only that count is in doubt
    /// (`Walk::in_doubt`): more events than that in the answers show that the relay cut the page.
    page: usize,
    left: Option<usize>,
}

struct Short {
    count: usize,
    /// The second that rule 2 took as complete from this page, with the kinds of the page.
    complete: Option<(u64, BTreeSet<Kind>)>,
}

/// One page as it arrives, until its `EOSE`.
#[derive(Default)]
struct Acc {
    received: usize,
    out: usize,
    /// Of `out`, those inside the window of the request: only their kind was not asked.
    other_kinds: usize,
    new: usize,
    /// The page is the one at which the walk before stopped: the same ids of one second and no other.
    again: bool,
    newest: u64,
    oldest: Option<u64>,
    at_oldest: HashSet<EventId>,
    kinds_at_oldest: BTreeSet<Kind>,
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
            Some(until) => Mode::Walk { until },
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
            full: 0,
            answered: 0,
            given: None,
            still: false,
            refused: false,
            mode,
            acc: Acc::default(),
            seen: HashSet::new(),
            before: None,
            seam: None,
            looks: false,
            short: None,
            checked: window.t_to,
            pages_since_check: 0,
            events_since_check: 0,
            gaps: Vec::new(),
            out_of_filter: 0,
        }
    }

    /// The walk asks twice as much after each full page, up to `most`, until the relay cuts an answer (rule 4).
    pub fn up_to(mut self, most: usize) -> Self {
        self.most = most.max(self.page);
        // A page above the first one follows a full page of half its size.
        let before = if self.page > PAGE_START {
            self.page / 2
        } else {
            0
        };
        self.given = Some(before);
        self
    }

    /// The first page asks at most `events`, as more did not fit in what a page reserves; the next ones grow as any other.
    /// Never one event alone: that can be the one at which the walk before stopped.
    pub fn starts_at(mut self, events: usize) -> Self {
        self.page = self.page.min(events.max(2));
        self
    }

    /// The walk goes on at the second where one before it, for the same kinds, stopped for the credit (`Outcome::seam`),
    /// as if it were the same walk. The seam of another second changes nothing.
    pub fn goes_on(mut self, seam: &Seam) -> Self {
        if self.window.t_to.checked_sub(1) == Some(seam.second) && self.kinds == seam.kinds {
            self.before = Some(seam.ids);
            self.given = self.given.map(|given| given.max(seam.given.unwrap_or(0)));
            self.begun = true;
            let short = seam.short.filter(|count| *count < self.page);
            self.short = short.map(|count| Short {
                count,
                complete: None,
            });
        }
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
            Mode::Walk { until } => Step::Request(Filter {
                since: self.window.t_from,
                until: *until,
                kinds: self.kinds.clone(),
                limit: self.limit(),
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

    /// What the next page of the walk asks.
    fn limit(&self) -> usize {
        if self.looks {
            self.page.min(LOOK)
        } else {
            self.page
        }
    }

    /// The next request is the small page below a second in doubt: it goes out past the credit, or not at all.
    pub fn looks(&self) -> bool {
        self.looks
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

    /// An event of the request out that failed admission: the relay sent it, so it counts toward the page (a full
    /// page stays full), and its `created_at` is not trusted, so it moves no boundary.
    pub fn on_rejected(&mut self) {
        if matches!(self.mode, Mode::Walk { .. } | Mode::Split(_)) {
            self.acc.received += 1;
        }
    }

    /// One event of the request `asked` into the page; `kind` is `None` for an event of a kind at `skip`. An event of
    /// an ephemeral kind that admission kept is inside the kinds of any request: history lists no ephemeral kind, by
    /// rule and not by the policy, so a relay that ignores `kinds` sends it as a walk over every kind gets it
    /// (docs/spec/collect.md#levels; docs/spec/collect.md#req-walk, rule 9).
    fn read(&mut self, asked: &Filter, id: EventId, created_at: u64, kind: Option<Kind>) -> Fate {
        let boundary = match self.mode {
            Mode::Walk { until } => Some(until),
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
        let fate = if boundary != Some(created_at) || !self.seen.contains(&id) {
            a.new += 1;
            Fate::New
        } else {
            Fate::Seen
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
        a.newest = a.newest.max(created_at);
        fate
    }

    pub fn on_check(&mut self, result: CheckResult) {
        if let Mode::Check { stretch, after } = self.mode {
            self.mode = match result {
                CheckResult::Served => Mode::End(Status::Inconsistent),
                CheckResult::Passed => {
                    self.checked = stretch.t_from;
                    match after {
                        After::Walk(until) => Mode::Walk { until },
                        After::End => Mode::End(self.finished()),
                        After::NoCredit => Mode::End(Status::NoCredit),
                    }
                }
            };
        }
    }

    /// The request out got no `EOSE`: 30 s of silence, the socket closed, two missed pongs (rule 8).
    pub fn on_silence(&mut self) {
        self.no_page();
        self.stop(Status::Interrupted);
    }

    /// The next request did not go out, as no socket opened for it: it says nothing of its page.
    pub fn on_unsent(&mut self) {
        self.stop(Status::Interrupted);
    }

    /// `CLOSED`, by its NIP-01 prefix (`Closed::status`).
    pub fn on_closed(&mut self, closed: Closed) {
        let status = closed.status();
        if status == Status::Interrupted {
            self.no_page();
        }
        self.stop(status);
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
        let walks = matches!(self.mode, Mode::Walk { .. });
        let halves = walks && self.page > PAGE_START && !self.still;
        if halves {
            self.page = (self.page / 2).max(PAGE_START);
        }
        halves
    }

    /// The governor removed the credit, or the monthly cap: the next page cannot go out, or the answer of the request out
    /// is cut, and what came of it counts in no page. A stretch walked since the last spot check gets its check first,
    /// which goes out at credit 0 from what is left of the reservation of the last page
    /// (docs/spec/collect.md#spot-checks); the walk then ends `no_credit` with it.
    ///
    /// With a second in doubt above the next request, that request becomes a small one (`looks`), after the check of what is
    /// read above that second: its answer says whether the relay has more below. When it cannot go out either, a second
    /// call stops the walk above that second.
    pub fn on_no_credit(&mut self) {
        if let Mode::Walk { until } = self.mode
            && !self.looks
            && self.doubt().is_some()
        {
            self.looks = true;
            let read = self.read_from(until + 1);
            if read < self.checked {
                self.check(read, After::Walk(until));
            }
            return;
        }
        // Every second above the one that the next request asks is read: rule 2 asks the `until` second again, and
        // a split asks its second kind by kind.
        let walked = match &self.mode {
            Mode::Walk { until } => until.saturating_add(1),
            Mode::Split(split) => split.second.saturating_add(1),
            Mode::Check { .. } | Mode::End(_) => self.checked,
        };
        let walked = self.read_from(walked);
        if let Mode::Walk { until } = self.mode
            && !self.seen.is_empty()
        {
            self.seam = Some(Seam {
                second: until,
                kinds: self.kinds.clone(),
                ids: Ids::of(&self.seen),
                short: self.short.as_ref().map(|short| short.count),
                given: self.given,
            });
        }
        if walked >= self.checked {
            return self.stop(Status::NoCredit);
        }
        self.check(walked, After::NoCredit);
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

    /// The walk has no page left of the quarter of its host (docs/spec/collect.md#recent-walk). Nothing lies below a last
    /// second in doubt, so the walk names that second and ends; elsewhere it stops as with no credit.
    pub fn on_last_page(&mut self) {
        match mem::replace(&mut self.mode, Mode::End(Status::NoCredit)) {
            Mode::Split(split) if split.left.is_some() => {
                self.name(split);
                self.advance(None);
            }
            mode => {
                self.mode = mode;
                // No page is left to look with.
                self.looks = true;
                self.on_no_credit();
            }
        }
    }

    /// At credit 0 the reservation does not cover the answer of a check: the stretch stays unproved, and the walk ends
    /// `no_credit` at its last passed check (docs/spec/collect.md#req-walk, rule 7).
    pub fn on_spent(&mut self) {
        self.stop(Status::NoCredit);
    }

    /// Invalid ids or signatures above 1% of the copies (docs/spec/collect.md#verification): the session covers
    /// nothing.
    pub fn on_violation(&mut self) {
        self.stop(Status::Violation);
    }

    fn no_page(&mut self) {
        let asks = matches!(self.mode, Mode::Walk { .. } | Mode::Split(_));
        self.refused = asks && self.page > self.answered.max(PAGE_START);
    }

    fn stop(&mut self, status: Status) {
        if !matches!(self.mode, Mode::End(_)) {
            self.mode = Mode::End(status);
        }
    }

    fn end_page(&mut self) {
        let mut acc = mem::take(&mut self.acc);
        if let Some(before) = self.before.take()
            && let Mode::Walk { until } = self.mode
            && acc.oldest == Some(until)
            && Ids::of(&acc.at_oldest) == before
        {
            acc.new = 0;
            acc.again = true;
        }
        self.answered = self.answered.max(self.limit());
        self.looks = false;
        self.pages_since_check = self.pages_since_check.saturating_add(1);
        self.events_since_check = self.events_since_check.saturating_add(acc.received);
        self.out_of_filter += acc.out;
        if acc.out > acc.received / 100 {
            // The split of a second is our question and not the filter of the session: a relay that ignores `kinds`
            // cannot answer it.
            let by_kind = acc.out - acc.other_kinds <= acc.received / 100;
            match mem::replace(&mut self.mode, Mode::End(Status::Violation)) {
                Mode::Split(split) if by_kind => {
                    let below = split.second.checked_sub(1);
                    self.name(split);
                    self.advance(below);
                }
                _ => {}
            }
            return;
        }
        if acc.received > 0 && acc.oldest.is_none() {
            // Events came, and none has a trusted `created_at` inside the request: events that failed admission, or of
            // a kind at `skip` outside the window. The page is not empty, so it does not end the walk, and it moves no
            // boundary, so asking again gets the same page. The walk stops where it got to.
            self.mode = Mode::End(Status::Interrupted);
            return;
        }
        match mem::replace(&mut self.mode, Mode::End(Status::Interrupted)) {
            Mode::Walk { until } => self.walk_page(until, acc),
            Mode::Split(split) => self.split_page(split, &acc),
            other => self.mode = other,
        }
    }

    fn walk_page(&mut self, until: u64, acc: Acc) {
        self.given = self.given.map(|given| given.max(acc.received));
        let before = self.short.take();
        let same = before.as_ref().is_some_and(|s| s.count == acc.received)
            || acc.again && self.can_be_cut(acc.received);
        if acc.new > 0
            && let Some(short) = &before
        {
            if let Some((second, kinds)) = &short.complete {
                // The cut shows that the page of that second was full: it is a saturated second. The walk asks it
                // and then asks again below it, so this page counts only as the measure.
                self.cuts(short.count);
                self.seen.clear();
                self.outgrows(*second);
                return self.saturated(*second, kinds);
            }
            // Two counts that differ show no cut: the relay leaves events out of its answers, or got one since. One cut
            // is enough: below it a relay of the first sort would lower the page again and again.
            if same && self.cut.is_none() {
                self.cuts(short.count);
            }
        }
        let Some(oldest) = acc.oldest else {
            // An empty page, as `end_page` stops a walk at a page with no event inside the request: the end of the
            // walk, once its spot check passes (rule 3).
            if let Some(short) = &before
                && let Some((second, kinds)) = &short.complete
                && self.in_doubt(short.count)
            {
                return self.split(*second, kinds, short.count, Some(short.count));
            }
            return self.advance(None);
        };
        let full = acc.received >= self.page;
        if full {
            self.full = self.full.max(acc.received);
        }
        if full || (self.begun && acc.new > 0) {
            self.outgrows(oldest);
        }
        self.begun |= acc.new > 0;
        let grows = full && self.page < self.most;
        self.still = grows && acc.new == 0;
        // The full page before was of this second alone, and a larger one brought the same events.
        let again = acc.new == 0 && self.full > 0 && acc.received >= self.full;
        if full && !grows && oldest == acc.newest {
            self.seen.clear();
            return self.saturated(oldest, &acc.kinds_at_oldest);
        }
        if grows {
            // From a smaller first page (`starts_at`) it comes to the usual one, and not past it.
            let usual = if self.page < self.first {
                self.first
            } else {
                self.most
            };
            self.page = self.page.saturating_mul(2).min(usual).min(self.most);
        } else if again && self.full >= self.first.min(PAGE_START) {
            // Asked for more than the full page before, the relay gave the same events: it cut both there, in this
            // second.
            self.cuts(acc.received);
            self.seen.clear();
            return self.saturated(oldest, &acc.kinds_at_oldest);
        } else if acc.new == 0 {
            // A short page of ids already seen, all at `until`: that second is complete (rule 2), unless the next
            // page shows a cut.
            self.seen.clear();
            let count = acc.received;
            // A page under the usual first one is full by its own size: that is a doubt, as two short pages are, and no cut.
            let same = same || again;
            if same && until <= self.window.t_from && self.in_doubt(count) {
                return self.split(until, &acc.kinds_at_oldest, count, Some(count));
            }
            // A cut can have made it only when the page before was short with the same count.
            self.short = same.then_some(Short {
                count,
                complete: Some((until, acc.kinds_at_oldest)),
            });
            return self.advance(until.checked_sub(1));
        }
        if !full {
            self.short = Some(Short {
                count: acc.received,
                complete: None,
            });
        }
        // Rule 2: the oldest second is asked again, and its ids seen so far are not new.
        if oldest != until {
            self.seen.clear();
        }
        self.seen.extend(acc.at_oldest);
        self.advance(Some(oldest));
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

    /// The relay cut an answer at `count` events: no request of the walk asks more.
    fn cuts(&mut self, count: usize) {
        self.most = self.most.min(count);
        self.page = self.page.min(self.most);
        self.cut = Some(self.most);
    }

    /// The last second of the window with events gave `count` of them twice and nothing else, and no answer of the relay
    /// had more: it can be a cut that no later page shows.
    fn in_doubt(&self, count: usize) -> bool {
        count >= CUT_MIN && self.can_be_cut(count)
    }

    /// The relay can have cut an answer of `count` events: its cut is not known, and it gave no larger one.
    fn can_be_cut(&self, count: usize) -> bool {
        self.cut.is_none() && self.given.is_some_and(|given| given <= count)
    }

    /// The second that rule 2 took as complete, while the relay can have cut it: only a page below shows that.
    fn doubt(&self) -> Option<u64> {
        let short = self.short.as_ref().filter(|s| self.can_be_cut(s.count))?;
        short.complete.as_ref().map(|(second, _)| *second)
    }

    /// A full page inside `second` with `present` kinds: the second is asked kind by kind.
    fn saturated(&mut self, second: u64, present: &BTreeSet<Kind>) {
        self.split(second, present, self.page, None);
    }

    fn split(&mut self, second: u64, present: &BTreeSet<Kind>, page: usize, left: Option<usize>) {
        let mut split = Split {
            second,
            ask: Vec::new(),
            queue: VecDeque::new(),
            filled: Vec::new(),
            open: false,
            page,
            left,
        };
        split.full(self.kinds.as_deref(), present);
        // In doubt the kinds present answer first: that others remain shows only when these bring more.
        split.open &= left.is_none() || present.is_empty();
        self.split_next(split);
    }

    fn split_page(&mut self, mut split: Split, acc: &Acc) {
        if let Some(left) = split.left {
            split.left = left.checked_sub(acc.received);
            split.open |= split.left.is_none() && self.kinds.is_none();
        }
        if acc.received >= split.page {
            let ask = mem::take(&mut split.ask);
            split.full(Some(&ask), &acc.kinds_at_oldest);
        }
        self.split_next(split);
    }

    fn split_next(&mut self, mut split: Split) {
        if let Some(ask) = split.queue.pop_front() {
            split.ask = ask;
            self.mode = Mode::Split(split);
            return;
        }
        let below = split.second.checked_sub(1);
        if split.open || !split.filled.is_empty() {
            self.name(split);
        }
        self.advance(below);
    }

    /// The start of what a walk that got down to `walked` has read: a second in `doubt` is not read.
    fn read_from(&self, walked: u64) -> u64 {
        self.doubt()
            .map_or(walked, |second| walked.max(second.saturating_add(1)))
    }

    /// The second of `split` is a gap.
    fn name(&mut self, mut split: Split) {
        split.filled.sort_unstable();
        self.gaps.push(Gap {
            second: split.second,
            kinds: split.filled,
        });
    }

    /// The walk goes on at `until`, or ends at `None` or at an `until` below `since`; a spot check comes first at the
    /// end and every `CHECK_EVERY` pages or `CHECK_EVENTS` events.
    fn advance(&mut self, until: Option<u64>) {
        let until = until.filter(|u| *u >= self.window.t_from);
        // [read, checked) is read now, but for the gaps. At the end of the window no page follows that could show a
        // cut, so no second is in doubt there: the next walk would come to the same end.
        let read = until.map_or(self.window.t_from, |u| self.read_from(u + 1));
        let due = self.pages_since_check >= CHECK_EVERY || self.events_since_check >= CHECK_EVENTS;
        match until {
            Some(until) if !due || read >= self.checked => self.mode = Mode::Walk { until },
            _ if read >= self.checked => self.mode = Mode::End(self.finished()),
            resume => self.check(read, resume.map_or(After::End, After::Walk)),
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
            None if self.refused => (
                self.full.max(PAGE_START),
                Some(self.full).filter(|full| *full > 0),
            ),
            Some(cut) if cut < CUT_MIN => (self.first, None),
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
            out_of_filter: self.out_of_filter,
            page,
            cut,
            seam: self.seam.clone(),
        }
    }
}

impl Split {
    /// `ask` (`None`: every kind) came back as a full page of this second; `present`: the kinds asked of its events,
    /// never a kind at `skip` (`Walk::on_skipped`) or an ephemeral kind (`Walk::read`).
    fn full(&mut self, ask: Option<&[Kind]>, present: &BTreeSet<Kind>) {
        if let Some(ask) = ask
            && (ask.len() == 1 || present.is_empty())
        {
            // One kind fills a page alone. Or no kind asked was on the page, only events of a kind at `skip` from a
            // relay that ignores `kinds`: asking again gets the same page, so each kind asked stays a gap.
            self.filled.extend_from_slice(ask);
            return;
        }
        self.queue.extend(present.iter().map(|k| vec![*k]));
        match ask {
            None => self.open = true,
            Some(ask) => {
                let rest: Vec<Kind> = ask
                    .iter()
                    .filter(|k| !present.contains(k))
                    .copied()
                    .collect();
                if !rest.is_empty() {
                    self.queue.push_back(rest);
                }
            }
        }
    }
}
