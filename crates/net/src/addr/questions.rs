//! How many questions a server gets, and how far apart. At most `Part::questions` of the process wait for their answer at
//! one server; a server that tells us to slow down gets them one by one, `Gap` apart. The server is the address that
//! the host of a relay answers on, as one machine can stand behind many names; on a shared address of a CDN it is the host.

use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use bigbrotr_core::refusal::{Pause, Refusal};
use bigbrotr_core::url::RelayUrl;

use super::{Inner, State, Table};
use crate::metrics::AnswerLabel;

/// The default of the key `[resources] questions_at_once`. Of three servers asked in the field, one gave twice as much to 2
/// questions as to 1 and no more to 4.
pub const QUESTIONS_AT_ONCE: usize = 2;

/// The first gap (start value).
const FIRST: Duration = Duration::from_secs(3);
/// After so long without a refusal the gap is half (start value).
const QUIET: Duration = Duration::from_secs(600);
/// The longest gap (start value): with the quiet time a server is still asked a few times an hour.
const LONGEST: Duration = Duration::from_secs(3_600);

/// How far apart the questions to a host go since it told us to slow down: `FIRST`, twice as far each time that it says
/// so again, half as far after each `QUIET` in which it does not. So the pace settles around what the host takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Gap {
    /// The gap at `since`, the time of the last refusal; zero: none.
    then: Duration,
    since: Duration,
    /// When the last question went out.
    asked: Duration,
}

impl Gap {
    /// The gap at `now`; zero: the questions go as they come.
    fn at(self, now: Duration) -> Duration {
        let halves = now.saturating_sub(self.since).as_secs() / QUIET.as_secs();
        let gap = u32::try_from(halves)
            .ok()
            .and_then(|n| 1_u32.checked_shl(n))
            .map_or(Duration::ZERO, |parts| self.then / parts);
        if gap < FIRST { Duration::ZERO } else { gap }
    }

    /// The host refused a question at `now`.
    fn refused(&mut self, now: Duration) {
        self.then = (self.at(now) * 2).clamp(FIRST, LONGEST);
        self.since = now;
    }

    /// How long the next question waits at `now`; zero: it can go. After that long the gap can be shorter, never longer.
    fn left(self, now: Duration) -> Duration {
        let halved = QUIET.saturating_sub(Duration::from_secs(
            now.saturating_sub(self.since).as_secs() % QUIET.as_secs(),
        ));
        (self.asked + self.at(now)).saturating_sub(now).min(halved)
    }

    pub(super) fn is_none(self, now: Duration) -> bool {
        self.at(now).is_zero()
    }
}

/// Where the questions of a relay go.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Server {
    Address(IpAddr),
    Host(String),
}

/// The place of one question at its server, until the slot drops: whoever asks holds it to the end of the answer.
#[must_use = "a question goes out only with its slot"]
pub struct RequestSlot {
    /// `None`: the question takes no place.
    place: Option<(Arc<Inner>, Server)>,
}

impl fmt::Debug for RequestSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let server = self.place.as_ref().map(|(_, server)| server);
        f.debug_tuple("RequestSlot").field(&server).finish()
    }
}

impl Drop for RequestSlot {
    fn drop(&mut self) {
        let Some((table, server)) = self.place.take() else {
            return;
        };
        let mut state = table.state();
        if let Some(held) = state.questions.get_mut(&server) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                state.questions.remove(&server);
            }
        }
        drop(state);
        table.room.notify_waiters();
    }
}

/// Why a question cannot go now.
enum No {
    /// The refusal pause of the host runs.
    Paused(Pause),
    /// For this long; `None`: until a place at the server comes back.
    Wait(Option<Duration>),
}

impl State {
    fn server(&self, relay: &RelayUrl) -> Server {
        let open = self.host_sockets.get(relay.host());
        open.and_then(|open| open.address)
            .map_or_else(|| Server::Host(relay.host().to_owned()), Server::Address)
    }
}

impl Table {
    /// Waits until a question to `relay` can go. `Err`: the refusal pause of its host, when it runs or begins meanwhile. The
    /// silence of the relay counts from the send, never from this call.
    pub async fn request(&self, relay: &RelayUrl) -> Result<RequestSlot, Pause> {
        let [slot] = self.places(relay, false).await?;
        Ok(slot)
    }

    /// `request` for a question of history: while it waits, its relay counts in `holding`.
    pub(crate) async fn history_request(&self, relay: &RelayUrl) -> Result<RequestSlot, Pause> {
        let [slot] = self.places(relay, true).await?;
        Ok(slot)
    }

    /// `request` for two questions that go out at the same moment.
    pub async fn request_pair(&self, relay: &RelayUrl) -> Result<[RequestSlot; 2], Pause> {
        self.places(relay, false).await
    }

    /// The live `REQ` of `relay`. It takes no place and keeps no gap, so live never waits for history: only the refusal
    /// pause of the host holds it.
    pub(crate) fn live_request(&self, relay: &RelayUrl) -> Result<RequestSlot, Pause> {
        if let Some(pause) = self.paused(relay) {
            return Err(pause);
        }
        self.inner.metrics.requests.inc();
        Ok(RequestSlot { place: None })
    }

    /// Waits until `n` questions to `relay` could go together, or its host is paused, and takes nothing. A dial waits here
    /// before it opens a socket, so that no socket waits idle for its question.
    pub async fn request_room(&self, relay: &RelayUrl, n: usize) {
        self.wait(|| match self.room(relay, n, false) {
            Ok(_) | Err(No::Paused(_)) => Ok(()),
            Err(No::Wait(wait)) => Err(wait),
        })
        .await;
    }

    /// `request_room` for a question of history, as `history_request`.
    pub(crate) async fn history_request_room(&self, relay: &RelayUrl) {
        let mut held = None;
        self.wait(|| {
            let answer = match self.room(relay, 1, false) {
                Ok(_) | Err(No::Paused(_)) => Ok(()),
                Err(No::Wait(wait)) => Err(wait),
            };
            self.hold_while(answer.is_err(), &mut held, relay, |s| &mut s.holding);
            answer
        })
        .await;
    }

    async fn places<const N: usize>(
        &self,
        relay: &RelayUrl,
        is_history: bool,
    ) -> Result<[RequestSlot; N], Pause> {
        let mut held = None;
        self.wait(|| {
            let answer = match self.room(relay, N, true) {
                Ok(server) => Ok(Ok(std::array::from_fn(|_| RequestSlot {
                    place: server.clone().map(|s| (Arc::clone(&self.inner), s)),
                }))),
                Err(No::Paused(pause)) => Ok(Err(pause)),
                Err(No::Wait(wait)) => Err(wait),
            };
            let waits = is_history && answer.is_err();
            self.hold_while(waits, &mut held, relay, |s| &mut s.holding);
            answer
        })
        .await
    }

    /// `n` questions to `relay` now, or why not; `take`: they go. The server whose places they hold, none at a host of the
    /// user, which has as many as it is asked. More than the places of a server go when it has no question.
    fn room(&self, relay: &RelayUrl, n: usize, take: bool) -> Result<Option<Server>, No> {
        let (now, unix_ms) = (self.inner.clock.now(), self.inner.clock.unix_ms());
        let mut guard = self.inner.state();
        let state = &mut *guard;
        let (most, own) = (state.part.questions, state.own.hold(relay));
        let host = state.host(relay, unix_ms, &self.inner.metrics);
        if let (Some(_), Some(pause)) = (host.paused_for(unix_ms), host.pause) {
            return Err(No::Paused(pause));
        }
        let left = host.gap.left(now);
        if !left.is_zero() {
            return Err(No::Wait(Some(left)));
        }
        let server = (!own).then(|| state.server(relay));
        if let Some(server) = &server {
            let held = state.questions.get(server).copied().unwrap_or(0);
            if held > 0 && held + n > most {
                return Err(No::Wait(None));
            }
        }
        if take {
            state.host(relay, unix_ms, &self.inner.metrics).gap.asked = now;
            if let Some(server) = &server {
                *state.questions.entry(server.clone()).or_default() += n;
            }
            let sent = u64::try_from(n).unwrap_or(u64::MAX);
            self.inner.metrics.requests.inc_by(sent);
        }
        Ok(server)
    }

    /// The gap between two questions to the host of `relay` now; `None`: it did not tell us to slow down.
    pub fn gap_of(&self, relay: &RelayUrl) -> Option<Duration> {
        let now = self.inner.clock.now();
        let state = self.inner.state();
        let gap = state.hosts.get(relay.host())?.gap;
        (!gap.is_none(now)).then(|| gap.at(now))
    }

    /// `relay` answered `refusal` now, with its own wait `own_s`. One that asks for fewer questions makes the gap longer and
    /// holds the host for that long, or for `own_s`; any other is a no to us, and the pause of the host starts, or doubles in
    /// a run of them (`Pause::next`, `spread` as there). One that comes while a pause runs answers what was sent before
    /// it: it makes the pause as long as its own value at most. Returns the pause in force.
    pub fn refused(
        &self,
        relay: &RelayUrl,
        refusal: Refusal,
        own_s: Option<u32>,
        spread: i32,
    ) -> Pause {
        let (now, unix_ms) = (self.inner.clock.now(), self.inner.clock.unix_ms());
        let metrics = &self.inner.metrics;
        metrics
            .refused
            .get_or_create(&AnswerLabel::of(refusal))
            .inc();
        let mut state = self.inner.state();
        let host = state.host(relay, unix_ms, metrics);
        let own_s = refusal.obeyed_s(own_s);
        let pause = match (host.paused_for(unix_ms), host.pause) {
            (Some(_), Some(running)) => Pause {
                until_ms: (running.until_ms).max(unix_ms.saturating_add(i64::from(own_s) * 1_000)),
                wait_s: running.wait_s,
            },
            _ if refusal.is_too_fast() => {
                host.gap.refused(now);
                let gap_s = u32::try_from(host.gap.at(now).as_secs()).unwrap_or(u32::MAX);
                Pause::of(gap_s, own_s, unix_ms, spread)
            }
            _ => Pause::next(own_s, host.run_wait_s(unix_ms), unix_ms, spread),
        };
        if state.set_pause(relay, pause, unix_ms, metrics) {
            self.inner.room.notify_waiters();
        }
        pause
    }
}

#[cfg(test)]
mod tests;
