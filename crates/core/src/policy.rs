//! The storage level of every kind by the precedence of docs/spec/config.md#kinds, and the NIP-01 class of a kind. The
//! encrypted group and the restricted set are lines of the kind registry (`kinds`).

use std::fmt;
use std::ops::RangeInclusive;

pub use crate::kinds::{ENCRYPTED, RESTRICTED};
use crate::{Kind, Level};

/// The ephemeral kinds of NIP-01.
pub const EPHEMERAL: RangeInclusive<u16> = 20000..=29999;

/// The class of a kind by NIP-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KindClass {
    Regular,
    Replaceable,
    Ephemeral,
    Addressable,
}

impl Kind {
    /// The NIP-01 class by kind number; kinds 45 to 999 and from 40000 have none.
    pub fn class(self) -> Option<KindClass> {
        match self.0 {
            1 | 2 | 4..=44 | 1000..=9999 => Some(KindClass::Regular),
            0 | 3 | 10000..=19999 => Some(KindClass::Replaceable),
            20000..=29999 => Some(KindClass::Ephemeral),
            30000..=39999 => Some(KindClass::Addressable),
            _ => None,
        }
    }
}

impl Level {
    /// The tags that an event of `kind` keeps at this level (docs/spec/data.md#levels): all of them, at `meta` the
    /// first `d` of an addressable kind and the first `expiration`, each cut to its name and value.
    pub fn tags(self, kind: Kind, tags: &[Vec<String>]) -> Vec<Vec<String>> {
        let names: &[&str] = match (self, kind.class()) {
            (Level::Full | Level::Lean, _) => return tags.to_vec(),
            (Level::Meta, Some(KindClass::Addressable)) => &["d", "expiration"],
            (Level::Meta, _) => &["expiration"],
            (Level::Skip, _) => &[],
        };
        names
            .iter()
            .filter_map(|name| tags.iter().find(|t| t.first().is_some_and(|n| n == name)))
            .map(|t| t.iter().take(2).cloned().collect())
            .collect()
    }
}

/// The left side of a rule. A range is closed: both ends are in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Selector {
    Kind(Kind),
    Range(Kind, Kind),
    /// The kinds of `ENCRYPTED`: below a kind and a range, above a class.
    Encrypted,
    Class(KindClass),
}

/// A set of rules that gives no level, or two levels, to some kind (docs/spec/config.md#errors).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyError {
    /// The class `ephemeral` is not a left side: ephemeral kinds are reached only by number or range.
    EphemeralClass,
    /// `lean` for a number or a range that names an ephemeral kind: its signature could never be checked against a
    /// body that comes back later.
    EphemeralLean(Selector),
    /// A range whose first kind is above its last.
    ReversedRange(Selector),
    /// Two ranges that overlap and neither contains the other.
    Overlap(Selector, Selector),
    /// One left side twice: its level would depend on the order of the rules.
    Repeated(Selector),
}

/// The level of each kind, resolved once for all 65,536 kinds, so `level` is one lookup.
#[derive(Clone, PartialEq, Eq)]
pub struct KindPolicy {
    levels: Box<[Level; 1 << 16]>,
}

impl KindPolicy {
    /// One level for every kind, the ephemeral ones too (v0.1: `Level::Full`).
    pub fn all(level: Level) -> Self {
        Self {
            levels: Box::new([level; 1 << 16]),
        }
    }

    /// The most specific rule wins: a kind, then a narrower range, then a wider range, then the encrypted group, then
    /// a class, then `default`. An ephemeral kind (20000 to 29999) is `skip` unless a kind or a range names it; the
    /// group holds none.
    pub fn new(rules: &[(Selector, Level)], default: Level) -> Result<Self, PolicyError> {
        let mut ranges = Vec::new();
        for (i, &(selector, level)) in rules.iter().enumerate() {
            if rules[..i].iter().any(|(s, _)| *s == selector) {
                return Err(PolicyError::Repeated(selector));
            }
            let (lo, hi) = match selector {
                Selector::Class(KindClass::Ephemeral) => return Err(PolicyError::EphemeralClass),
                Selector::Class(_) | Selector::Encrypted => continue,
                Selector::Kind(k) => (k.0, k.0),
                Selector::Range(lo, hi) if lo > hi => {
                    return Err(PolicyError::ReversedRange(selector));
                }
                Selector::Range(lo, hi) => (lo.0, hi.0),
            };
            if level == Level::Lean && lo <= *EPHEMERAL.end() && *EPHEMERAL.start() <= hi {
                return Err(PolicyError::EphemeralLean(selector));
            }
            if let Selector::Range(..) = selector {
                for &(other, (a, b), _) in &ranges {
                    let overlap = lo <= b && a <= hi;
                    let nested = (lo <= a && b <= hi) || (a <= lo && hi <= b);
                    if overlap && !nested {
                        return Err(PolicyError::Overlap(other, selector));
                    }
                }
                ranges.push((selector, (lo, hi), level));
            }
        }

        let mut policy = Self::all(default);
        for (kind, level) in (0..=u16::MAX).zip(policy.levels.iter_mut()) {
            match Kind(kind).class() {
                Some(KindClass::Ephemeral) => *level = Level::Skip,
                Some(class) => {
                    if let Some((_, l)) = rules.iter().find(|(s, _)| *s == Selector::Class(class)) {
                        *level = *l;
                    }
                }
                None => {}
            }
        }
        if let Some((_, level)) = rules.iter().find(|(s, _)| *s == Selector::Encrypted) {
            for kind in ENCRYPTED {
                policy.levels[usize::from(kind.0)] = *level;
            }
        }
        // Ranges nest or are apart, so the wider one is written first and each narrower one inside it after.
        ranges.sort_by_key(|&(_, (lo, hi), _)| std::cmp::Reverse(hi - lo));
        let kinds = rules.iter().filter_map(|&(s, l)| match s {
            Selector::Kind(k) => Some(((k.0, k.0), l)),
            _ => None,
        });
        for ((lo, hi), level) in ranges.iter().map(|&(_, span, l)| (span, l)).chain(kinds) {
            policy.levels[usize::from(lo)..=usize::from(hi)].fill(level);
        }
        Ok(policy)
    }

    pub fn level(&self, kind: Kind) -> Level {
        self.levels[usize::from(kind.0)]
    }
}

/// The runs of equal levels, as `"0-19999": Full`: 65,536 lines would hide the policy.
impl fmt::Debug for KindPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut runs = f.debug_map();
        let mut start = 0;
        for k in 1..=self.levels.len() {
            if k == self.levels.len() || self.levels[k] != self.levels[start] {
                runs.entry(&format_args!("{start}-{}", k - 1), &self.levels[start]);
                start = k;
            }
        }
        runs.finish()
    }
}
