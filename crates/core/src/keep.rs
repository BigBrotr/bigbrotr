//! What the record keeps: the rule that `[keep]` states, what a person removed, and `Rule::stored`, the one answer to
//! what of an event is stored. Values alone: nobody here reads a file, a clock or an engine.

use std::collections::HashSet;
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::policy::{EPHEMERAL, KindRuns, PolicyError, STANDING, Selector};
use crate::time::{Date, Partition};
use crate::{Event, EventId, Kind, KindPolicy, Level, PubKey, Window};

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
    /// By their first 8 bytes, as a copy of an event holds no more of its pubkey, and an event and its copies must get one
    /// answer. Nobody makes a pubkey that starts like another one: that takes 2^64 tries.
    pub pubkeys: HashSet<[u8; 8]>,
    pub events: HashSet<EventId>,
}

/// The first 8 bytes of `pubkey`.
pub fn pubkey8(pubkey: &[u8; 32]) -> [u8; 8] {
    std::array::from_fn(|n| pubkey[n])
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
    /// What came before this installation is asked of the relays too.
    asks_past: bool,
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
            asks_past: keep.events != Events::New,
            removed,
        })
    }

    /// Every event whole.
    pub fn all() -> Rule {
        Rule::of_kinds(KindPolicy::all(Level::Full))
    }

    /// What `kinds` keeps, whatever its time, and nothing removed.
    pub fn of_kinds(kinds: KindPolicy) -> Rule {
        Rule {
            kinds,
            events_from: 0,
            text_from: 0,
            asks_past: true,
            removed: Removed::default(),
        }
    }

    /// The stricter of the two in each point. A process of collect takes a rule that got wider only at its next start: what
    /// it calls known from memory can have left the record under the narrower one, and a copy would come without its event.
    pub fn and(&self, other: &Rule) -> Rule {
        let mut removed = self.removed.clone();
        removed.pubkeys.extend(&other.removed.pubkeys);
        removed.events.extend(&other.removed.events);
        Rule {
            kinds: self.kinds.and(&other.kinds),
            events_from: self.events_from.max(other.events_from),
            text_from: self.text_from.max(other.text_from),
            asks_past: self.asks_past && other.asks_past,
            removed,
        }
    }

    /// Whether something of an event is stored, by what a copy of it holds; `pubkey8` is zeros when only its id is known.
    pub fn keeps(&self, id: &EventId, pubkey8: [u8; 8], kind: Kind, created_at: u64) -> bool {
        !self.removed.pubkeys.contains(&pubkey8)
            && !self.removed.events.contains(id)
            && (STANDING.contains(&kind) || created_at >= self.events_from)
            && self.kinds.level(kind) != Level::Skip
    }

    /// What is stored of the event `e`: something exactly when `keeps` says so of its copies.
    pub fn stored(&self, e: &Facts) -> Stored {
        if !self.keeps(&e.id, pubkey8(&e.pubkey.0), e.kind, e.created_at) {
            return Stored::Nothing;
        }
        let ages = !STANDING.contains(&e.kind);
        let len = usize::try_from(e.content_len).unwrap_or(usize::MAX);
        match self.kinds.level_of(e.kind, len) {
            Level::Skip => Stored::Nothing,
            // With no content there is none to leave out.
            _ if e.content_len == 0 => Stored::Whole,
            Level::Full if !ages || e.created_at >= self.text_from => Stored::Whole,
            _ => Stored::WithoutText,
        }
    }

    /// What a reading that asked for `kinds` of `time` says of the record: the part of both whose events are kept. Where the
    /// rest left no event, a wider rule has to read again. Of a reading over the floor the kinds of `STANDING` below it are
    /// left out too.
    pub fn read(&self, kinds: &KindRuns, time: Window) -> (KindRuns, Window) {
        let kinds = kinds.within(self.kinds.kept());
        let standing = kinds.within(STANDING.iter().map(|k| k.0..=k.0));
        if time.t_from >= self.events_from || kinds == standing {
            (kinds, time)
        } else if time.t_to <= self.events_from {
            (standing, time)
        } else {
            let t_from = self.events_from;
            (kinds, Window { t_from, ..time })
        }
    }

    /// Some event of a kind that is not ephemeral is not stored, so a relay can have one that is not known here.
    pub fn leaves_out(&self) -> bool {
        let skips = |(run, level): (RangeInclusive<u16>, Level)| {
            let is_ephemeral = EPHEMERAL.contains(run.start()) && EPHEMERAL.contains(run.end());
            level == Level::Skip && !is_ephemeral
        };
        self.events_from > 0 || self.removed != Removed::default() || self.kinds.runs().any(skips)
    }

    /// Every event of `month` is too old, so the month goes whole. The kinds of `STANDING` are not in it.
    pub fn takes_month(&self, month: Partition) -> bool {
        *month.seconds().end() < self.events_from
    }

    /// The oldest `created_at` that is kept, but for the kinds of `STANDING`, which have no age.
    pub fn events_from(&self) -> u64 {
        self.events_from
    }

    /// The first second that history asks; `None`: it asks nothing by itself.
    pub fn history_from(&self) -> Option<u64> {
        self.asks_past.then_some(self.events_from)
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
