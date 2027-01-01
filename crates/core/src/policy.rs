//! The storage level of every kind by the precedence of docs/spec/config.md#kinds, the NIP-01 class of a kind, and the
//! kinds that the requests of collect ask for by a policy. The encrypted group is a set of lines of the
//! kind registry (`kinds`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::ops::RangeInclusive;
use std::sync::{Arc, LazyLock};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::kinds::LINES;
pub use crate::kinds::{ENCRYPTED, READABLE};
use crate::{Digest, Event, EventId, Kind, Level, PubKey, Sha256};

/// The ephemeral kinds of NIP-01.
pub const EPHEMERAL: RangeInclusive<u16> = 20000..=29999;

/// The most kinds that a live `REQ` lists (start value, docs/spec/config.md#filters).
pub const KEPT_MAX: usize = 64;
/// The most runs that the `skipped` note of a session row holds (docs/spec/collect.md#sessions). Past it the two runs
/// with the fewest kept kinds between them become one: the note can name a kept kind as skipped, which makes only its
/// absence unknown, never a skipped kind as kept. So the note is at most 907 B: 64 runs of at most 13 B
/// (`[65534,65535]`), 63 commas, 2 brackets and the 10 B of `"skipped":`.
pub const RUNS_MAX: usize = 64;

/// The most kinds of a `KindList` (start value): at 6 B a kind its `REQ` stays below 16,384 B
/// (docs/spec/collect.md#live-filter).
pub const LISTED_MAX: usize = 2_000;
/// A line of the registry that names more kinds than this gives a `KindList` none of them: the 2,000 numbers of the job
/// requests and results are mostly unused, and one that the record holds is listed as any other kind.
const RANGE_MAX: u16 = 100;

/// The class of a kind by NIP-01. A closed list.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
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

    /// An event of the kind can be a version that a newer one replaced (NIP-01): a relay lists the newest version only,
    /// and can serve an older one by id until it deletes it.
    pub fn has_versions(self) -> bool {
        matches!(
            self.class(),
            Some(KindClass::Replaceable | KindClass::Addressable)
        )
    }
}

impl Level {
    /// The tags that an event of `kind` keeps at this level (docs/spec/data.md#levels): all of them, at `meta` the
    /// first `d` of an addressable kind and the first `expiration`, each cut to its name and value.
    pub fn tags(self, kind: Kind, tags: &[Vec<String>]) -> Vec<Vec<String>> {
        let Some(names) = self.kept_tags(kind) else {
            return tags.to_vec();
        };
        names
            .iter()
            .filter_map(|name| tags.iter().find(|t| t.first().is_some_and(|n| n == name)))
            .map(|t| t.iter().take(2).cloned().collect())
            .collect()
    }

    /// Whether an event of `kind` keeps its tags of the one letter `name` at this level.
    pub fn keeps(self, kind: Kind, name: char) -> bool {
        (self.kept_tags(kind)).is_none_or(|names| names.iter().any(|n| n.chars().eq([name])))
    }

    /// The names of the tags that stay; `None`: every tag.
    fn kept_tags(self, kind: Kind) -> Option<&'static [&'static str]> {
        match (self, kind.class()) {
            (Level::Full | Level::Lean, _) => None,
            (Level::Meta, Some(KindClass::Addressable)) => Some(&["d", "expiration"]),
            (Level::Meta, _) => Some(&["expiration"]),
            (Level::Skip, _) => Some(&[]),
        }
    }
}

/// The left side of a rule. A range is closed: both ends are in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// The events that a person removed by name, which no copy brings back (docs/spec/data.md#stays-removed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Removed {
    /// The last second of `created_at` that `prune --author` took, by author.
    pub authors: HashMap<PubKey, u64>,
    pub ids: HashSet<EventId>,
}

impl Removed {
    pub fn is_empty(&self) -> bool {
        self.authors.is_empty() && self.ids.is_empty()
    }

    /// `event` is one of them.
    pub fn names(&self, event: &Event) -> bool {
        self.has(&event.id, &event.pubkey, event.created_at)
    }

    pub fn has(&self, id: &EventId, author: &PubKey, created_at: u64) -> bool {
        self.ids.contains(id)
            || (self.authors.get(author)).is_some_and(|until| created_at <= *until)
    }
}

/// The level of each kind, resolved once for all 65,536 kinds, so `level` is one lookup; and the events that a person
/// removed, which are not stored at any level.
#[derive(Clone, PartialEq, Eq)]
pub struct KindPolicy {
    levels: Box<[Level; 1 << 16]>,
    /// `levels` as `runs` gives them.
    runs: Vec<(RangeInclusive<u16>, Level)>,
    content_max: Option<u32>,
    removed: Arc<Removed>,
}

/// The kinds of each class, as runs.
static CLASSES: LazyLock<Vec<(KindClass, RangeInclusive<usize>)>> = LazyLock::new(|| {
    let class = |kind: u16| Some((Kind(kind).class()?, usize::from(kind)));
    let all: Vec<_> = (0..=u16::MAX).filter_map(class).collect();
    let runs = all.chunk_by(|a, b| a.0 == b.0 && a.1 + 1 == b.1);
    runs.map(|run| (run[0].0, run[0].1..=run[run.len() - 1].1))
        .collect()
});

impl KindPolicy {
    /// One level for every kind, the ephemeral ones too (v0.1: `Level::Full`).
    pub fn all(level: Level) -> Self {
        Self::of(Box::new([level; 1 << 16]))
    }

    fn of(levels: Box<[Level; 1 << 16]>) -> Self {
        let kind = |at: usize| u16::try_from(at).unwrap_or(u16::MAX);
        let (first, last) = (
            usize::from(*EPHEMERAL.start()),
            usize::from(*EPHEMERAL.end()),
        );
        let parts = [&levels[..first], &levels[first..=last], &levels[last + 1..]];
        let mut runs = Vec::new();
        let mut at = 0;
        for run in parts.into_iter().flat_map(|part| part.chunk_by(Level::eq)) {
            runs.push((kind(at)..=kind(at + run.len() - 1), run[0]));
            at += run.len();
        }
        Self {
            levels,
            runs,
            content_max: None,
            removed: Arc::default(),
        }
    }

    /// The policy as sorted runs of kinds with one level, which hold every kind; the ephemeral kinds are in runs of
    /// their own. A question about the whole policy reads these few in place of 65,536 levels.
    pub fn runs(&self) -> impl Iterator<Item = (RangeInclusive<u16>, Level)> + '_ {
        self.runs.iter().cloned()
    }

    /// The runs of kinds at a level other than `skip`.
    pub fn kept(&self) -> impl Iterator<Item = RangeInclusive<u16>> + '_ {
        let kept = self.runs().filter(|(_, level)| *level != Level::Skip);
        kept.map(|(run, _)| run)
    }

    /// This policy with `[collect] content_max` (docs/spec/config.md#content-max), in bytes; `None`: no limit.
    pub fn with_content_max(self, most: Option<u32>) -> Self {
        Self {
            content_max: most,
            ..self
        }
    }

    /// This policy where the events of `removed` are not stored.
    pub fn with_removed(self, removed: Removed) -> Self {
        Self {
            removed: Arc::new(removed),
            ..self
        }
    }

    /// Some copy of a kind that is not ephemeral is not stored: of a kind at `skip`, or of an event that a person removed.
    pub fn leaves_out(&self) -> bool {
        let skips = |(run, level): (RangeInclusive<u16>, Level)| {
            level == Level::Skip && !EPHEMERAL.contains(run.start())
        };
        !self.removed.is_empty() || self.runs().any(skips)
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

        let mut levels = Box::new([default; 1 << 16]);
        for (class, run) in CLASSES.iter() {
            let rule = rules.iter().find(|(s, _)| *s == Selector::Class(*class));
            let level = match class {
                KindClass::Ephemeral => Some(Level::Skip),
                _ => rule.map(|(_, level)| *level),
            };
            if let Some(level) = level {
                levels[run.clone()].fill(level);
            }
        }
        if let Some((_, level)) = rules.iter().find(|(s, _)| *s == Selector::Encrypted) {
            for kind in ENCRYPTED {
                levels[usize::from(kind.0)] = *level;
            }
        }
        // Ranges nest or are apart, so the wider one is written first and each narrower one inside it after.
        ranges.sort_by_key(|&(_, (lo, hi), _)| std::cmp::Reverse(hi - lo));
        let kinds = rules.iter().filter_map(|&(s, l)| match s {
            Selector::Kind(k) => Some(((k.0, k.0), l)),
            _ => None,
        });
        for ((lo, hi), level) in ranges.iter().map(|&(_, span, l)| (span, l)).chain(kinds) {
            levels[usize::from(lo)..=usize::from(hi)].fill(level);
        }
        Ok(Self::of(levels))
    }

    /// The level of the kind: the highest that an event of it can have.
    pub fn level(&self, kind: Kind) -> Level {
        self.levels[usize::from(kind.0)]
    }

    /// The kinds of `BELOW_SINCE` that are stored.
    pub fn below_since(&self) -> Vec<Kind> {
        let mut kinds = BELOW_SINCE.to_vec();
        kinds.retain(|k| self.level(*k) != Level::Skip);
        kinds
    }

    /// The level that `event` is stored at with `content_len` bytes of content: `skip` for one that a person removed.
    pub fn level_for(&self, event: &Event, content_len: usize) -> Level {
        if self.removed.names(event) {
            return Level::Skip;
        }
        self.level_of(event.kind, content_len)
    }

    /// The level of an event of `kind` with `content_len` bytes of content: that of its kind, but `lean` for one at
    /// `full` that is larger than the limit of the kind.
    pub fn level_of(&self, kind: Kind, content_len: usize) -> Level {
        match self.content_max(kind) {
            Some(most) if u32::try_from(content_len).map_or(true, |len| len > most) => Level::Lean,
            _ => self.level(kind),
        }
    }

    /// The most bytes of content that an event of `kind` is stored with; `None`: no limit, as for each kind that people
    /// read and each that is stored without its content.
    pub fn content_max(&self, kind: Kind) -> Option<u32> {
        let has_limit = self.level(kind) == Level::Full && !READABLE.contains(&kind);
        self.content_max.filter(|_| has_limit)
    }
}

/// The runs of equal levels, as `"0-19999": Full`: 65,536 lines would hide the policy. A `content_max` comes last.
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
        if let Some(most) = self.content_max {
            runs.entry(&format_args!("content_max"), &most);
        }
        runs.finish()
    }
}

/// The kinds that say who somebody is, whom they follow, where they write, and what they took back: profile, contact
/// list, relay list, and the requests to delete and to vanish. The record has them in a partition of their own, so they
/// stay when their month goes, every version of them.
pub const STANDING: [Kind; 5] = [Kind(0), Kind(3), Kind(5), Kind(62), Kind(10002)];

/// What history asks also below the bottom of the others: the newest profile, contact list and relay list of each
/// author, and the requests to vanish, without which a profile whose author took everything back would show as live.
pub const BELOW_SINCE: [Kind; 4] = [Kind(0), Kind(3), Kind(62), Kind(10002)];

/// What a `REQ` asks for, by the kind policy (docs/spec/collect.md#live-filter), and the note of the `filter`
/// column of each session, live, `req` or `neg` (docs/spec/collect.md#sessions): `of` for the requests of the live
/// socket and the note of the live rows, `history` for the history sessions and the note of every `req` or `neg` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kinds {
    /// At most `KEPT_MAX` kinds are at a level other than `skip`: the `REQ` lists them, so the relay sends nothing
    /// else, and every other kind is skipped.
    Kept(Arc<[Kind]>),
    /// More kinds are kept: the `REQ` asks for all kinds, and admission drops the skipped ones. NIP-01 filters have no
    /// negation. The skipped kinds as at most `RUNS_MAX` sorted runs: the ephemeral kinds alone are 10,000.
    Skipped(Vec<RangeInclusive<u16>>),
}

impl Kinds {
    /// The kinds of `policy`. A `KindPolicy` holds the resolved level of each kind, not its `default`: the kinds
    /// listed are those at a level other than `skip`, which are at most `KEPT_MAX` with `default = "skip"` and a short
    /// list, and with another default only when its rules skip all but `KEPT_MAX` kinds.
    pub fn of(policy: &KindPolicy) -> Self {
        Self::of_kept(policy.kept())
    }

    /// The kinds of a history session, a REQ walk or a NIP-77 session, and the note of every `req` or `neg` row: those
    /// of `of` but the ephemeral ones. Relays do not store ephemeral events, so history never asks for them, and an
    /// ephemeral kind named at `full` or `meta` is kept from live only: its history coverage stays unknown
    /// (docs/spec/collect.md#levels). The `req` rows of the live socket (its recovery, its early events) note these
    /// kinds too, though their requests ask those of `of`.
    pub fn history(policy: &KindPolicy) -> Self {
        Self::of_kept(policy.kept().filter(|run| !EPHEMERAL.contains(run.start())))
    }

    /// `kept`: sorted runs, apart.
    fn of_kept(kept: impl Iterator<Item = RangeInclusive<u16>>) -> Self {
        let kept: Vec<_> = kept.collect();
        // Only the first `KEPT_MAX` + 1 kept kinds: one more says that the `REQ` asks for all kinds.
        let first = kept.iter().cloned().flatten().take(KEPT_MAX + 1);
        let listed: Vec<Kind> = first.map(Kind).collect();
        if listed.len() <= KEPT_MAX {
            return Self::Kept(listed.into());
        }
        Self::Skipped(at_most(outside(&kept), RUNS_MAX))
    }

    /// The kinds of `BELOW_SINCE` that a request of these asks, by name.
    pub fn below_since(&self) -> Self {
        let asked = BELOW_SINCE.into_iter().filter(|k| match self {
            Self::Kept(kinds) => kinds.contains(k),
            Self::Skipped(runs) => !runs.iter().any(|run| run.contains(&k.0)),
        });
        Self::Kept(asked.collect())
    }

    /// The `kinds` of the request: of the live `REQ` and its recovery, or of a REQ walk; `None` asks for all kinds.
    pub fn asked(&self) -> Option<Arc<[Kind]>> {
        match self {
            Self::Kept(kinds) => Some(Arc::clone(kinds)),
            Self::Skipped(_) => None,
        }
    }

    /// The kinds that the request does not ask for, as sorted runs that never touch: `Skipped` as it is, else every kind
    /// that is not listed. Two sessions of one policy skip the same runs, and so does the policy read again later.
    pub fn skipped(&self) -> Vec<RangeInclusive<u16>> {
        match self {
            Self::Kept(kinds) => runs((0..=u16::MAX).filter(|&k| !kinds.contains(&Kind(k)))),
            Self::Skipped(runs) => runs.clone(),
        }
    }

    /// The member of the `filter` column: `"kept":[[a,b],...]`, or `"skipped":[[a,b],...]`, the kinds as sorted
    /// closed runs; empty when no kind is skipped.
    pub fn note(&self) -> String {
        let (key, runs) = match self {
            Self::Kept(kinds) => ("kept", runs(kinds.iter().map(|k| k.0))),
            Self::Skipped(runs) if runs.is_empty() => return String::new(),
            Self::Skipped(runs) => ("skipped", runs.clone()),
        };
        let runs: Vec<String> = runs
            .iter()
            .map(|r| format!("[{},{}]", r.start(), r.end()))
            .collect();
        format!(r#""{key}":[{}]"#, runs.join(","))
    }
}

/// The kinds of a live `REQ`. Its name is the first 16 lowercase hex digits of the sha256 of the kinds in ascending order,
/// joined by commas, so one set of kinds has one name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindList {
    name: Arc<str>,
    kinds: Arc<[Kind]>,
}

impl KindList {
    fn new(kinds: &BTreeSet<Kind>) -> Self {
        let text: Vec<String> = kinds.iter().map(|k| k.0.to_string()).collect();
        let hash = Sha256::digest(text.join(","));
        let name: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
        Self {
            name: name.into(),
            kinds: kinds.iter().copied().collect(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// In ascending order, at least one.
    pub fn kinds(&self) -> &Arc<[Kind]> {
        &self.kinds
    }
}

/// What live lists on a relay when the policy keeps too many kinds to list them all (`Kinds::Skipped`): the kinds that
/// are known (docs/spec/collect.md#live-filter).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveLists {
    pub known: KindList,
    /// `known` without the kinds that a relay can refuse to an anonymous reader (`Kind::is_often_refused`).
    pub public: KindList,
}

impl LiveLists {
    /// The kept kinds that a NIP names, the kept ones of `record`, which come in the order of their use, and each kept
    /// ephemeral kind, as history finds none of those: at most `LISTED_MAX`. `None`: live asks for all kinds. The policy
    /// keeps at most half of the kinds that relays store, so its rules name what it keeps, and a list of known kinds
    /// would leave out some that the installer named; or it keeps more than `KEPT_MAX` ephemeral kinds.
    pub fn of(policy: &KindPolicy, record: impl IntoIterator<Item = Kind>) -> Option<Self> {
        let kept = |k: &Kind| policy.level(*k) != Level::Skip;
        let (ephemeral, stored): (Vec<_>, Vec<_>) = policy
            .kept()
            .partition(|run| EPHEMERAL.contains(run.start()));
        let ephemeral: Vec<Kind> = ephemeral.into_iter().flatten().map(Kind).collect();
        let stored: usize = stored.iter().map(ExactSizeIterator::len).sum();
        let open = stored * 2 > policy.levels.len() - EPHEMERAL.len();
        if !open || ephemeral.len() > KEPT_MAX {
            return None;
        }
        let named = LINES
            .iter()
            .filter(|l| l.last.0 - l.first.0 < RANGE_MAX)
            .flat_map(|l| (l.first.0..=l.last.0).map(Kind));
        let mut known = BTreeSet::new();
        for k in ephemeral
            .into_iter()
            .chain(named)
            .chain(record)
            .filter(kept)
        {
            if known.len() == LISTED_MAX {
                break;
            }
            known.insert(k);
        }
        let public: BTreeSet<Kind> = known
            .iter()
            .copied()
            .filter(|k| !k.is_often_refused())
            .collect();
        // Some relays read an empty list as every kind.
        if public.is_empty() {
            return None;
        }
        Some(Self {
            known: KindList::new(&known),
            public: KindList::new(&public),
        })
    }
}

/// A set of kinds as sorted closed runs that never touch: `[[0,1],[30023,30023]]`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct KindRuns(Vec<[u16; 2]>);

impl KindRuns {
    /// The kinds with the mark `text`.
    pub fn readable() -> Self {
        READABLE.into_iter().collect()
    }

    pub fn all() -> Self {
        Self(vec![[0, u16::MAX]])
    }

    /// Those that a question has to name before its time counts as read: the ones that `policy` keeps and a NIP names, or all
    /// that a short list of it keeps; without those that relays store for nobody, or give to some alone. So a kind that is
    /// new to this installation opens no time that was read.
    pub fn wanted(policy: &KindPolicy) -> Self {
        let named: Vec<Kind> = match Kinds::history(policy) {
            Kinds::Kept(kinds) => kinds.to_vec(),
            Kinds::Skipped(_) => LINES
                .iter()
                .filter(|l| l.last.0 - l.first.0 < RANGE_MAX)
                .flat_map(|l| (l.first.0..=l.last.0).map(Kind))
                .filter(|k| !EPHEMERAL.contains(&k.0) && policy.level(*k) != Level::Skip)
                .collect(),
        };
        named
            .into_iter()
            .filter(|k| !k.is_often_refused())
            .collect()
    }

    /// The kinds of a question; one that names none asks for all.
    pub fn asked(kinds: Option<&[Kind]>) -> Self {
        kinds.map_or_else(Self::all, |kinds| kinds.iter().copied().collect())
    }

    pub fn contains(&self, kind: Kind) -> bool {
        self.0.iter().any(|[a, b]| (*a..=*b).contains(&kind.0))
    }

    /// Whether every kind of `other` is in it.
    pub fn covers(&self, other: &KindRuns) -> bool {
        let is_in = |[a, b]: &[u16; 2]| self.0.iter().any(|[c, d]| c <= a && b <= d);
        other.0.iter().all(is_in)
    }

    /// The kinds that are not in `other`.
    #[must_use]
    pub fn without(&self, other: &KindRuns) -> KindRuns {
        let mut left = self.0.clone();
        for [c, d] in &other.0 {
            let around = |[a, b]: [u16; 2]| {
                let below = c.checked_sub(1).map(|c| [a, b.min(c)]);
                let above = d.checked_add(1).map(|d| [a.max(d), b]);
                below.into_iter().chain(above).filter(|[a, b]| a <= b)
            };
            left = left.into_iter().flat_map(around).collect();
        }
        KindRuns(left)
    }

    pub fn runs(&self) -> &[[u16; 2]] {
        &self.0
    }
}

impl FromIterator<Kind> for KindRuns {
    fn from_iter<T: IntoIterator<Item = Kind>>(kinds: T) -> Self {
        let kinds: BTreeSet<u16> = kinds.into_iter().map(|k| k.0).collect();
        let runs = runs(kinds.into_iter()).into_iter();
        Self(runs.map(|r| [*r.start(), *r.end()]).collect())
    }
}

/// `0-1, 9`.
impl fmt::Display for KindRuns {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, [a, b]) in self.0.iter().enumerate() {
            let sep = if i == 0 { "" } else { ", " };
            match a == b {
                true => write!(f, "{sep}{a}")?,
                false => write!(f, "{sep}{a}-{b}")?,
            }
        }
        Ok(())
    }
}

/// The sorted kinds `kinds` as closed runs.
fn runs(kinds: impl Iterator<Item = u16>) -> Vec<RangeInclusive<u16>> {
    let mut runs: Vec<RangeInclusive<u16>> = Vec::new();
    for k in kinds {
        match runs.last_mut() {
            Some(run) if run.end().checked_add(1) == Some(k) => *run = *run.start()..=k,
            _ => runs.push(k..=k),
        }
    }
    runs
}

/// The kinds in none of `runs` (sorted, apart), as closed runs.
fn outside(runs: &[RangeInclusive<u16>]) -> Vec<RangeInclusive<u16>> {
    let mut out = Vec::new();
    // The first kind after the runs so far; `None` after 65535.
    let mut next = Some(0);
    for run in runs {
        out.extend(
            next.filter(|k| k < run.start())
                .map(|k| k..=*run.start() - 1),
        );
        next = run.end().checked_add(1);
    }
    out.extend(next.map(|k| k..=u16::MAX));
    out
}

/// `runs` (sorted, apart) in at most `max` runs: the gaps with the fewest kinds are filled, the first one on a tie.
fn at_most(runs: Vec<RangeInclusive<u16>>, max: usize) -> Vec<RangeInclusive<u16>> {
    if runs.len() <= max {
        return runs;
    }
    let fill = runs.len() - max;
    let mut gaps: Vec<(u16, usize)> = runs
        .windows(2)
        .enumerate()
        .map(|(i, w)| (*w[1].start() - *w[0].end(), i))
        .collect();
    gaps.sort_unstable();
    let mut filled = vec![false; gaps.len()];
    for &(_, i) in &gaps[..fill] {
        filled[i] = true;
    }
    let mut out: Vec<RangeInclusive<u16>> = Vec::with_capacity(max);
    for (i, run) in runs.into_iter().enumerate() {
        match out.last_mut() {
            Some(last) if filled[i - 1] => *last = *last.start()..=*run.end(),
            _ => out.push(run),
        }
    }
    out
}
