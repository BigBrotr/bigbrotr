//! What a connection to a relay says of it: each one is a check, and a check is one row. These rules take values and give
//! values: the answer that a connection got, when a silence counts, the state that follows, how long it holds and when
//! to look again. Who connects, and where the rows go, is not known here.

use crate::refusal::{Closed, Refusal};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// Two failures this far apart change the state.
const SECOND_FAILURE_MS: i64 = MINUTE_MS;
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
    /// Its host answered, and not as a relay: HTTP 404, 502 or 503.
    Error,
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
            Answer::Error => "error",
            Answer::Later => "later",
            Answer::Silent => "silent",
        }
    }

    /// Of an upgrade that gave `status` and no WebSocket.
    pub fn of_http(status: u16, has_retry_after: bool) -> Answer {
        match Refusal::from_upgrade(status, has_retry_after) {
            Some(r) if r.is_no() => Answer::Refuses,
            Some(_) => Answer::Later,
            None => Answer::Error,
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
    /// It says no to us, or its host gives only errors.
    Refuses,
    NoAnswer,
    /// Nothing that holds is known.
    NotChecked,
}

impl State {
    const ALL: [State; 5] = [
        State::Online,
        State::AuthRequired,
        State::Refuses,
        State::NoAnswer,
        State::NotChecked,
    ];

    pub fn of_word(word: &str) -> Option<State> {
        State::ALL.into_iter().find(|s| s.word() == word)
    }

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
    /// The first failure after that answer: a silence, or an error of its host.
    pub failing_ms: Option<i64>,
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
            failing_ms: None,
            next_ms: at_ms,
        }
    }

    /// After `answer` at `at_ms`. `spoke`: it came in words of the protocol, as only a relay does. `on_host`: the relays of
    /// its host, which share one place to be asked from.
    pub fn after(self, answer: Answer, spoke: bool, at_ms: i64, on_host: u32) -> Standing {
        let was = self.at(at_ms);
        let hourly_ms = HOUR_MS.max(2 * MINUTE_MS * i64::from(on_host));
        if answer == Answer::Later {
            return Standing {
                next_ms: at_ms + hourly_ms,
                ..was
            };
        }
        if !spoke && was.answered_ms.is_none() {
            // Most of these are no relay, and there is no end of names: an hour at first, then ever rarer.
            let first_ms = was.failing_ms.unwrap_or(at_ms);
            return Standing {
                failing_ms: Some(first_ms),
                next_ms: at_ms + (at_ms - first_ms).max(HOUR_MS),
                ..was
            };
        }
        let state = match answer {
            Answer::Silent | Answer::Later => return was.after_failure(State::NoAnswer, at_ms),
            Answer::Error => return was.after_failure(State::Refuses, at_ms),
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
            failing_ms: None,
            next_ms: at_ms + wait_ms,
        }
    }

    /// One failure changes nothing; the second in a row gives `state`, since the first.
    fn after_failure(self, state: State, at_ms: i64) -> Standing {
        let first_ms = self.failing_ms.unwrap_or(at_ms);
        let wait_ms = lasted(first_ms, at_ms);
        let failing = Standing {
            failing_ms: Some(first_ms),
            next_ms: at_ms + wait_ms,
            ..self
        };
        if at_ms - first_ms < SECOND_FAILURE_MS {
            return failing;
        }
        // The host that was silent gives errors now, or the other way round.
        let is_other_failure =
            matches!(self.state, State::NoAnswer | State::Refuses) && self.since_ms >= first_ms;
        Standing {
            state,
            since_ms: match is_other_failure {
                _ if self.state == state => self.since_ms,
                true => at_ms,
                false => first_ms,
            },
            until_ms: holds_until(at_ms, wait_ms),
            ..failing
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

/// What a connection goes over, apart from the relay: each can break alone. A silence says something of a relay only when
/// another host was reached over the same ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Road {
    /// The name server.
    Names,
    V4,
    V6,
    Tor,
    I2p,
    Loki,
}

/// The silences that wait for a witness on each of their roads: an answer of another host to a connection that was opened
/// while the silence lasted. With none, the silence can be that of our own line, and it says nothing.
#[derive(Debug)]
pub struct Silences<T> {
    /// The two newest connections that were answered, of two hosts, for each road.
    answered: Vec<(Road, u32, i64)>,
    waits: Vec<Silence<T>>,
}

#[derive(Debug)]
struct Silence<T> {
    host: u32,
    /// Those that have no witness yet.
    roads: Vec<Road>,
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
    fn has_witness(&mut self, road: Road, host: u32, opened_ms: i64) {
        if host != self.host && (self.from_ms..=self.to_ms + WITNESS_MS).contains(&opened_ms) {
            self.roads.retain(|r| *r != road);
        }
    }
}

impl<T> Silences<T> {
    /// A connection to `host` over `roads`, opened at `opened_ms`, was answered: the silences that count now, oldest first.
    pub fn answered(&mut self, host: u32, roads: &[Road], opened_ms: i64) -> Vec<T> {
        for &road in roads {
            let known = self
                .answered
                .iter_mut()
                .find(|(r, h, _)| (*r, *h) == (road, host));
            match known {
                Some((.., at_ms)) => *at_ms = opened_ms.max(*at_ms),
                None => self.answered.push((road, host, opened_ms)),
            }
            self.waits
                .iter_mut()
                .for_each(|s| s.has_witness(road, host, opened_ms));
        }
        self.answered
            .sort_by_key(|&(.., at_ms)| std::cmp::Reverse(at_ms));
        let mut kept: Vec<Road> = Vec::new();
        self.answered.retain(|(road, ..)| {
            kept.push(*road);
            kept.iter().filter(|&r| r == road).count() <= 2
        });
        self.waits
            .extract_if(.., |s| s.roads.is_empty())
            .map(|s| s.of)
            .collect()
    }

    /// A connection to `host` between these times got nothing, over each of `roads`: `of` comes back at once when it counts
    /// already.
    pub fn silent(
        &mut self,
        host: u32,
        roads: Vec<Road>,
        (from_ms, to_ms): (i64, i64),
        of: T,
    ) -> Option<T> {
        let mut s = Silence {
            host,
            roads,
            from_ms,
            to_ms,
            of,
        };
        // One that names no road can have no witness.
        let has_roads = !s.roads.is_empty();
        for &(road, host, at_ms) in &self.answered {
            s.has_witness(road, host, at_ms);
        }
        if !has_roads {
            return None;
        }
        if s.roads.is_empty() {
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
