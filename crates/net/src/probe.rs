//! The class probe of a relay (docs/spec/collect.md#class): what the answers to its four requests on the real socket
//! say about how history is fetched there. Pure: `actor` sends the requests and gives the answers to `classify`. NIP-11
//! is never read for it, so a relay that lists NIP-77 and does not speak it is not class `nip77`.

use bigbrotr_core::{Access, Class};

use crate::actor::status::ReqFilter;
use crate::neg::{FRAME_MAX, FRAME_MIN};

/// The result of the probe, which the actor keeps in RAM: `frame_limit` halves after a close or a `NOTICE` right after
/// one of our NIP-77 frames, until the next probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub class: Class,
    /// Step 1 got `CLOSED auth-required:` or `restricted:` with no `AUTH`, by every filter.
    pub auth_required: bool,
    /// The filter that the relay took, which history asks until the next probe (docs/spec/collect.md#class, "The second
    /// filter"): the one with no kinds when it took none.
    pub filter: ReqFilter,
    /// The largest negentropy frame of the client, in bytes before hex.
    pub frame_limit: u32,
    /// Step 3 got an empty `EOSE` and step 4 an id served: the relay answers broad filters with nothing. It gets no
    /// live subscription and no walk, and keeps NIP-77 when step 2 passed.
    pub broad_filters_refused: bool,
}

/// How step 1, `REQ {"limit":0}`, ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Live {
    /// The step passed: `EOSE` arrived, or an event came and the 30 s of the step passed.
    Eose,
    /// `CLOSED auth-required:` or `restricted:`.
    AuthRequired,
    /// Any other end: another `CLOSED`, silence, a closed socket, a message above the limit.
    Failed,
}

/// What the probe of the actor gives: the result of step 5, and each request of steps 1 to 4 that went out, in the
/// order it went out, with its answer and its time. `bigbrotr relay check` prints a line per step from it
/// (docs/spec/collect.md#class). A step that did not go out (step 4 after a step 3 that was not empty, a send that
/// failed) has no entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probed {
    pub probe: Probe,
    pub steps: Vec<Step>,
}

impl Probed {
    /// The broad-filters flag as the probe measured it (docs/spec/collect.md#class): what step 4 found after an empty step 3;
    /// `false` when step 3 brought an event or a `CLOSED`, so the relay made no claim that step 4 tests; `None` when the last
    /// of the two that went out was lost, or step 4 had no id to ask.
    pub fn broad_filters(&self) -> Option<bool> {
        let mut flag = None;
        for step in &self.steps {
            match *step {
                Step::History { end, events, .. } => {
                    let answered = events > 0 || !matches!(end, End::Eose | End::Lost);
                    flag = answered.then_some(false);
                }
                Step::Ids { end, served, .. } => {
                    let answered = served > 0 || end == End::Eose;
                    flag = answered.then_some(self.probe.broad_filters_refused);
                }
                Step::Live { .. } | Step::Nip77 { .. } => {}
            }
        }
        flag
    }

    /// Whether the relay answered any step; one with no answer at all is silent.
    pub fn answered(&self) -> bool {
        self.steps.iter().any(|step| match *step {
            Step::Live { end, .. } => end != End::Lost,
            Step::Nip77 { done, .. } => done.is_some(),
            Step::History { end, events, .. } => end != End::Lost || events > 0,
            Step::Ids { end, served, .. } => end != End::Lost || served > 0,
        })
    }
}

/// One request of the probe that went out, and its answer. `ms`: from the send of the request to the end of its
/// answer, on the monotonic clock of the actor; the waits for the dial, a permit and the host ceiling come before it.
/// `asks`: how it went out. A step that a relay refused by its filter, or for AUTH, goes out again, as an entry more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Step 1, `REQ {"limit":0}`.
    Live { asks: Form, end: End, ms: u64 },
    /// Step 2, `NEG-OPEN` on the last hour with an empty local set: `Some` when the reconciliation completed.
    Nip77 {
        asks: Form,
        done: Option<Reconciliation>,
        ms: u64,
    },
    /// Step 3, `REQ {"until": now − 1 h, "limit": 1}`.
    History {
        asks: Form,
        end: End,
        /// The `EVENT`s of the subscription, also the ones that failed admission.
        events: u32,
        /// The events at or below `until`, and above it, that were admitted or are of a kind at `skip`.
        below: u32,
        above: u32,
        /// The `created_at` of the first of them.
        created_at: Option<u64>,
        ms: u64,
    },
    /// Step 4, `REQ {"ids": […]}` with `asked` ids.
    Ids {
        asked: u32,
        end: End,
        /// The admitted events with an asked id.
        served: u32,
        ms: u64,
    },
}

impl End {
    /// The relay refused the filter, or this reader, and no wait changes that (`core::refusal::Closed::is_fixed`).
    pub(crate) fn is_fixed(self) -> bool {
        matches!(
            self,
            Self::Closed { access, blocked } if access || blocked
        )
    }
}

impl Step {
    /// The time of the step, in milliseconds.
    pub fn ms(&self) -> u64 {
        match *self {
            Self::Live { ms, .. }
            | Self::Nip77 { ms, .. }
            | Self::History { ms, .. }
            | Self::Ids { ms, .. } => ms,
        }
    }
}

/// The filter of a step, and whether its socket had sent an `AUTH` that the relay took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Form {
    pub filter: ReqFilter,
    pub access: Access,
}

/// How a `REQ` step ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// `EOSE`; at step 1 also the end of its 30 s once an event came.
    Eose,
    /// `CLOSED`; `access`: its prefix is `auth-required:` or `restricted:`; `blocked`: it is `blocked:`. Its text is
    /// relay data and is not kept.
    Closed { access: bool, blocked: bool },
    /// No end came: silence, the socket closed, a message above the limit.
    Lost,
    /// Invalid events ended the request by the 1% rule (docs/spec/collect.md#verification).
    Violation,
}

/// A completed step 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reconciliation {
    /// The `NEG-MSG`s of the relay.
    pub rounds: u32,
    /// The ids of the relay's set of the last hour: against an empty local set, every id is one that the relay has.
    pub ids: u64,
    /// The largest `NEG-MSG` payload of the relay, in bytes before hex.
    pub largest: u64,
}

/// The answers of the probe, one per step that went out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answers {
    /// The last step 1 with no `AUTH`.
    pub live: Live,
    /// The filter of the last step 1, or of the last step 3, that the relay did not refuse.
    pub filter: ReqFilter,
    /// Step 2, `NEG-OPEN` on the last hour with an empty local set: `Some` with the largest `NEG-MSG` payload of the
    /// relay, in bytes before hex, when the reconciliation completed; `None` when it did not.
    pub nip77: Option<u64>,
    /// The last step 3, and step 4.
    pub history: History,
}

/// How step 3, `REQ {"until": now − 1 h, "limit": 1}`, ended, with step 4 after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// An event at or below `until` arrived, and none above it: the step passed.
    Passed,
    /// `EOSE` with no `EVENT` before it: the claim "nothing older than 1 h" that step 4, `REQ {"ids": […]}`, checks.
    /// `Some`: whether the relay served one of the ids; `None`: step 4 did not go out (no id to ask, or its send
    /// failed).
    Empty(Option<bool>),
    /// Any other end: an event above `until` (the relay ignores `until`), `CLOSED`, silence, a closed socket, a
    /// message above the limit. The relay did not answer a broad filter with nothing, so step 4 is not sent.
    Failed,
}

impl Answers {
    /// The answers of the steps that went out. A step with no entry did not pass: step 1 `Failed`, step 2 `None`,
    /// step 3 `Failed`, and step 4 leaves an empty step 3 `Empty(None)`.
    pub(crate) fn of(steps: &[Step]) -> Self {
        let mut answers = Self {
            live: Live::Failed,
            filter: ReqFilter::All,
            nip77: None,
            history: History::Failed,
        };
        for step in steps {
            match *step {
                Step::Live { asks, end, .. } => {
                    if !end.is_fixed() {
                        answers.filter = asks.filter;
                    }
                    if asks.access == Access::Anon {
                        answers.live = match end {
                            End::Eose => Live::Eose,
                            End::Closed { access: true, .. } => Live::AuthRequired,
                            _ => Live::Failed,
                        };
                    }
                }
                Step::Nip77 { done, .. } => answers.nip77 = done.map(|d| d.largest),
                Step::History {
                    asks,
                    end,
                    events,
                    below,
                    above,
                    ..
                } => {
                    if !end.is_fixed() {
                        answers.filter = asks.filter;
                    }
                    // An event above `until` shows a relay that ignores `until`: no pass, whatever else came. An event
                    // that failed admission is no pass, and no empty answer either.
                    answers.history = if below > 0 && above == 0 {
                        if asks.access == Access::Auth {
                            // Only a walk answers a challenge: NIP-77 would leave out what the relay keeps for a login.
                            answers.nip77 = None;
                        }
                        History::Passed
                    } else if end == End::Eose && events == 0 {
                        History::Empty(None)
                    } else {
                        History::Failed
                    };
                }
                Step::Ids { served, .. } => {
                    if answers.history == History::Empty(None) {
                        answers.history = History::Empty(Some(served > 0));
                    }
                }
            }
        }
        answers
    }
}

/// Step 5 (docs/spec/collect.md#class): step 2 passed → `nip77`; else step 3 passed → `paged`; else `live`. An id
/// served at step 4, after an empty step 3, flags `broad filters refused`. The frame limit is the largest frame of
/// step 2, held between `FRAME_MIN` (the smallest the negentropy reference takes) and `FRAME_MAX` (the strfry frame).
pub fn classify(answers: &Answers) -> Probe {
    let class = if answers.nip77.is_some() {
        Class::Nip77
    } else if answers.history == History::Passed {
        Class::Paged
    } else {
        Class::Live
    };
    let largest = answers.nip77.unwrap_or(0).clamp(FRAME_MIN, FRAME_MAX);
    Probe {
        class,
        auth_required: answers.live == Live::AuthRequired,
        filter: answers.filter,
        frame_limit: u32::try_from(largest).unwrap_or(u32::MAX),
        broad_filters_refused: answers.history == History::Empty(Some(true)),
    }
}
