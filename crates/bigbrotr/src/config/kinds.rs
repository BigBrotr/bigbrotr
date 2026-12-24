//! `default` and `[collect.kinds]` (docs/spec/config.md#kinds, #encrypted): the rules as written, the level of every
//! kind, and which rule decides it; and the kinds of `[search]` (#search-kinds). The levels come from the one resolver
//! of core, `KindPolicy`; this module adds the explanation of `--kinds`.

use std::fmt::Write;

use bigbrotr_core::policy::{ENCRYPTED, EPHEMERAL, KindClass, Selector};
use bigbrotr_core::{Kind, KindPolicy, KindRuns, Level};
use serde_json::{Value, json};

/// The left side of a rule of `[collect.kinds]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Left {
    Kind(u16),
    /// Closed: both ends are in it.
    Range(u16, u16),
    Encrypted,
    Class(KindClass),
    /// `[collect] default`: every kind that no rule covers.
    Default,
}

/// The left sides of `[collect.kinds]` that are a name (`Left::key`). The others are numbers: a kind or a range.
pub(super) const NAMED: [Left; 4] = [
    Left::Encrypted,
    Left::Class(KindClass::Regular),
    Left::Class(KindClass::Replaceable),
    Left::Class(KindClass::Addressable),
];

impl Left {
    /// The key as the file writes it: `"7"`, `"30000-30099"`, `encrypted`, `replaceable`.
    pub(crate) fn key(self) -> String {
        match self {
            Left::Kind(k) => format!("\"{k}\""),
            Left::Range(a, b) => format!("\"{a}-{b}\""),
            Left::Encrypted => "encrypted".into(),
            Left::Class(c) => class_name(Some(c)).into(),
            Left::Default => "default".into(),
        }
    }

    /// The kinds a number or a range names; `None` for the group and a class.
    pub(crate) fn span(self) -> Option<(u16, u16)> {
        match self {
            Left::Kind(k) => Some((k, k)),
            Left::Range(a, b) => Some((a, b)),
            Left::Encrypted | Left::Class(_) | Left::Default => None,
        }
    }
}

/// `[search]`: the text index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Search {
    /// maintain builds and keeps the index.
    pub(crate) enabled: bool,
    pub(crate) kinds: SearchKinds,
}

impl Default for Search {
    fn default() -> Search {
        Search {
            enabled: true,
            kinds: SearchKinds::Text,
        }
    }
}

/// `[search] kinds`: the kinds that the index holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SearchKinds {
    /// The kinds that the kind registry marks as text.
    Text,
    All,
    /// Numbers and ranges, at least one.
    List(Vec<Left>),
}

impl SearchKinds {
    pub(crate) fn runs(&self) -> KindRuns {
        match self {
            SearchKinds::Text => KindRuns::readable(),
            SearchKinds::All => KindRuns::all(),
            SearchKinds::List(list) => list
                .iter()
                .filter_map(|left| left.span())
                .flat_map(|(a, b)| (a..=b).map(Kind))
                .collect(),
        }
    }

    /// `"text"`, `[1,"30000-30009"]`.
    pub(crate) fn json(&self) -> Value {
        match self {
            SearchKinds::Text => json!("text"),
            SearchKinds::All => json!("all"),
            SearchKinds::List(list) => list
                .iter()
                .map(|left| match left {
                    Left::Kind(k) => json!(k),
                    range => json!(range.key().trim_matches('"')),
                })
                .collect(),
        }
    }
}

/// As the file writes it: `"text"`, `[1, "30000-30009"]`.
impl std::fmt::Display for SearchKinds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.json() {
            Value::Array(list) => {
                let list: Vec<String> = list.iter().map(Value::to_string).collect();
                write!(f, "[{}]", list.join(", "))
            }
            word => write!(f, "{word}"),
        }
    }
}

/// One rule and the line that writes it; `line` is `None` for a default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rule {
    pub(crate) left: Left,
    pub(crate) level: Level,
    pub(crate) line: Option<u32>,
}

/// The rules of a valid file, and the level of every kind.
#[derive(Clone, Debug)]
pub(crate) struct Kinds {
    /// `[collect] default`.
    pub(crate) default: Rule,
    /// `encrypted`, written or its default `"lean"`.
    pub(crate) encrypted: Rule,
    /// Numbers, ranges and classes, in the order of the file.
    pub(crate) rules: Vec<Rule>,
    /// `[collect] content_max`, in bytes; `None`: `"none"`.
    pub(crate) content_max: Option<u32>,
    policy: KindPolicy,
}

impl Default for Kinds {
    /// A file with no rule: `default = "full"`, `encrypted = "lean"` (docs/spec/config.md#defaults).
    fn default() -> Kinds {
        let rule = |left, level| Rule {
            left,
            level,
            line: None,
        };
        let default = rule(Left::Default, Level::Full);
        let encrypted = rule(Left::Encrypted, Level::Lean);
        // The resolver refuses only a rule of the file, and there is none.
        Kinds::new(default, encrypted, Vec::new(), None).unwrap_or_else(|_| Kinds {
            default,
            encrypted,
            rules: Vec::new(),
            content_max: None,
            policy: KindPolicy::all(default.level),
        })
    }
}

/// Which rule decides a kind, for `--kinds` and the warnings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Decision {
    pub(crate) level: Level,
    /// Its left side; `None`: the ephemeral rule.
    pub(crate) left: Option<Left>,
    /// `"7" = "meta"`, `ephemeral: skip unless named`, …
    pub(crate) rule: String,
    pub(crate) line: Option<u32>,
    /// An ephemeral kind that a rule stores: live only, coverage unknown.
    pub(crate) live_only: bool,
}

impl Kinds {
    /// `rules` holds numbers, ranges and classes; `Err` when core's resolver refuses them, which the checks of the
    /// file have already refused with a line.
    pub(crate) fn new(
        default: Rule,
        encrypted: Rule,
        rules: Vec<Rule>,
        content_max: Option<u32>,
    ) -> Result<Kinds, String> {
        let selectors: Vec<(Selector, Level)> = rules
            .iter()
            .chain([&encrypted])
            .filter_map(|r| {
                let selector = match r.left {
                    Left::Kind(k) => Selector::Kind(Kind(k)),
                    Left::Range(a, b) => Selector::Range(Kind(a), Kind(b)),
                    Left::Encrypted => Selector::Encrypted,
                    Left::Class(c) => Selector::Class(c),
                    Left::Default => return None,
                };
                Some((selector, r.level))
            })
            .collect();
        let policy = KindPolicy::new(&selectors, default.level).map_err(|e| format!("{e:?}"))?;
        Ok(Kinds {
            default,
            encrypted,
            rules,
            content_max,
            policy: policy.with_content_max(content_max),
        })
    }

    pub(crate) fn policy(&self) -> &KindPolicy {
        &self.policy
    }

    pub(crate) fn level(&self, kind: u16) -> Level {
        self.policy.level(Kind(kind))
    }

    /// The level of the rule with the left side `left`; `None`: the file has none.
    pub(crate) fn level_of(&self, left: Left) -> Option<Level> {
        let mut rules = self.rules.iter().chain([&self.default, &self.encrypted]);
        rules.find(|r| r.left == left).map(|r| r.level)
    }

    /// The most specific rule that names `kind`: a number, then the narrowest range, then the group, then a class,
    /// then the ephemeral rule, then `default`.
    pub(crate) fn decide(&self, kind: u16) -> Decision {
        let ephemeral = EPHEMERAL.contains(&kind);
        let named = self
            .rules
            .iter()
            .filter_map(|r| r.left.span().map(|(a, b)| (r, b - a)))
            .filter(|(r, _)| covers(r.left, kind))
            .min_by_key(|(_, width)| *width)
            .map(|(r, _)| *r);
        let class = Kind(kind).class();
        let by_class = || {
            self.rules
                .iter()
                .find(|r| matches!(r.left, Left::Class(c) if Some(c) == class))
                .copied()
        };
        let rule = named
            .or_else(|| Kind(kind).is_encrypted().then_some(self.encrypted))
            .or_else(by_class);
        match rule {
            Some(r) => Decision {
                level: r.level,
                left: Some(r.left),
                rule: if ephemeral && r.level != Level::Skip {
                    format!("{} (live only)", text(&r))
                } else {
                    text(&r)
                },
                line: r.line,
                live_only: ephemeral && r.level != Level::Skip,
            },
            None if ephemeral => Decision {
                level: Level::Skip,
                left: None,
                rule: "ephemeral: skip unless named".into(),
                line: None,
                live_only: false,
            },
            None => Decision {
                level: self.default.level,
                left: Some(Left::Default),
                rule: text(&self.default),
                line: self.default.line,
                live_only: false,
            },
        }
    }

    /// The kinds stored at some level, ephemeral ones included.
    pub(crate) fn kept(&self) -> impl Iterator<Item = u16> + '_ {
        (0..=u16::MAX).filter(|&k| self.level(k) != Level::Skip)
    }
}

/// `"7" = "meta"`, `default = "full"`.
pub(crate) fn text(rule: &Rule) -> String {
    format!("{} = \"{}\"", rule.left.key(), level_name(rule.level))
}

fn covers(left: Left, kind: u16) -> bool {
    left.span().is_some_and(|(a, b)| (a..=b).contains(&kind))
}

/// `content_max` as the file writes it.
pub(crate) fn content_max(most: Option<u32>) -> String {
    most.map_or("none".to_owned(), |most| super::size::text(most.into()))
}

pub(crate) fn level_name(level: Level) -> &'static str {
    match level {
        Level::Full => "full",
        Level::Lean => "lean",
        Level::Meta => "meta",
        Level::Skip => "skip",
    }
}

pub(crate) fn parse_level(text: &str) -> Option<Level> {
    match text {
        "full" => Some(Level::Full),
        "lean" => Some(Level::Lean),
        "meta" => Some(Level::Meta),
        "skip" => Some(Level::Skip),
        _ => None,
    }
}

/// The order of docs/spec/config.md#levels: full > lean > meta > skip.
pub(crate) fn rank(level: Level) -> u8 {
    match level {
        Level::Full => 3,
        Level::Lean => 2,
        Level::Meta => 1,
        Level::Skip => 0,
    }
}

pub(crate) fn class_name(class: Option<KindClass>) -> &'static str {
    match class {
        Some(KindClass::Regular) => "regular",
        Some(KindClass::Replaceable) => "replaceable",
        Some(KindClass::Ephemeral) => "ephemeral",
        Some(KindClass::Addressable) => "addressable",
        None => "(none)",
    }
}

/// The kinds of the encrypted group: `4, 13, 445, 1059, 1234, 7374-7376, …`.
pub(crate) fn encrypted() -> String {
    runs(ENCRYPTED.map(|k| k.0))
}

/// `7374-7376, 10013`: runs of consecutive kinds as ranges.
pub(crate) fn runs(kinds: impl IntoIterator<Item = u16>) -> String {
    let mut out = String::new();
    let mut run: Option<(u16, u16)> = None;
    let flush = |out: &mut String, (a, b): (u16, u16)| {
        if !out.is_empty() {
            out.push_str(", ");
        }
        let _ = if a == b {
            write!(out, "{a}")
        } else {
            write!(out, "{a}-{b}")
        };
    };
    for k in kinds {
        run = match run {
            Some((a, b)) if b.checked_add(1) == Some(k) => Some((a, k)),
            Some(r) => {
                flush(&mut out, r);
                Some((k, k))
            }
            None => Some((k, k)),
        };
    }
    if let Some(r) = run {
        flush(&mut out, r);
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn rule(left: Left, level: Level) -> Rule {
        Rule {
            left,
            level,
            line: Some(1),
        }
    }

    /// Property: the rule that `decide` names gives the level that core's resolver gives, for every kind, on rule
    /// sets that use each left side; so the explanation never disagrees with what collect stores. Source of truth:
    /// `KindPolicy`, the one resolver, and the precedence of docs/spec/config.md#kinds.
    #[test]
    fn decision_equals_policy() {
        let sets = [
            vec![],
            vec![
                rule(Left::Kind(7), Level::Meta),
                rule(Left::Range(30000, 30099), Level::Lean),
                rule(Left::Range(30020, 30030), Level::Full),
                rule(Left::Class(KindClass::Addressable), Level::Meta),
                rule(Left::Kind(24133), Level::Full),
                rule(Left::Kind(4), Level::Full),
            ],
            vec![
                rule(Left::Range(1000, 2000), Level::Skip),
                rule(Left::Class(KindClass::Regular), Level::Lean),
                rule(Left::Range(20000, 20010), Level::Meta),
            ],
        ];
        for (i, rules) in sets.into_iter().enumerate() {
            for (default, encrypted) in [(Level::Full, Level::Lean), (Level::Skip, Level::Meta)] {
                let kinds = Kinds::new(
                    rule(Left::Default, default),
                    rule(Left::Encrypted, encrypted),
                    rules.clone(),
                    Some(16_384),
                )
                .unwrap();
                for k in 0..=u16::MAX {
                    assert_eq!(kinds.decide(k).level, kinds.level(k), "set {i}, kind {k}");
                }
            }
        }
    }

    #[test]
    fn runs_join_consecutive_kinds() {
        assert_eq!(
            encrypted(),
            "4, 13, 445, 1059, 1234, 7374-7376, 10013, 17375, 30024, 31234"
        );
        assert_eq!(runs([]), "");
        assert_eq!(runs([65534, 65535]), "65534-65535");
    }
}
