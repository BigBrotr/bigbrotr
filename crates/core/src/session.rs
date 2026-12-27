//! The status of a session: the one list that net reports and store writes (docs/spec/collect.md#sessions).

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// docs/spec/data.md#sessions.
/// The eleven statuses with the numbers of the `status` `Enum8` of `sessions`; the documents write the name of the
/// value. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Status {
    Open = 0,
    Ok = 1,
    Interrupted = 2,
    Saturated = 3,
    RefusedAuth = 4,
    RefusedSize = 5,
    RefusedAge = 6,
    Refused = 7,
    Violation = 8,
    NoCredit = 9,
    Inconsistent = 10,
}

impl Status {
    /// Every status, in the order of the stored numbers.
    pub const ALL: [Status; 11] = [
        Status::Open,
        Status::Ok,
        Status::Interrupted,
        Status::Saturated,
        Status::RefusedAuth,
        Status::RefusedSize,
        Status::RefusedAge,
        Status::Refused,
        Status::Violation,
        Status::NoCredit,
        Status::Inconsistent,
    ];

    /// The name of the `Enum8` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Open => "open",
            Status::Ok => "ok",
            Status::Interrupted => "interrupted",
            Status::Saturated => "saturated",
            Status::RefusedAuth => "refused_auth",
            Status::RefusedSize => "refused_size",
            Status::RefusedAge => "refused_age",
            Status::Refused => "refused",
            Status::Violation => "violation",
            Status::NoCredit => "no_credit",
            Status::Inconsistent => "inconsistent",
        }
    }

    /// The final row of a session with this status writes `t_from = t_to`. A `neg` session covers a stretch only when it
    /// ends `ok`, or when its visit ended before its window did (`no_credit`): docs/spec/collect.md#sessions. The status alone does
    /// not say it, so the caller decides.
    pub fn covers_nothing(self) -> bool {
        matches!(
            self,
            Status::RefusedAuth
                | Status::RefusedSize
                | Status::RefusedAge
                | Status::Violation
                | Status::Inconsistent
        )
    }
}

impl From<Status> for u8 {
    // The lint guards against a silent cut; a fieldless `repr(u8)` enum to `u8` is exact.
    #[allow(clippy::as_conversions)]
    fn from(s: Status) -> u8 {
        s as u8
    }
}

/// A stored number that names no status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownStatus(pub u8);

impl fmt::Display for UnknownStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no session status has the number {}", self.0)
    }
}

impl std::error::Error for UnknownStatus {}

impl TryFrom<u8> for Status {
    type Error = UnknownStatus;

    fn try_from(n: u8) -> Result<Self, UnknownStatus> {
        Status::ALL
            .into_iter()
            .find(|s| u8::from(*s) == n)
            .ok_or(UnknownStatus(n))
    }
}
