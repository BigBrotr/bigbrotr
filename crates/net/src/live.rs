//! The live filter and the brakes of a live socket as pure state on an injected clock (docs/spec/collect.md#live):
//! the kinds that the live `REQ` asks for, whether an answer to `limit:0` is a page of the store, the token bucket of a
//! relay, and the spans in which the actor did not read the socket, with the pause limit and the 60 s restart. No
//! socket, no task: the actor gives each the time of its clock (`addr::Clock::now`) and asks what to do.

use std::collections::VecDeque;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{Kind, KindPolicy, Level};

/// The most kinds that a live `REQ` lists (start value, docs/spec/config.md#filters).
pub const KEPT_MAX: usize = 64;
/// The most runs that the `skipped` note of a session row holds (docs/spec/collect.md#sessions). Past it the two runs
/// with the fewest kept kinds between them become one: the note can name a kept kind as skipped, which makes only its
/// absence unknown, never a skipped kind as kept. So the note is at most 907 B: 64 runs of at most 13 B
/// (`[65534,65535]`), 63 commas, 2 brackets and the 10 B of `"skipped":`.
pub const RUNS_MAX: usize = 64;

/// An event of an answer to `{"limit":0}` created more than this before it arrives counts as one of the store of the
/// relay (start value).
pub const STORED_AGE_S: u64 = 120;
/// With this many such events in the first 30 s of the answer, the relay sent a page of its store (start value). Fewer
/// show nothing: a relay that obeys can send its `EOSE` late or never and pass on live events meanwhile, old ones too.
pub const STORED_EVENTS: u64 = 200;

/// The old events of one answer to `{"limit":0}`, which show whether the relay ignores the `limit`
/// (docs/spec/collect.md#live). The caller gives it only the events of the first 30 s after the request.
#[derive(Debug, Default)]
pub struct Stored(u64);

impl Stored {
    /// An event created at `created_at` (`None`: not known, as it failed admission) that arrived at `now_s`.
    pub fn event(&mut self, created_at: Option<u64>, now_s: u64) {
        if created_at.is_some_and(|at| at.saturating_add(STORED_AGE_S) < now_s) {
            self.0 = self.0.saturating_add(1);
        }
    }

    /// The relay ignores `limit:0`.
    pub fn is_page(&self) -> bool {
        self.0 >= STORED_EVENTS
    }
}

/// What a `REQ` asks for, by the kind policy (docs/spec/collect.md#live, "The filter"), and the note of the `filter`
/// column of each session, live, `req` or `neg` (docs/spec/collect.md#sessions): `of` for the requests of the live
/// socket and the note of the live rows, `history` for the history sessions and the note of every `req` or `neg` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kinds {
    /// At most `KEPT_MAX` kinds are at a level other than `skip`: the `REQ` lists them, so the relay sends nothing
    /// else, and every other kind is skipped.
    Kept(Arc<[Kind]>),
    /// More kinds are kept: the `REQ` asks for all kinds, and admission drops the skipped ones. NIP-01 filters have no
    /// negation. The skipped kinds as at most `RUNS_MAX` sorted runs: the ephemeral kinds alone are 10,000.
    Skipped(Vec<RangeInclusive<u16>>),
}

impl Kinds {
    /// The kinds of `policy`. A `KindPolicy` holds the resolved level of each kind, not its `default`: the kinds
    /// listed are those at a level other than `skip`, which are at most `KEPT_MAX` with `default = "skip"` and a short
    /// list, and with another default only when its rules skip all but `KEPT_MAX` kinds.
    pub fn of(policy: &KindPolicy) -> Self {
        Self::kept_by(|k| policy.level(k) != Level::Skip)
    }

    /// The kinds of a history session, a REQ walk or a NIP-77 session, and the note of every `req` or `neg` row: those
    /// of `of` but the ephemeral ones. Relays do not store ephemeral events, so history never asks for them, and an
    /// ephemeral kind named at `full` or `meta` is kept from live only: its history coverage stays unknown
    /// (docs/spec/collect.md#levels). The `req` rows of the live socket (its recovery, its early events) note these
    /// kinds too, though their requests ask those of `of`.
    pub fn history(policy: &KindPolicy) -> Self {
        Self::kept_by(|k| policy.level(k) != Level::Skip && k.class() != Some(KindClass::Ephemeral))
    }

    fn kept_by(kept: impl Fn(Kind) -> bool) -> Self {
        // Only the first `KEPT_MAX` + 1 kept kinds: one more says that the `REQ` asks for all kinds.
        let listed: Vec<Kind> = (0..=u16::MAX)
            .map(Kind)
            .filter(|&k| kept(k))
            .take(KEPT_MAX + 1)
            .collect();
        if listed.len() <= KEPT_MAX {
            return Self::Kept(listed.into());
        }
        let skipped = (0..=u16::MAX).filter(|&k| !kept(Kind(k)));
        Self::Skipped(at_most(runs(skipped), RUNS_MAX))
    }

    /// The `kinds` of the request: of the live `REQ` and its recovery, or of a REQ walk; `None` asks for all kinds.
    pub fn asked(&self) -> Option<Arc<[Kind]>> {
        match self {
            Self::Kept(kinds) => Some(Arc::clone(kinds)),
            Self::Skipped(_) => None,
        }
    }

    /// The member of the `filter` column: `"kept":[[a,b],...]`, or `"skipped":[[a,b],...]`, the kinds as sorted
    /// closed runs; empty when no kind is skipped.
    pub fn note(&self) -> String {
        let (key, runs) = match self {
            Self::Kept(kinds) => ("kept", runs(kinds.iter().map(|k| k.0))),
            Self::Skipped(runs) if runs.is_empty() => return String::new(),
            Self::Skipped(runs) => ("skipped", runs.clone()),
        };
        let runs: Vec<String> = runs
            .iter()
            .map(|r| format!("[{},{}]", r.start(), r.end()))
            .collect();
        format!(r#""{key}":[{}]"#, runs.join(","))
    }
}

/// The sorted kinds `kinds` as closed runs.
fn runs(kinds: impl Iterator<Item = u16>) -> Vec<RangeInclusive<u16>> {
    let mut runs: Vec<RangeInclusive<u16>> = Vec::new();
    for k in kinds {
        match runs.last_mut() {
            Some(run) if run.end().checked_add(1) == Some(k) => *run = *run.start()..=k,
            _ => runs.push(k..=k),
        }
    }
    runs
}

/// `runs` (sorted, apart) in at most `max` runs: the gaps with the fewest kinds are filled, the first one on a tie.
fn at_most(runs: Vec<RangeInclusive<u16>>, max: usize) -> Vec<RangeInclusive<u16>> {
    if runs.len() <= max {
        return runs;
    }
    let fill = runs.len() - max;
    let mut gaps: Vec<(u16, usize)> = runs
        .windows(2)
        .enumerate()
        .map(|(i, w)| (*w[1].start() - *w[0].end(), i))
        .collect();
    gaps.sort_unstable();
    let mut filled = vec![false; gaps.len()];
    for &(_, i) in &gaps[..fill] {
        filled[i] = true;
    }
    let mut out: Vec<RangeInclusive<u16>> = Vec::with_capacity(max);
    for (i, run) in runs.into_iter().enumerate() {
        match out.last_mut() {
            Some(last) if filled[i - 1] => *last = *last.start()..=*run.end(),
            _ => out.push(run),
        }
    }
    out
}

/// The live pause limit: more unread time than this within `PAUSE_WINDOW` ends the live session (start values).
pub const PAUSE_LIMIT: Duration = Duration::from_secs(10);
pub const PAUSE_WINDOW: Duration = Duration::from_secs(60);
/// After the pause limit ended a session, the next one starts after this much reading without a pause.
pub const RESTART: Duration = Duration::from_secs(60);
/// "More than" the limit, at the step of the tokio timer: an unread total of exactly `PAUSE_LIMIT` is not over it, so
/// a brake that frees at that instant keeps the session.
const TICK: Duration = Duration::from_millis(1);
/// The unread spans that `Pauses` keeps. Past it the two spans with the shortest read between them become one: the
/// read time between them counts as unread, so the sum can only grow and a session can only end earlier, never cover
/// more. A relay above the bucket stops the reads about 500 times a second; without the cap each socket would hold
/// tens of thousands of spans.
const SPANS: usize = 64;

/// A token bucket in time: each event costs `1 s / per_s`, and the bucket holds `burst` events of credit. Integer
/// nanoseconds, so 500 a second is exactly 2 ms an event.
#[derive(Clone, Debug)]
pub struct Bucket {
    cost: Duration,
    cap: Duration,
    credit: Duration,
    at: Duration,
}

impl Bucket {
    /// A full bucket at `now`. A rate of 0 counts as 1 a second, a burst of 0 as 1 event.
    pub fn new(per_s: u32, burst: u32, now: Duration) -> Self {
        let cost = Duration::from_secs(1) / per_s.max(1);
        let cap = cost.saturating_mul(burst.max(1));
        Self {
            cost,
            cap,
            credit: cap,
            at: now,
        }
    }

    fn fill(&mut self, now: Duration) {
        let earned = now.saturating_sub(self.at);
        self.credit = self.credit.saturating_add(earned).min(self.cap);
        self.at = self.at.max(now);
    }

    /// `None` while one event may pass at `now`; else the instant at which the next one may.
    pub fn wait(&mut self, now: Duration) -> Option<Duration> {
        self.fill(now);
        (self.credit < self.cost).then(|| now + (self.cost - self.credit))
    }

    /// One event read at `now`. It is taken also from an empty bucket: the event is read, and the next read waits.
    pub fn take(&mut self, now: Duration) {
        self.fill(now);
        self.credit = self.credit.saturating_sub(self.cost);
    }

    /// The events that the bucket holds at `now`, from 0 to its burst.
    pub fn level(&mut self, now: Duration) -> f64 {
        self.fill(now);
        self.credit.as_secs_f64() / self.cost.as_secs_f64()
    }
}

#[derive(Clone, Copy, Debug)]
struct Unread {
    from: Duration,
    to: Duration,
    /// Unix milliseconds of `from`: the instant that a session ended by the limit writes.
    from_ms: i64,
    /// The token bucket of the relay held the reads in this span (`Pass::bucket`).
    bucket: bool,
}

/// A pass of the live pause limit (`Pauses::passed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pass {
    /// The Unix milliseconds at which reading first stopped in the window: where the live session ends.
    pub first_ms: i64,
    /// The token bucket of the relay held the reads in some of the unread time of the window, so the relay's own rate
    /// passed the limit: the pass counts for the no-thrash rule. Without it only waits on collect's side passed it (a
    /// permit, the message pool, a hold, the channel), which are no fault of the relay and close nothing
    /// (docs/spec/collect.md#live, rule 3).
    pub bucket: bool,
}

impl Unread {
    /// The part of this span in the window that ends at `now`.
    fn within(&self, now: Duration) -> Duration {
        let start = self.from.max(now.saturating_sub(PAUSE_WINDOW));
        self.to.min(now).saturating_sub(start)
    }
}

/// The spans in which the actor did not read one live socket, for the pause limit (docs/spec/collect.md#live, rules
/// 1 and 2).
#[derive(Clone, Debug)]
pub struct Pauses {
    /// Ended spans that still reach into the window, oldest first.
    spans: VecDeque<Unread>,
    /// The stop that runs: reading stopped then (clock time, Unix milliseconds) and has not resumed.
    stop: Option<(Duration, i64)>,
    /// The part of that stop that counts: all of it until a pass of the limit, none after. So a long stop passes
    /// the limit once, and a relay above the bucket, whose reads stop again after each token, passes it every 10 s.
    counts: Option<(Duration, i64)>,
    /// The token bucket held the stop that runs in its part that counts (`bucket_holds`).
    bucket: bool,
    /// The start of the reading that runs; meaningful while no stop runs.
    read_since: Duration,
}

impl Pauses {
    /// A socket read from `now` on.
    pub fn new(now: Duration) -> Self {
        Self {
            spans: VecDeque::new(),
            stop: None,
            counts: None,
            bucket: false,
            read_since: now,
        }
    }

    /// Reading stops at `now` (`now_ms` in Unix milliseconds). `false` when it was stopped already.
    pub fn stop(&mut self, now: Duration, now_ms: i64) -> bool {
        if self.stop.is_some() {
            return false;
        }
        self.stop = Some((now, now_ms));
        self.counts = self.stop;
        self.bucket = false;
        true
    }

    /// The token bucket of the relay holds the stop that runs: a pass of the limit with this stop in its window is
    /// the relay's (`Pass::bucket`). Nothing while reading runs, or after the pass of this stop.
    pub fn bucket_holds(&mut self) {
        self.bucket |= self.counts.is_some();
    }

    /// Reading resumes at `now`. The length of the stop that ends, `None` when reading ran.
    pub fn resume(&mut self, now: Duration) -> Option<Duration> {
        let (from, _) = self.stop.take()?;
        let counted = self.counts.take();
        let bucket = std::mem::take(&mut self.bucket);
        let to = now.max(from);
        // A stop that freed at the instant it began read nothing less: it is no pause, and no restart waits for it.
        if to > from {
            self.read_since = now;
        }
        if let Some((from, from_ms)) = counted
            && to > from
        {
            let span = Unread {
                from,
                to,
                from_ms,
                bucket,
            };
            self.keep(span, now);
        }
        Some(to - from)
    }

    /// While reading is stopped: the Unix milliseconds at which it stopped, the last instant read.
    pub fn stopped_ms(&self) -> Option<i64> {
        self.stop.map(|(_, ms)| ms)
    }

    fn keep(&mut self, span: Unread, now: Duration) {
        self.spans
            .retain(|s| s.to > now.saturating_sub(PAUSE_WINDOW));
        self.spans.push_back(span);
        if self.spans.len() > SPANS {
            let closest = (1..self.spans.len())
                .min_by_key(|&i| self.spans[i].from.saturating_sub(self.spans[i - 1].to))
                .unwrap_or(1);
            let later = self.spans.remove(closest);
            if let (Some(later), Some(earlier)) = (later, self.spans.get_mut(closest - 1)) {
                earlier.to = later.to;
                earlier.bucket |= later.bucket;
            }
        }
    }

    /// The unread time that counts in the window that ends at `now`.
    pub fn unread(&self, now: Duration) -> Duration {
        let ended: Duration = self.spans.iter().map(|s| s.within(now)).sum();
        let running = self.counts.map_or(Duration::ZERO, |(from, from_ms)| {
            Unread {
                from,
                to: now,
                from_ms,
                bucket: self.bucket,
            }
            .within(now)
        });
        ended + running
    }

    /// While a stop that counts runs: the instant at which the unread total passes the limit if it goes on. The
    /// running span grows at rate 1; an ended span leaves the window at rate 1 from 60 s after its start to 60 s after
    /// its end. The ended spans are disjoint, oldest first, and all before the running one, so at most one leaves at a
    /// time: the total grows at rate 1 outside those leaving times and stays flat inside them. The walk goes over
    /// them in order, so a long flat time costs one step, not one step per millisecond.
    pub fn over_at(&self, now: Duration) -> Option<Duration> {
        self.counts?;
        let need = PAUSE_LIMIT + TICK;
        let mut t = now;
        let mut total = self.unread(now);
        for s in &self.spans {
            let leaves_from = (s.from + PAUSE_WINDOW).max(t);
            let leaves_to = s.to + PAUSE_WINDOW;
            if leaves_to <= t {
                continue;
            }
            let rise = leaves_from - t;
            if total + rise >= need {
                break;
            }
            total += rise;
            t = leaves_to;
        }
        Some(t + need.saturating_sub(total))
    }

    /// The pause limit passed at `now`: the instant at which reading first stopped in the window, which is where the
    /// live session ends, and whether the token bucket held some of that unread time. The sum starts again with the
    /// next stop, so each pass counts once (the no-thrash rule counts those of the bucket).
    pub fn passed(&mut self, now: Duration) -> Option<Pass> {
        if self.unread(now) <= PAUSE_LIMIT {
            return None;
        }
        let mut inside = self.spans.iter().filter(|s| !s.within(now).is_zero());
        let first = inside.clone().next().map(|s| s.from_ms);
        let bucket = inside.any(|s| s.bucket) || self.bucket;
        let first = first.or(self.counts.map(|(_, ms)| ms));
        self.spans.clear();
        self.counts = None;
        self.bucket = false;
        first.map(|first_ms| Pass { first_ms, bucket })
    }

    /// While reading runs: the instant at which it has run `RESTART` without a pause.
    pub fn may_start(&self) -> Option<Duration> {
        match self.stop {
            Some(_) => None,
            None => Some(self.read_since + RESTART),
        }
    }
}

#[cfg(test)]
mod tests;
