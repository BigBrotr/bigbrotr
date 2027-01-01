//! The class probe of a relay: what the answers to its three requests on the real socket say about how history is
//! fetched there. Pure: `actor` sends the requests and gives the answers to `Probe::of`. NIP-11 is never read for it, so
//! a relay that lists NIP-77 and does not speak it is not class `nip77`, and an empty answer is an empty answer.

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
    /// The filter that the relay took, which history asks until the next probe: the one with no kinds when it took
    /// none.
    pub filter: ReqFilter,
    /// The largest negentropy frame of the client, in bytes before hex: the largest one of step 2, held between `FRAME_MIN`
    /// (the smallest that the negentropy reference takes) and `FRAME_MAX` (the strfry frame).
    pub frame_limit: u32,
}

/// What the probe of the actor gives: its result, and each request that went out, in the order it went out, with its
/// answer and its time. `bigbrotr relay check` prints a line per step from it. A step that did not go out (a send that
/// failed) has no entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probed {
    pub probe: Probe,
    pub steps: Vec<Step>,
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
    /// The relay did what the step asks.
    pub fn passed(&self) -> bool {
        match *self {
            Self::Live { end, .. } => end == End::Eose,
            Self::Nip77 { done, .. } => done.is_some(),
            // An event above `until` shows a relay that ignores it, whatever else came.
            // One with nothing to give did answer.
            Self::History {
                end,
                events,
                below,
                above,
                ..
            } => end == End::Eose && above == 0 && (below > 0 || events == 0),
        }
    }

    /// The time of the step, in milliseconds.
    pub fn ms(&self) -> u64 {
        match *self {
            Self::Live { ms, .. } | Self::Nip77 { ms, .. } | Self::History { ms, .. } => ms,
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
    /// Invalid events ended the request by the 1% rule.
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

impl Probe {
    /// What the `steps` that went out say, the last one of each kind: the class is `nip77` when step 2 passed, else `paged`
    /// when step 3 gave an event, else `live`. One that did not go out passed nothing.
    pub(crate) fn of(steps: &[Step]) -> Probe {
        let (mut filter, mut auth_required) = (ReqFilter::All, false);
        let (mut lists, mut is_paged) = (None, false);
        for step in steps {
            match *step {
                Step::Live { asks, end, .. } => {
                    if !end.is_fixed() {
                        filter = asks.filter;
                    }
                    if asks.access == Access::Anon {
                        auth_required = matches!(end, End::Closed { access: true, .. });
                    }
                }
                Step::Nip77 { done, .. } => lists = done,
                Step::History {
                    asks, end, below, ..
                } => {
                    if !end.is_fixed() {
                        filter = asks.filter;
                    }
                    is_paged = step.passed() && below > 0;
                    if is_paged && asks.access == Access::Auth {
                        // Only pages answer a challenge: NIP-77 would leave out what the relay keeps for auth.
                        lists = None;
                    }
                }
            }
        }
        let largest = lists.map_or(0, |l| l.largest).clamp(FRAME_MIN, FRAME_MAX);
        Probe {
            class: match (lists, is_paged) {
                (Some(_), _) => Class::Nip77,
                (None, true) => Class::Paged,
                (None, false) => Class::Live,
            },
            auth_required,
            filter,
            frame_limit: u32::try_from(largest).unwrap_or(u32::MAX),
        }
    }
}
