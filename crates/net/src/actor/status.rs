//! The status snapshot of one actor: the values of the per-relay status row that live only in the RAM of the actor
//! (docs/spec/flow.md#status, docs/spec/data.md#postgresql, `relay_status`). The actor changes one `watch` value in
//! place where a value changes; `Handle::status` clones it, and reads `host_wait` from the per-address table and
//! `limit_zero_ignored` from the mark of the actor, so a reader sends no message and holds no lock past the clone, and
//! the actor never waits for a reader. Every field is a net type: collect maps them to its row, and adds the columns
//! that it knows itself. No field holds relay text: a reason is a name of docs/spec/census.md#check-result, a refusal
//! its class.

use std::time::Duration;

use bigbrotr_core::policy::KindList;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::relay_state::CheckReason;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;

use crate::metrics::StateLabel;

/// A UTC day in milliseconds: the day counters start again at 0 at its change.
const DAY_MS: i64 = 86_400_000;

/// The socket state of docs/spec/collect.md#backoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Socket {
    /// No live connection yet, or none until the next probe: the state of an actor at its start, and of one whose relay
    /// refuses to be read (docs/spec/collect.md#backoff, rule 8) or was flagged `broad filters refused`.
    Probe,
    /// The live socket is open.
    Connected,
    /// The wait of the failure or the violation ladder runs.
    Backoff,
    /// The refusal pause of the host holds the live socket or its subscription.
    Refused,
    /// The dial of the live socket waits for a new connection of the budget of the relay or of its host
    /// (docs/spec/collect.md#limits).
    Spent,
    /// No live place on the address: the address cap of docs/spec/collect.md#limits.
    Revisit,
}

impl Socket {
    /// The value of the `socket` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Socket::Probe => "probe",
            Socket::Connected => "connected",
            Socket::Backoff => "backoff",
            Socket::Refused => "refused",
            Socket::Spent => "spent",
            Socket::Revisit => "revisit",
        }
    }
}

/// Why the live part has no live socket and dials none until a probe of the relay passes: the relay refuses what live asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoLive {
    /// It lets nobody read without a login, or not this key (docs/spec/collect.md#backoff, rule 8).
    AuthRequired,
    /// It closed the last live `REQ` with `blocked:`, on the open filter, the only one that the kind levels ask (the same
    /// rule). One answer can be of the moment: collect stores none, so a new start asks again.
    Blocked,
    /// The last probe flagged it `broad filters refused` (docs/spec/collect.md#class).
    BroadFiltersRefused,
}

/// The kinds that a `REQ` asks: of live (docs/spec/collect.md#live-filter), and of history (#class, "The second
/// filter").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReqFilter {
    /// The kept kinds, few enough to list them all (`core::policy::Kinds::Kept`).
    Kept,
    /// The kinds that are known (`core::policy::LiveLists`).
    Known,
    /// The known kinds that a relay serves to anyone, on a relay that did not take `Known`.
    Public,
    /// All kinds.
    All,
}

impl ReqFilter {
    /// The value of the columns `live_filter` and `history_filter`.
    pub fn as_str(self) -> &'static str {
        match self {
            ReqFilter::Kept => "kept",
            ReqFilter::Known => "known",
            ReqFilter::Public => "public",
            ReqFilter::All => "all",
        }
    }
}

/// The place of one live part in `bb_net_sockets{state}`: one in the series of its socket state, from the start of
/// the part to its end.
pub(super) struct Counted {
    family: Family<StateLabel, Gauge>,
    state: Socket,
}

impl Counted {
    /// A live part that starts in `state`.
    pub(super) fn new(family: Family<StateLabel, Gauge>, state: Socket) -> Self {
        series(&family, state).inc();
        Self { family, state }
    }

    /// The part is in `state` now.
    pub(super) fn set(&mut self, state: Socket) {
        if state != self.state {
            series(&self.family, self.state).dec();
            series(&self.family, state).inc();
            self.state = state;
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        series(&self.family, self.state).dec();
    }
}

fn series(family: &Family<StateLabel, Gauge>, state: Socket) -> Gauge {
    family
        .get_or_create(&StateLabel {
            state: state.as_str().to_owned(),
        })
        .clone()
}

/// The outcome of the last new connection of the actor, either part (`relay_status.outcome`): the upgrade answered,
/// or the dial failed with its reason; a refused answer on any socket of the actor is the newest outcome too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Answered,
    Failed(CheckReason),
    Refused(Refusal),
}

/// Why the last connection of a relay failed (`relay_status.last_error`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Check(CheckReason),
    /// The Tor proxy of this installation (`DialError::ProxyUnreachable`): no failure of the relay.
    Proxy,
    /// The network of this installation took no new connection (`OwnFault::Path`): no failure of the relay either.
    Path,
}

impl From<CheckReason> for Fault {
    fn from(reason: CheckReason) -> Fault {
        Fault::Check(reason)
    }
}

/// The values of one relay's status row that only its actor knows. Times are Unix milliseconds of the actor's clock.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub socket: Socket,
    pub outcome: Option<Outcome>,
    pub outcome_at_ms: Option<i64>,
    /// Failed new connections in a row, either part; an answered one sets it to 0, a refused one leaves it.
    pub failed_run: u32,
    /// The connection attempts of the live part since its last successful request (docs/spec/collect.md#backoff):
    /// one per dial, so one per lookup of the relay's name.
    pub attempts: u32,
    /// The time of the next connection attempt of the live part, while it waits (`Backoff`, `Refused`, `Revisit`).
    pub next_attempt_ms: Option<i64>,
    /// The last failure: a dial that failed, or a live socket that ended.
    pub last_error: Option<Fault>,
    /// `EVENT` messages a second on the live socket, over the last `RATE_SPAN` of the actor; 0 without a socket.
    pub live_rate: f64,
    /// The arrival time of the last `EVENT` on the live socket.
    pub live_event_at_ms: Option<i64>,
    /// The events that the live token bucket holds, from 0 to its burst.
    pub bucket: f64,
    /// The history permits that the actor holds now: the reservations of its request and of its samples.
    pub credit_bytes: u64,
    /// Whether the relay refuses a question that names no id: a probe found it, or an event came to one (`false`). `None`:
    /// nobody knows. The one place that says whether "nothing" is an answer of the relay (docs/spec/collect.md#live-proof).
    pub broad_filters_refused: Option<bool>,
    /// The relay refused to be read without a login: the last live `REQ` of each filter, or step 1 of the last probe.
    /// `None` before either said something.
    pub auth_required: Option<bool>,
    /// `None`: the live part has its socket, or goes for one.
    pub no_live: Option<NoLive>,
    /// The count at which the relay cut a page (docs/spec/collect.md#req-walk, rule 4); `None`: it cut none since its
    /// last probe.
    pub page: Option<u32>,
    /// When the relay was first seen to leave events out of its answers (`Seen::leaves_out`).
    pub leaves_out_ms: Option<i64>,
    /// The relay ignores `limit:0` (`Ctx::limit_zero_ignored`): each live `REQ` to it asks from now, so live misses the
    /// events that come late (docs/spec/collect.md#live), and the daily walk brings them (#recent-walk).
    pub limit_zero_ignored: bool,
    /// Since when live reads the relay with no break and no login: a live subscription with no `since` is open that the
    /// relay answered with its `EOSE`, on a socket that is not authenticated, and no recovery is left to ask. `None` in
    /// every other case. Also a renewal is a break: an event that comes late between its `CLOSE` and its `REQ` is in no
    /// recovery.
    pub live_since_ms: Option<i64>,
    /// The filter of the last live subscription that the relay took; `None` before the first.
    pub live_filter: Option<ReqFilter>,
    /// The list of kinds that this filter names; `None`: the policy alone says its kinds.
    pub live_list: Option<KindList>,
    /// The UTC day of the three day counters below, in days since 1970-01-01.
    pub day: i64,
    /// The bytes of the messages read on the history socket that day.
    pub served_today: u64,
    /// History requests that ended after `Ctx::silent` of silence that day.
    pub silence_closes: u32,
    /// The time the live socket was not read that day (`bb_net_read_pause_seconds_total`).
    pub read_pause: Duration,
    /// A history request of the actor waits for its host: for the request ceiling of the host, or in the dial of the
    /// history socket for a new connection of the relay or of the host (`Table::holding`). collect
    /// counts the host in `stages.hosts.holding` (docs/spec/flow.md#status, the bottleneck rule, step 3). A wait for
    /// credit or for the bandwidth budget is no wait for the host, nor is a live request that waits for the ceiling,
    /// nor any wait while collect holds the relay (`Handle::hold_history`): the request waits for collect too. The
    /// refusal pause of the host is not in it either: collect reads it from `Table::paused`.
    pub host_wait: bool,
}

impl Status {
    /// The status of an actor that starts at `unix_ms`.
    pub(super) fn new(unix_ms: i64) -> Self {
        Self {
            socket: Socket::Probe,
            outcome: None,
            outcome_at_ms: None,
            failed_run: 0,
            attempts: 0,
            next_attempt_ms: None,
            last_error: None,
            live_rate: 0.0,
            live_event_at_ms: None,
            bucket: 0.0,
            credit_bytes: 0,
            broad_filters_refused: None,
            auth_required: None,
            no_live: None,
            page: None,
            leaves_out_ms: None,
            limit_zero_ignored: false,
            live_since_ms: None,
            live_filter: None,
            live_list: None,
            day: unix_ms.div_euclid(DAY_MS),
            served_today: 0,
            silence_closes: 0,
            read_pause: Duration::ZERO,
            host_wait: false,
        }
    }

    /// At a new UTC day the day counters start again at 0.
    pub(super) fn roll(&mut self, unix_ms: i64) {
        let day = unix_ms.div_euclid(DAY_MS);
        if day != self.day {
            self.day = day;
            self.served_today = 0;
            self.silence_closes = 0;
            self.read_pause = Duration::ZERO;
        }
    }
}

/// The live rate over spans of `RATE_SPAN`: the `EVENT` messages of the span that ended, over its length.
pub(super) const RATE_SPAN: Duration = Duration::from_secs(10);

/// The `EVENT` messages of the live socket in the span that runs.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rate {
    from: Duration,
    events: u64,
}

impl Rate {
    pub(super) fn new(now: Duration) -> Self {
        Self {
            from: now,
            events: 0,
        }
    }

    pub(super) fn event(&mut self) {
        self.events += 1;
    }

    /// The end of the span that runs.
    pub(super) fn ends_at(&self) -> Duration {
        self.from + RATE_SPAN
    }

    /// The rate of the span, when it ended at `now`; the next span starts at `now`.
    pub(super) fn roll(&mut self, now: Duration) -> Option<f64> {
        let span = now.saturating_sub(self.from);
        if span < RATE_SPAN {
            return None;
        }
        let events = f64::from(u32::try_from(self.events).unwrap_or(u32::MAX));
        let rate = events / span.as_secs_f64();
        *self = Self::new(now);
        Some(rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The day counters start again at 0 at the UTC day change, and only then; the other values stay. Source of
    /// truth: the UTC day boundaries, by hand (1,700,006,400 s is 2023-11-15T00:00:00Z).
    #[test]
    fn day_counters_start_again_at_the_utc_day_change() {
        let midnight_ms = 1_700_006_400_000;
        let mut s = Status::new(midnight_ms - 1);
        s.served_today = 5;
        s.silence_closes = 2;
        s.read_pause = Duration::from_millis(41);
        s.attempts = 3;
        s.roll(midnight_ms - 1);
        assert_eq!((s.served_today, s.silence_closes), (5, 2));
        s.roll(midnight_ms);
        assert_eq!(
            (s.served_today, s.silence_closes, s.read_pause, s.attempts),
            (0, 0, Duration::ZERO, 3)
        );
        assert_eq!(s.day, 1_700_006_400 / 86_400);
    }

    /// The rate is the events of a whole span over its length; a span that has not ended gives none. Source of
    /// truth: counts and times by hand.
    #[test]
    fn rate_of_each_span() {
        let mut r = Rate::new(Duration::ZERO);
        for _ in 0..25 {
            r.event();
        }
        assert_eq!(r.roll(Duration::from_secs(9)), None);
        assert_eq!(r.roll(Duration::from_secs(10)), Some(2.5));
        assert_eq!(r.ends_at(), Duration::from_secs(20));
        assert_eq!(r.roll(Duration::from_secs(20)), Some(0.0));
    }
}
