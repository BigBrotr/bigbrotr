//! Whether a person may stop a command that runs long, and what a stop leaves (docs/spec/cli.md#output): the line
//! `stop` of its plan and the key `stop` of its document. One text per command, beside the code that makes it true.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The key `stop` of the document of a command that runs long.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Stop {
    /// Whether a stop now is safe.
    pub state: StopState,
    /// What a stop leaves and how to go on, one sentence.
    pub detail: String,
}

/// Whether a stop now is safe. A closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopState {
    /// Ctrl-C or a lost terminal loses no work that cannot go on.
    Safe,
    /// The work starts again at zero.
    NotSafe,
}

impl Stop {
    pub fn safe(detail: &str) -> Stop {
        Stop {
            state: StopState::Safe,
            detail: detail.to_owned(),
        }
    }

    pub fn not_safe(detail: &str) -> Stop {
        Stop {
            state: StopState::NotSafe,
            detail: detail.to_owned(),
        }
    }

    /// `scrub` and `doctor --full`.
    pub fn read_only() -> Stop {
        Stop::safe("it writes nothing")
    }
}
