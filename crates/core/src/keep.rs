//! What the record keeps: the rule that `[keep]` states, what a person removed, and `Rule::stored`, the one answer to
//! what of an event is stored. Values alone: nobody here reads a file, a clock or an engine.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::policy::{PolicyError, STANDING, Selector};
use crate::time::{Date, Partition};
use crate::{Event, EventId, Kind, KindPolicy, Level, PubKey};

/// What of an event is stored, the least first: one that is stored fits the rule when it has no more than this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stored {
    Nothing,
    /// All but the content, whose length is known: the signature can be checked no more.
    WithoutText,
    Whole,
}

/// From which `created_at` on. A month is kept as long as one day of it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Since {
    All,
    /// The last so many months, which moves with the day.
    Months(u32),
    Day(Date),
}

impl Since {
    /// The oldest `created_at` that it asks for on the day `today`: what the worker raises the floor of the rule to.
    pub fn oldest(self, today: Date) -> u64 {
        let day = match self {
            Since::All => return 0,
            Since::Months(n) => today.months_ago(n),
            Since::Day(day) => day,
        };
        u64::try_from(day.month_start().start_ms() / 1_000).unwrap_or(0)
    }
}

/// Which events are kept by their time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Events {
    Since(Since),
    /// Those from the first start on: no history.
    New,
    /// As many as fit in so many bytes of disk; the oldest month goes first.
    Size(u64),
}

/// `[keep]` as a person wrote it. What takes nothing away is in force at once, all else after a yes (`keep_rule`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keep {
    pub events: Events,
    pub text: Since,
    /// The longest text that is stored, in bytes; `None`: any.
    pub text_max: Option<u32>,
    pub kinds: Vec<(Selector, Stored)>,
    /// Every kind that `kinds` does not name, but for the ephemeral ones, which only their number keeps.
    pub others: Stored,
}

impl Keep {
    /// Everything, for ever: what an installation without a rule has kept.
    pub const ALL: Keep = Keep {
        events: Events::Since(Since::All),
        text: Since::All,
        text_max: None,
        kinds: Vec::new(),
        others: Stored::Whole,
    };
}

/// What a person removed: it stays away, whoever brings it again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Removed {
    pub pubkeys: HashSet<PubKey>,
    pub events: HashSet<EventId>,
}

/// What the rule asks about an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub id: EventId,
    pub pubkey: PubKey,
    pub kind: Kind,
    pub created_at: u64,
    /// The bytes of its content as it was received.
    pub content_len: u32,
}

impl Facts {
    pub fn of(e: &Event) -> Facts {
        Facts {
            id: e.id,
            pubkey: e.pubkey,
            kind: e.kind,
            created_at: e.created_at,
            content_len: u32::try_from(e.content.len()).unwrap_or(u32::MAX),
        }
    }
}

/// The rule in force. It knows no clock: the worker alone raises the two floors, so a clock that is years ahead refuses no
/// event and empties no record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    kinds: KindPolicy,
    events_from: u64,
    text_from: u64,
    removed: Removed,
}

impl Rule {
    /// `floor` and `text_floor`, as `keep_rule` has them: the oldest `created_at` that is kept, and that keeps its text.
    pub fn new(
        keep: &Keep,
        floor: u64,
        text_floor: u64,
        removed: Removed,
    ) -> Result<Rule, PolicyError> {
        let level = |stored| match stored {
            Stored::Nothing => Level::Skip,
            Stored::WithoutText => Level::Lean,
            Stored::Whole => Level::Full,
        };
        let kinds: Vec<_> = keep.kinds.iter().map(|(s, of)| (*s, level(*of))).collect();
        let kinds = KindPolicy::new(&kinds, level(keep.others))?;
        Ok(Rule {
            kinds: kinds.with_content_max(keep.text_max),
            events_from: floor,
            text_from: text_floor,
            removed,
        })
    }

    /// What is stored of the event `e`.
    pub fn stored(&self, e: &Facts) -> Stored {
        let ages = !STANDING.contains(&e.kind);
        if self.removed.pubkeys.contains(&e.pubkey)
            || self.removed.events.contains(&e.id)
            || ages && e.created_at < self.events_from
        {
            return Stored::Nothing;
        }
        let len = usize::try_from(e.content_len).unwrap_or(usize::MAX);
        match self.kinds.level_of(e.kind, len) {
            Level::Skip => Stored::Nothing,
            // With no content there is none to leave out.
            _ if e.content_len == 0 => Stored::Whole,
            Level::Full if !ages || e.created_at >= self.text_from => Stored::Whole,
            _ => Stored::WithoutText,
        }
    }

    /// Every event of `month` is too old, so the month goes whole. The kinds of `STANDING` are not in it.
    pub fn takes_month(&self, month: Partition) -> bool {
        *month.seconds().end() < self.events_from
    }

    /// The oldest `created_at` that is kept, but for the kinds of `STANDING`, which have no age.
    pub fn events_from(&self) -> u64 {
        self.events_from
    }

    /// The oldest `created_at` whose text is kept, with the same exception.
    pub fn text_from(&self) -> u64 {
        self.text_from
    }

    pub fn kinds(&self) -> &KindPolicy {
        &self.kinds
    }

    pub fn removed(&self) -> &Removed {
        &self.removed
    }
}

#[cfg(test)]
mod tests;
