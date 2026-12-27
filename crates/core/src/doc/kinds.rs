//! `bigbrotr.kinds/1`: the kind registry of the build with what this installation keeps of each kind
//! (docs/spec/api.md#res-kinds). It is made from the build and the configuration, no engine.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Links;
use crate::kinds::{Family, LINES, Mark};
use crate::policy::{KindClass, KindPolicy};
use crate::{Kind, Level};

format_word!(KindsFormat, "bigbrotr.kinds/1");

/// The kinds of the registry, or those that were asked for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindsDoc {
    pub format: KindsFormat,
    /// In the order of `kind_min`.
    pub items: Vec<KindItem>,
    /// The time of the request.
    pub as_of_ms: i64,
    pub links: Links,
}

/// One kind, or the kinds of one line of the registry with one class and one storage level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindItem {
    /// The first kind number of the item.
    pub kind_min: u16,
    /// The last kind number of the item, included; equal to `kind_min` for one kind.
    pub kind_max: u16,
    /// The name of the kind in its NIP, in lower case; null for a kind that no line of the registry names.
    pub name: Option<String>,
    /// The NIP that defines the kind, such as `01` or `B0`; null when none does.
    pub nip: Option<String>,
    pub family: Family,
    /// The NIP-01 class; null for a number outside its ranges.
    pub class: Option<KindClass>,
    /// The level at which the running configuration stores the kind; `skip`: it is not collected. The level of a stored
    /// event is in its own document.
    pub level: Level,
    /// What sets the kind apart for this installation; `[]` for most kinds.
    pub marks: Vec<Mark>,
}

impl KindItem {
    /// `kind` as the registry names it, at its level of `policy`.
    fn of(kind: Kind, policy: &KindPolicy) -> KindItem {
        KindItem {
            kind_min: kind.0,
            kind_max: kind.0,
            name: word(kind.name()),
            nip: word(kind.nip()),
            family: kind.family(),
            class: kind.class(),
            level: policy.level(kind),
            marks: kind.line().map_or(Vec::new(), |line| line.marks.to_vec()),
        }
    }

    /// Whether `next` is the same but for its number.
    fn is_as(&self, next: &KindItem) -> bool {
        let same = KindItem {
            kind_min: self.kind_min,
            kind_max: self.kind_max,
            ..next.clone()
        };
        *self == same
    }
}

fn word(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// Every line of the registry of one of `families` (none: of every family). A range is cut where the class of its kinds
/// or their level of `policy` changes; a kind in it that has a line of its own says nothing of it.
pub fn kinds_of_registry(families: &[Family], policy: &KindPolicy) -> Vec<KindItem> {
    let mut items: Vec<KindItem> = Vec::new();
    let of_family = |f: Family| families.is_empty() || families.contains(&f);
    for line in LINES.iter().filter(|line| of_family(line.family)) {
        let mut of_line: Vec<KindItem> = Vec::new();
        let own = |kind: &Kind| kind.line() == Some(line);
        for kind in (line.first.0..=line.last.0).map(Kind).filter(own) {
            let item = KindItem::of(kind, policy);
            match of_line.last_mut() {
                Some(last) if last.is_as(&item) => last.kind_max = kind.0,
                Some(last) => {
                    last.kind_max = kind.0 - 1;
                    of_line.push(item);
                }
                None => of_line.push(item),
            }
        }
        if let Some(first) = of_line.first_mut() {
            first.kind_min = line.first.0;
        }
        if let Some(last) = of_line.last_mut() {
            last.kind_max = line.last.0;
        }
        items.append(&mut of_line);
    }
    items.sort_by_key(|item| item.kind_min);
    items
}

/// One item for each of `kinds`, also for a kind that no line names.
pub fn kinds_named(kinds: &[u16], policy: &KindPolicy) -> Vec<KindItem> {
    let items = kinds.iter().map(|kind| KindItem::of(Kind(*kind), policy));
    items.collect()
}
