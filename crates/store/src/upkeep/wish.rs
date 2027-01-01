//! What the file asks for, and what is in force. The file is a wish: one that takes nothing away is in force at once, any
//! other waits whole for a person, for new events too. So "18d" in place of "18mo" and a restart lose nothing.

use std::ops::RangeInclusive;

use bigbrotr_core::keep::{Events, Keep, Removed, Rule, Since};
use bigbrotr_core::policy::PolicyError;
use bigbrotr_core::{Kind, Level};

use crate::upkeep::floor::Floors;

/// What a rule takes away of what another one keeps, now or as time passes. All `false` and empty: nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Takes {
    pub events: bool,
    pub text: bool,
    pub long_text: bool,
    /// The kinds that go whole, and those that lose their text, as closed ranges.
    pub kinds: Vec<RangeInclusive<u16>>,
    pub text_of: Vec<RangeInclusive<u16>>,
}

impl Takes {
    pub fn is_nothing(&self) -> bool {
        *self == Takes::default()
    }
}

/// What `wish` takes away of what `rule` keeps, each with the floors that it has now.
pub fn takes(rule: (&Keep, Floors), wish: (&Keep, Floors)) -> Result<Takes, PolicyError> {
    let (old, new) = (of(rule)?, of(wish)?);
    let (rule, wish) = (rule.0, wish.0);
    // A date stays where it is; a time moves with the day, a size with what comes in.
    let falls = |old: Since, new: Since| match (old, new) {
        (_, Since::All | Since::Day(_)) => false,
        (Since::Months(old), Since::Months(new)) => new < old,
        (_, Since::Months(_)) => true,
    };
    let events_fall = match (rule.events, wish.events) {
        (Events::Since(old), Events::Since(new)) => falls(old, new),
        (Events::Size(old), Events::Size(new)) => new < old,
        (_, Events::New | Events::Since(Since::All | Since::Day(_))) => false,
        (_, Events::Since(Since::Months(_)) | Events::Size(_)) => true,
    };
    let (mut gone, mut bare) = (Vec::new(), Vec::new());
    for kind in (0..=u16::MAX).map(Kind) {
        let (old, new) = (old.kinds().level(kind), new.kinds().level(kind));
        match new {
            Level::Skip if old != Level::Skip => extend(&mut gone, kind.0),
            Level::Lean | Level::Meta if old == Level::Full => extend(&mut bare, kind.0),
            _ => {}
        }
    }
    let longest = |keep: &Keep| keep.text_max.unwrap_or(u32::MAX);
    Ok(Takes {
        events: new.events_from() > old.events_from() || events_fall,
        text: new.text_from() > old.text_from() || falls(rule.text, wish.text),
        long_text: longest(wish) < longest(rule),
        kinds: gone,
        text_of: bare,
    })
}

/// The rule `keep` with its floors, for who asks what it says of the whole record.
pub(super) fn of((keep, floors): (&Keep, Floors)) -> Result<Rule, PolicyError> {
    Rule::new(keep, floors.events, floors.text, Removed::default())
}

fn extend(runs: &mut Vec<RangeInclusive<u16>>, kind: u16) {
    match runs.last_mut() {
        Some(last) if last.end().checked_add(1) == Some(kind) => *last = *last.start()..=kind,
        _ => runs.push(kind..=kind),
    }
}

#[cfg(test)]
mod tests;
