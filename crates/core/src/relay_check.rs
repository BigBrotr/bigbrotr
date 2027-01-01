//! What a connection to a relay says of it: each one is a check, and a check is one row. These rules take values and give
//! values: the answer that a connection got, what a silence weighs, the state that follows, how long it holds and when
//! to look again. Who connects, and where the rows go, is not known here.

use std::collections::{HashMap, HashSet};

use crate::num::float;
use crate::refusal::{Closed, Refusal};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// A failure must have lasted this long to change the state.
const LASTED_MS: i64 = MINUTE_MS;
/// Silences say "no answer" when the chance that they are the fault of our own line is smaller than this.
const DOUBT: f64 = 0.01;
/// A silence is weighed against the other hosts that were asked this long before it, up to now.
const BESIDE_MS: i64 = 2 * MINUTE_MS;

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
    /// It says no to us.
    Refuses,
    /// Its host answers, and not as a relay.
    Error,
    NoAnswer,
    /// Nothing that holds is known.
    NotChecked,
}

impl State {
    pub const ALL: [State; 6] = [
        State::Online,
        State::AuthRequired,
        State::Refuses,
        State::Error,
        State::NoAnswer,
        State::NotChecked,
    ];

    pub fn word(self) -> &'static str {
        match self {
            State::Online => "online",
            State::AuthRequired => "auth_required",
            State::Refuses => "refuses",
            State::Error => "error",
            State::NoAnswer => "no_answer",
            State::NotChecked => "not_checked",
        }
    }
}

/// One check, as the state looks at it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Check {
    pub answer: Answer,
    /// It came in words of the protocol, as only a relay does.
    pub spoke: bool,
    /// Of a silence (`Line::weight`).
    pub weight: f64,
    pub at_ms: i64,
}

/// When to ask again what has given no answer of a relay since `since_ms`, and never did: in an hour, then after as long as
/// it has lasted. Most of these are no relay, and there is no end of names.
pub fn next_first_look(since_ms: i64, at_ms: i64) -> i64 {
    at_ms + (at_ms - since_ms).max(HOUR_MS)
}

/// How long a relay that answers is left alone: an hour, two while live hears it. `on_host`: the relays of its host, which
/// share one place to be asked from.
pub fn every_ms(is_live: bool, on_host: u32) -> i64 {
    let alone = if is_live { 2 * HOUR_MS } else { HOUR_MS };
    alone.max(2 * MINUTE_MS * i64::from(on_host))
}

/// How a relay stands after its checks until now. Unix milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Standing {
    pub state: State,
    pub since_ms: i64,
    /// From here on it is `NotChecked`, if no other check comes.
    pub until_ms: i64,
    /// Its last answer; `None`: it never gave one, and what never answered is `NotChecked` and no relay.
    pub answered_ms: Option<i64>,
    /// The failures since that answer.
    pub failing: Option<Failing>,
    /// When to look again.
    pub next_ms: i64,
}

/// Failures of one kind in a row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Failing {
    /// Its host answered, and not as a relay; else they are silences.
    pub is_error: bool,
    pub since_ms: i64,
    /// From here on they are forgotten, if no other check comes: between two failures a week apart the relay can have been
    /// there all the time.
    pub until_ms: i64,
    /// The chance that they are the fault of our own line: the product of the weights of the silences (`Line`).
    pub doubt: f64,
}

impl Standing {
    /// Before the first check.
    pub fn new(at_ms: i64) -> Standing {
        Standing {
            state: State::NotChecked,
            since_ms: at_ms,
            until_ms: at_ms,
            answered_ms: None,
            failing: None,
            next_ms: at_ms,
        }
    }

    /// After one more check; `every_ms` is the wait after an answer.
    pub fn after(self, check: Check, every_ms: i64) -> Standing {
        let Check {
            answer,
            spoke,
            weight,
            at_ms,
        } = check;
        let was = self.at(at_ms);
        let state = match answer {
            Answer::Later => {
                return Standing {
                    next_ms: at_ms + every_ms,
                    ..was
                };
            }
            _ if !spoke && was.answered_ms.is_none() => {
                // Most of these are no relay, and there is no end of names: an hour at first, then ever rarer.
                let run = was.fails(answer != Answer::Silent, weight, at_ms, HOUR_MS);
                return Standing {
                    failing: Some(run),
                    next_ms: next_first_look(run.since_ms, at_ms),
                    ..was
                };
            }
            Answer::Silent | Answer::Error => return was.after_failure(answer, weight, at_ms),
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
            _ => every_ms,
        };
        Standing {
            state,
            since_ms,
            until_ms: holds_until(at_ms, wait_ms),
            answered_ms: Some(at_ms),
            failing: None,
            next_ms: at_ms + wait_ms,
        }
    }

    /// Live heard it at `at_ms`, on a connection that is open for long: its next new connection comes no later for that.
    pub fn heard(self, at_ms: i64) -> Standing {
        let was = self.at(at_ms);
        // What comes after a proof of who we are does not say that the relay wants none.
        let is_same = matches!(was.state, State::Online | State::AuthRequired);
        Standing {
            state: if is_same { was.state } else { State::Online },
            since_ms: if is_same { was.since_ms } else { at_ms },
            until_ms: was.until_ms.max(holds_until(at_ms, HOUR_MS)),
            answered_ms: Some(at_ms),
            failing: None,
            ..was
        }
    }

    /// One failure changes nothing; those that last a minute, and are not the fault of our line, do, since the first.
    fn after_failure(self, answer: Answer, weight: f64, at_ms: i64) -> Standing {
        let is_error = answer == Answer::Error;
        let run = self.fails(is_error, weight, at_ms, MINUTE_MS);
        let failing = Standing {
            failing: Some(run),
            next_ms: at_ms + MINUTE_MS,
            ..self
        };
        if at_ms - run.since_ms < LASTED_MS || (!is_error && run.doubt >= DOUBT) {
            return failing;
        }
        let state = match is_error {
            true => State::Error,
            false => State::NoAnswer,
        };
        let wait_ms = lasted(run.since_ms, at_ms);
        Standing {
            state,
            since_ms: match self.state == state {
                true => self.since_ms,
                false => run.since_ms,
            },
            until_ms: holds_until(at_ms, wait_ms),
            next_ms: at_ms + wait_ms,
            ..failing
        }
    }

    /// The run of failures with one more, at `at_ms`.
    fn fails(self, is_error: bool, weight: f64, at_ms: i64, least_ms: i64) -> Failing {
        let before = self.failing.filter(|f| f.is_error == is_error);
        let since_ms = before.map_or(at_ms, |f| f.since_ms);
        Failing {
            is_error,
            since_ms,
            until_ms: holds_until(at_ms, lasted(since_ms, at_ms).max(least_ms)),
            doubt: before.map_or(1.0, |f| f.doubt) * if is_error { 1.0 } else { weight },
        }
    }

    /// How it stands at `at_ms`, when no other check came.
    pub fn at(self, at_ms: i64) -> Standing {
        let is_over = self.state != State::NotChecked && at_ms >= self.until_ms;
        Standing {
            state: if is_over {
                State::NotChecked
            } else {
                self.state
            },
            since_ms: if is_over {
                self.until_ms
            } else {
                self.since_ms
            },
            failing: self.failing.filter(|f| at_ms < f.until_ms),
            ..self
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

/// What a connection goes over, apart from the relay: each can break alone.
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

/// What our own line did in the last minutes: the other hosts that were asked, over each road. A silence weighs as much as
/// the share of them that was silent too: on a line that loses half of its connections it says little, and when nobody else
/// answers it says nothing. Only new connections count: one that is open lives on through a line that opens no other.
#[derive(Debug, Default)]
pub struct Line {
    asked: HashMap<Road, HashMap<u32, Asked>>,
}

/// The newest connections to one host: when each was opened.
#[derive(Clone, Copy, Debug, Default)]
struct Asked {
    answered_ms: Option<i64>,
    silent_ms: Option<i64>,
}

impl Line {
    /// A connection that was opened at `opened_ms` over `roads`, to a host of which a relay stood online until then. What is
    /// gone for long is silent on any line, so it is not given here.
    pub fn was_asked(&mut self, host: u32, roads: &[Road], opened_ms: i64, is_silent: bool) {
        for &road in roads {
            let asked = self.asked.entry(road).or_default().entry(host).or_default();
            let last = match is_silent {
                true => &mut asked.silent_ms,
                false => &mut asked.answered_ms,
            };
            *last = (*last).max(Some(opened_ms));
        }
    }

    /// The weight of a silence of `host`, whose connection was opened at `opened_ms` over `roads`, and how many others
    /// answered beside it: of the road that says least for it. 1: it says nothing.
    pub fn weight(&self, host: u32, roads: &[Road], opened_ms: i64) -> (f64, u64) {
        let from = Some(opened_ms - BESIDE_MS);
        let of_road = |road: &Road| {
            let (mut asked, mut silent) = (1, 1);
            let others = self.asked.get(road).into_iter().flatten();
            for (_, of) in others.filter(|(other, _)| **other != host) {
                // A host is one, however many relays it has, and its newest connection speaks for it.
                asked += u64::from(of.answered_ms.max(of.silent_ms) >= from);
                silent += u64::from(of.silent_ms >= from && of.silent_ms > of.answered_ms);
            }
            (float(silent) / float(asked), asked - silent)
        };
        let least = |a: (f64, u64), b: (f64, u64)| if b.0 > a.0 { b } else { a };
        roads.iter().map(of_road).reduce(least).unwrap_or((1.0, 0))
    }

    /// Our own way into the internet looks cut: `least` hosts were asked within 2 min and none answered. The time of the
    /// newest of these silences.
    pub fn is_cut(&self, least: usize) -> Option<i64> {
        let ways = [Road::V4, Road::V6].map(|road| self.asked.get(&road));
        let all = || ways.into_iter().flatten().flatten();
        let last = all().filter_map(|(_, of)| of.silent_ms).max()?;
        let from = Some(last - BESIDE_MS);
        let silent: HashSet<u32> = all()
            .filter(|(_, of)| of.silent_ms >= from)
            .map(|(host, _)| *host)
            .collect();
        let none_answered = all().all(|(_, of)| of.answered_ms < from);
        (none_answered && silent.len() >= least).then_some(last)
    }

    /// Forgets what is too old to stand beside a silence that becomes known now, `patience_ms` after it was opened at most.
    pub fn forget(&mut self, now_ms: i64, patience_ms: i64) {
        let from = now_ms - BESIDE_MS - patience_ms;
        for hosts in self.asked.values_mut() {
            hosts.retain(|_, of| of.answered_ms.max(of.silent_ms) >= Some(from));
        }
    }
}
