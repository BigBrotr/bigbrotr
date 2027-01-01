//! What the worker of maintain says of itself, as values: the field `worker` of its status row, written anew at each tick.
//! Who prints them finds the words.

use bigbrotr_core::keep::Keep;
use bigbrotr_core::time::Date;
use serde::{Deserialize, Serialize};

use crate::pg::rows::keep_rule::{InForce, Wish};
use crate::upkeep::Waits;
use crate::upkeep::floor::Floors;
use crate::upkeep::keep::{self, Sizes};

/// The key in `role_status.fields`.
pub const FIELD: &str = "worker";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Told {
    /// The lines that this installation has, the most urgent first. Empty: this process is not the worker.
    pub lines: Vec<Line>,
    /// `None`: the rule was not read yet.
    pub kept: Option<Kept>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub name: String,
    /// A step of it runs now.
    pub runs: bool,
    /// From when on it is asked for work, in Unix ms. `None`: only a fault or a person gives it some.
    pub due_ms: Option<i64>,
    pub waits: Option<Waits>,
    pub failed: Option<Failed>,
    /// So often in a row the program died in the middle of its step.
    pub cut: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    pub since_ms: i64,
    pub tried_ms: i64,
    pub why: String,
}

/// The rule of what is kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub in_force: Keep,
    pub floors: Floors,
    /// What the file asks for, which takes something away and waits for the yes with its code.
    pub wish: Option<Wish>,
    /// The month that goes next, as the value of its partition, and the first day on which it can.
    pub next: Option<(u32, Date)>,
    /// With a size: the record is so many bytes above it, and nothing that may go is left.
    pub above: u64,
}

impl Kept {
    /// `sizes`: as the last night measured them, with what it found above the size.
    pub fn of(rule: &InForce, night: Option<&(Sizes, u64)>) -> Kept {
        let next = night.and_then(|(sizes, _)| keep::next(rule, &sizes.months));
        Kept {
            in_force: rule.keep.clone(),
            floors: rule.floors,
            wish: rule.wish.clone(),
            next: next.map(|(month, day)| (month.value(), day)),
            above: night.map_or(0, |(_, above)| *above),
        }
    }
}
