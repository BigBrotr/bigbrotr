//! The class probe of a relay (docs/spec/collect.md#class): what the answers to its four requests on the real socket
//! say about how history is fetched there. Pure: `actor` sends the requests and gives the answers to `classify`. NIP-11
//! is never read for it, so a relay that lists NIP-77 and does not speak it is not class `nip77`.

use bigbrotr_core::Class;

use crate::neg::{FRAME_MAX, FRAME_MIN};

/// The page of a relay until a walk measures a lower cut (docs/spec/collect.md#class, start value).
pub const PAGE_START: u32 = 500;

/// The result of the probe, which the actor keeps in RAM: `page` follows each walk's measured page, and
/// `frame_limit` halves after a close or a `NOTICE` right after one of our NIP-77 frames, until the next probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub class: Class,
    /// Step 1 got `CLOSED auth-required:` or `restricted:`.
    pub auth_required: bool,
    /// The page of the walks.
    pub page: u32,
    /// The largest negentropy frame of the client, in bytes before hex.
    pub frame_limit: u32,
    /// Step 3 got an empty `EOSE` and step 4 an id served: the relay answers broad filters with nothing. It gets no
    /// live subscription and no walk, and keeps NIP-77 when step 2 passed.
    pub broad_filters_refused: bool,
}

/// How step 1, `REQ {"limit":0}`, ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Live {
    /// `EOSE` arrived: the step passed.
    Eose,
    /// `CLOSED auth-required:` or `restricted:`.
    AuthRequired,
    /// Any other end: another `CLOSED`, silence, a closed socket, a message above the limit.
    Failed,
}

/// The answers of the probe, one per step that went out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answers {
    pub live: Live,
    /// Step 2, `NEG-OPEN` on the last hour with an empty local set: `Some` with the largest `NEG-MSG` payload of the
    /// relay, in bytes before hex, when the reconciliation completed; `None` when it did not.
    pub nip77: Option<u64>,
    /// Steps 3 and 4.
    pub history: History,
}

/// How step 3, `REQ {"until": now − 1 h, "limit": 1}`, ended, with step 4 after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum History {
    /// An event at or below `until` arrived, and none above it: the step passed.
    Passed,
    /// `EOSE` with no `EVENT` before it: the claim "nothing older than 1 h" that step 4, `REQ {"ids": […]}`, checks.
    /// `Some`: whether the relay served one of the ids; `None`: there was no id to ask, so step 4 was not sent.
    Empty(Option<bool>),
    /// Any other end: an event above `until` (the relay ignores `until`), `CLOSED`, silence, a closed socket, a
    /// message above the limit. The relay did not answer a broad filter with nothing, so step 4 is not sent.
    Failed,
}

/// Step 5 (docs/spec/collect.md#class): step 2 passed → `nip77`; else step 3 passed → `paged`; else `live`. An id
/// served at step 4, after an empty step 3, flags `broad filters refused`. The frame limit is the largest frame of
/// step 2, held between `FRAME_MIN` (the smallest the negentropy reference takes) and `FRAME_MAX` (the strfry frame).
/// `page` is the page known so far: the probe does not measure it, a walk does.
pub fn classify(answers: &Answers, page: u32) -> Probe {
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
        page,
        frame_limit: u32::try_from(largest).unwrap_or(u32::MAX),
        broad_filters_refused: answers.history == History::Empty(Some(true)),
    }
}
