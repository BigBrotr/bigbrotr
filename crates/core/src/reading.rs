//! How a reading of a relay ended: whole, or before its end and why. One list of reasons for net, which meets them, the
//! store, which writes them, and the pages, which show them.

use crate::Window;
use crate::refusal::Closed;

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
    /// Too many of its events are not valid, or not what was asked.
    BadEvents,
    /// One second holds more events than the relay gives in an answer.
    TooMany,
    /// We stopped: the turn of the relay was over, the program ended, or a limit of ours held reading back.
    TurnOver,
    Stopped,
    Paused,
}

impl Reason {
    /// Whether the relay refused, and did not only fail.
    pub fn is_refusal(self) -> bool {
        match self {
            Reason::Said(word) => !matches!(word, Closed::Error | Closed::Other),
            Reason::Http(_) | Reason::TooOld | Reason::TooLarge => true,
            Reason::ConnectionLost
            | Reason::NoAnswer
            | Reason::BadEvents
            | Reason::TooMany
            | Reason::TurnOver
            | Reason::Stopped
            | Reason::Paused => false,
        }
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
            Reason::BadEvents => "bad-events",
            Reason::TooMany => "too-many",
            Reason::TurnOver => "turn-over",
            Reason::Stopped => "stopped",
            Reason::Paused => "paused",
        };
        word.to_owned()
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
