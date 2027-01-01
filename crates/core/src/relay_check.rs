//! What a connection to a relay says of it: each one is a check, and a check is one row. These rules take values and give
//! values: the answer that a connection got, when a silence counts, the state that follows, how long it holds and when
//! to look again. Who connects, and where the rows go, is not known here.

use crate::refusal::{Closed, Refusal};
use crate::url::Network;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// Two silences this far apart make `NoAnswer`.
const SECOND_SILENCE_MS: i64 = MINUTE_MS;
/// A witness can open its connection this long after a silence ended: it is asked when the silence is known.
const WITNESS_MS: i64 = 5_000;

/// What a connection got from the relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Answer {
    /// An event, the end of the stored ones, or a `CLOSED` that is none of the others.
    Online,
    AuthRequired,
    /// It says no to us: a block, a payment, a restriction.
    Refuses,
    /// Not now: it says nothing of how the relay is.
    Later,
    Silent,
}

impl Answer {
    pub fn word(self) -> &'static str {
        match self {
            Answer::Online => "online",
            Answer::AuthRequired => "auth_required",
            Answer::Refuses => "refuses",
            Answer::Later => "later",
            Answer::Silent => "silent",
        }
    }

    /// Of an upgrade that gave `status` and no WebSocket.
    pub fn of_http(status: u16, has_retry_after: bool) -> Answer {
        match Refusal::from_upgrade(status, has_retry_after) {
            Some(r) if r.is_no() => Answer::Refuses,
            Some(_) => Answer::Later,
            None => Answer::Silent,
        }
    }

    /// Of a `CLOSED` with this word.
    pub fn of_closed(word: Closed) -> Answer {
        match word {
            Closed::AuthRequired => Answer::AuthRequired,
            Closed::Blocked | Closed::Restricted | Closed::PaymentRequired => Answer::Refuses,
            Closed::RateLimited => Answer::Later,
            _ => Answer::Online,
        }
    }
}

/// How a relay stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    Online,
    AuthRequired,
    Refuses,
    NoAnswer,
    /// Nothing that holds is known.
    NotChecked,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Online => "online",
            State::AuthRequired => "auth_required",
            State::Refuses => "refuses",
            State::NoAnswer => "no_answer",
            State::NotChecked => "not_checked",
        }
    }
}

/// How a relay stands after its checks until now. Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    pub state: State,
    pub since_ms: i64,
    /// From here on it is `NotChecked`, if no other check comes.
    pub until_ms: i64,
    /// Its last answer; `None`: it never gave one, and what never answered is `NotChecked` and no relay.
    pub answered_ms: Option<i64>,
    /// The first silence after that answer.
    pub silent_ms: Option<i64>,
    /// When to look again.
    pub next_ms: i64,
}

impl Standing {
    /// Before the first check.
    pub fn new(at_ms: i64) -> Standing {
        Standing {
            state: State::NotChecked,
            since_ms: at_ms,
            until_ms: at_ms,
            answered_ms: None,
            silent_ms: None,
            next_ms: at_ms,
        }
    }

    /// After `answer` at `at_ms`. `on_host`: the relays of its host, which share one place to be asked from.
    pub fn after(self, answer: Answer, at_ms: i64, on_host: u32) -> Standing {
        let was = self.at(at_ms);
        let hourly_ms = HOUR_MS.max(2 * MINUTE_MS * i64::from(on_host));
        let state = match answer {
            Answer::Later => {
                return Standing {
                    next_ms: at_ms + hourly_ms,
                    ..was
                };
            }
            Answer::Silent => return was.after_silence(at_ms),
            Answer::Online => State::Online,
            Answer::AuthRequired => State::AuthRequired,
            Answer::Refuses => State::Refuses,
        };
        let since_ms = match was.state == state {
            true => was.since_ms,
            false => at_ms,
        };
        let wait_ms = match state {
            State::Refuses => lasted(since_ms, at_ms),
            _ => hourly_ms,
        };
        Standing {
            state,
            since_ms,
            until_ms: holds_until(at_ms, wait_ms),
            answered_ms: Some(at_ms),
            silent_ms: None,
            next_ms: at_ms + wait_ms,
        }
    }

    fn after_silence(self, at_ms: i64) -> Standing {
        let first_ms = self.silent_ms.unwrap_or(at_ms);
        let silent = Standing {
            silent_ms: Some(first_ms),
            next_ms: at_ms + lasted(first_ms, at_ms),
            ..self
        };
        if self.answered_ms.is_none() {
            // Most of these are no relay, and there is no end of names: an hour at first, then ever rarer.
            return Standing {
                next_ms: at_ms + (at_ms - first_ms).max(HOUR_MS),
                ..silent
            };
        }
        if at_ms - first_ms < SECOND_SILENCE_MS {
            return silent;
        }
        Standing {
            state: State::NoAnswer,
            since_ms: first_ms,
            until_ms: holds_until(at_ms, lasted(first_ms, at_ms)),
            ..silent
        }
    }

    /// How it stands at `at_ms`, when no other check came.
    pub fn at(self, at_ms: i64) -> Standing {
        match self.state != State::NotChecked && at_ms >= self.until_ms {
            true => Standing {
                state: State::NotChecked,
                since_ms: self.until_ms,
                ..self
            },
            false => self,
        }
    }
}

/// The wait after something that has lasted since `from_ms`: as long again, so that what is new is looked at soon and what
/// is old rarely.
fn lasted(from_ms: i64, at_ms: i64) -> i64 {
    (at_ms - from_ms).clamp(MINUTE_MS, DAY_MS)
}

/// One check can be missed, and a wait of minutes is no reason to know nothing after it.
fn holds_until(at_ms: i64, wait_ms: i64) -> i64 {
    at_ms + (2 * wait_ms).max(2 * HOUR_MS)
}

/// Where a connection went: a silence and its witness share the network and not the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub network: Network,
    pub host: u32,
}

/// The silences that wait for a witness: an answer of another host, on the same network, to a connection that was opened
/// while the silence lasted. With none, the silence can be that of our own line, and it says nothing.
#[derive(Debug)]
pub struct Silences<T> {
    /// The two newest connections that were answered, of two hosts, for each network.
    answered: Vec<(Place, i64)>,
    waits: Vec<Silence<T>>,
}

#[derive(Debug)]
struct Silence<T> {
    place: Place,
    from_ms: i64,
    to_ms: i64,
    of: T,
}

impl<T> Default for Silences<T> {
    fn default() -> Self {
        Silences {
            answered: Vec::new(),
            waits: Vec::new(),
        }
    }
}

impl<T> Silence<T> {
    fn has_witness(&self, place: Place, opened_ms: i64) -> bool {
        place.network == self.place.network
            && place.host != self.place.host
            && (self.from_ms..=self.to_ms + WITNESS_MS).contains(&opened_ms)
    }
}

impl<T> Silences<T> {
    /// A connection to `place`, opened at `opened_ms`, was answered: the silences that count now, oldest first.
    pub fn answered(&mut self, place: Place, opened_ms: i64) -> Vec<T> {
        match self.answered.iter_mut().find(|(p, _)| *p == place) {
            Some((_, at_ms)) => *at_ms = opened_ms.max(*at_ms),
            None => self.answered.push((place, opened_ms)),
        }
        self.answered
            .sort_by_key(|&(_, at_ms)| std::cmp::Reverse(at_ms));
        let mut kept: Vec<Network> = Vec::new();
        self.answered.retain(|(p, _)| {
            kept.push(p.network);
            kept.iter().filter(|&&n| n == p.network).count() <= 2
        });
        self.waits
            .extract_if(.., |s| s.has_witness(place, opened_ms))
            .map(|s| s.of)
            .collect()
    }

    /// A connection to `place` between these times got nothing: `of` comes back at once when it counts already.
    pub fn silent(&mut self, place: Place, from_ms: i64, to_ms: i64, of: T) -> Option<T> {
        let s = Silence {
            place,
            from_ms,
            to_ms,
            of,
        };
        if self
            .answered
            .iter()
            .any(|&(p, at_ms)| s.has_witness(p, at_ms))
        {
            return Some(s.of);
        }
        self.waits.push(s);
        None
    }

    /// Forgets the silences that can get no witness any more: one that is opened in time has `patience_ms` to answer.
    pub fn forget(&mut self, now_ms: i64, patience_ms: i64) {
        self.waits
            .retain(|s| s.to_ms + WITNESS_MS + patience_ms > now_ms);
    }
}
