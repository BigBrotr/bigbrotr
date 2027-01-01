//! How a reading of a relay ended, whole or before its end and why, and what it proves. One list of reasons for net, which
//! meets them, the store, which writes them, and the pages, which show them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::policy::KindRuns;
use crate::refusal::Closed;
use crate::{Kind, Window};

/// Why a reading is not complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Reason {
    /// The relay said no, with this word of NIP-01.
    Said(Closed),
    /// The relay or its host answered with this HTTP status instead of a socket.
    Http(u16),
    /// The relay does not go this far back, or not for this many events, and says so.
    TooOld,
    TooLarge,
    /// The connection broke.
    ConnectionLost,
    /// No answer in time.
    NoAnswer,
    /// It answered, wherever it was asked, and gave no event at all.
    GaveNothing,
    /// It gave other events than those it was asked for: of other times, or of other kinds.
    GaveOthers,
    /// Too many of its events are not valid.
    BadEvents,
    /// We stopped: the turn of the relay was over, the program ended, or a limit of ours held reading back.
    TurnOver,
    Stopped,
    Paused,
    /// What it had read is no longer in the record: a restore from a backup came after it.
    Lost,
}

impl Reason {
    /// Whether the relay refused, and did not only fail.
    pub fn is_refusal(self) -> bool {
        match self {
            Reason::Said(word) => !matches!(word, Closed::Error | Closed::Other),
            Reason::Http(_) | Reason::TooOld | Reason::TooLarge => true,
            Reason::ConnectionLost
            | Reason::NoAnswer
            | Reason::GaveNothing
            | Reason::GaveOthers
            | Reason::BadEvents
            | Reason::TurnOver
            | Reason::Stopped
            | Reason::Paused
            | Reason::Lost => false,
        }
    }

    /// Whether it says something of the relay, and not of us.
    pub fn is_of_relay(self) -> bool {
        !matches!(
            self,
            Reason::TurnOver | Reason::Stopped | Reason::Paused | Reason::Lost
        )
    }

    /// The relay gives this only after auth (NIP-42).
    pub fn wants_auth(self) -> bool {
        matches!(self, Reason::Said(word) if word.wants_auth())
    }

    /// Its word in the record. A text of the relay never gets there, only a word that we know.
    pub fn word(self) -> String {
        let word = match self {
            Reason::Said(Closed::Other) => "error",
            Reason::Said(word) => word.label(),
            Reason::Http(status) => return format!("http-{status}"),
            Reason::TooOld => "too-old",
            Reason::TooLarge => "too-large",
            Reason::ConnectionLost => "connection-lost",
            Reason::NoAnswer => "no-answer",
            Reason::GaveNothing => "gave-nothing",
            Reason::GaveOthers => "gave-other-events",
            Reason::BadEvents => "bad-events",
            Reason::TurnOver => "turn-ended",
            Reason::Stopped => "program-stopped",
            Reason::Paused => "our-limit",
            Reason::Lost => "lost-in-restore",
        };
        word.to_owned()
    }
}

/// What a reading of a relay looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LooksAt {
    /// What comes between its start and its end.
    Live,
    /// The events of a `created_at` that it asks.
    Past,
}

impl LooksAt {
    pub const ALL: [LooksAt; 2] = [LooksAt::Live, LooksAt::Past];

    pub fn as_str(self) -> &'static str {
        match self {
            LooksAt::Live => "live",
            LooksAt::Past => "past",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Complete,
    /// All from `reached` up was read, and nothing below it.
    Short {
        reached: u64,
        reason: Reason,
    },
}

impl End {
    /// The part of `asked` that was read.
    pub fn read(self, asked: Window) -> Window {
        match self {
            End::Complete => asked,
            End::Short { reached, .. } => Window {
                t_from: reached.clamp(asked.t_from, asked.t_to),
                ..asked
            },
        }
    }
}

/// Whether a reading of `read` with a question of `kinds` looked for an event of `kind` at `created_at`.
pub fn proves(read: Window, kinds: &KindRuns, created_at: u64, kind: Kind) -> bool {
    read.contains(created_at) && kinds.contains(kind)
}
