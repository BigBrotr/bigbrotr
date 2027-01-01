//! Which kinds are stored and how whole (`[keep] kinds`), and which ones the search reads (`[search] kinds`). The level of
//! each kind comes from the one resolver of core, `KindPolicy`.

use bigbrotr_core::keep::Stored;
use bigbrotr_core::policy::{KindClass, PolicyError, Selector};
use bigbrotr_core::{Kind, KindPolicy, KindRuns, Level};
use toml::de::DeValue;

use super::value::{Item, Value, Wrong, quoted, string};

/// What is stored of an event: the word of the file, and the level of the store.
const STORED: [(&str, Stored, Level); 3] = [
    ("whole", Stored::Whole, Level::Full),
    ("without text", Stored::WithoutText, Level::Lean),
    ("not kept", Stored::Nothing, Level::Skip),
];

fn level_of(stored: Stored) -> Level {
    let found = STORED.iter().find(|(_, of, _)| *of == stored);
    found.map_or(Level::Full, |(.., level)| *level)
}

/// The groups of kinds that a line can name; `others` is every kind that no line names.
const GROUPS: [(&str, Selector); 4] = [
    ("encrypted", Selector::Encrypted),
    ("regular", Selector::Class(KindClass::Regular)),
    ("replaceable", Selector::Class(KindClass::Replaceable)),
    ("addressable", Selector::Class(KindClass::Addressable)),
];
const OTHERS: &str = "others";

/// `7` or `30000-30099`, in quotes or not.
fn kinds_of(item: &str) -> Result<(u16, u16), Wrong> {
    const FORM: &str = "write a number from 0 to 65535, as \"7\", or a range, as \"30000-30099\"";
    let one = |text: &str| {
        let is_number = text.bytes().all(|b| b.is_ascii_digit());
        is_number.then(|| text.parse::<u16>().ok()).flatten()
    };
    let (a, b) = item.split_once('-').unwrap_or((item, item));
    match (one(a), one(b)) {
        (Some(a), Some(b)) if a <= b => Ok((a, b)),
        _ => Err(FORM.into()),
    }
}

fn kinds_text((a, b): (u16, u16)) -> String {
    if a == b {
        a.to_string()
    } else {
        format!("{a}-{b}")
    }
}

fn selector((a, b): (u16, u16)) -> Selector {
    if a == b {
        Selector::Kind(Kind(a))
    } else {
        Selector::Range(Kind(a), Kind(b))
    }
}

/// Its place among the lines: a kind, a range from the narrowest on, the encrypted group, a class.
fn place(selector: Selector) -> (u8, u16, u16) {
    match selector {
        Selector::Kind(kind) => (0, 0, kind.0),
        Selector::Range(a, b) => (1, b.0.saturating_sub(a.0), a.0),
        Selector::Encrypted => (2, 0, 0),
        Selector::Class(KindClass::Regular) => (3, 0, 0),
        Selector::Class(KindClass::Replaceable) => (3, 0, 1),
        Selector::Class(_) => (3, 0, 2),
    }
}

/// The name of `selector` in the file.
fn name(selector: Selector) -> String {
    match selector {
        Selector::Kind(kind) => kind.0.to_string(),
        Selector::Range(a, b) => kinds_text((a.0, b.0)),
        group => {
            let found = GROUPS.iter().find(|(_, of)| *of == group);
            found.map_or_else(String::new, |(name, _)| (*name).to_owned())
        }
    }
}

/// `[keep] kinds`: a line for a kind, a range or a group, the narrowest one first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Kinds {
    /// The narrowest one first.
    rules: Vec<(Selector, Stored)>,
    others: Stored,
    policy: KindPolicy,
}

impl Kinds {
    fn of(mut rules: Vec<(Selector, Stored)>, others: Stored) -> Result<Kinds, String> {
        rules.sort_by_key(|(of, _)| place(*of));
        let levels: Vec<_> = rules
            .iter()
            .map(|(of, stored)| (*of, level_of(*stored)))
            .collect();
        let policy = KindPolicy::new(&levels, level_of(others)).map_err(|e| match e {
            PolicyError::Overlap(a, b) => format!(
                "\"{}\" and \"{}\" share some kinds, and neither holds the other; split them",
                name(a),
                name(b)
            ),
            PolicyError::EphemeralLean(of) => format!(
                "\"{}\" holds ephemeral kinds (20000 to 29999), which are \"whole\" or \"not kept\"",
                name(of)
            ),
            PolicyError::Repeated(of) => format!("\"{}\" stands twice", name(of)),
            PolicyError::EphemeralClass | PolicyError::ReversedRange(_) => {
                "a line names no kind".to_owned()
            }
        })?;
        Ok(Kinds {
            rules,
            others,
            policy,
        })
    }

    /// A line for a kind, a range or a group each.
    pub(crate) fn rules(&self) -> &[(Selector, Stored)] {
        &self.rules
    }

    /// What holds for a kind with no line.
    pub(crate) fn others(&self) -> Stored {
        self.others
    }

    /// The level of every kind.
    pub(crate) fn policy(&self) -> &KindPolicy {
        &self.policy
    }

    pub(crate) fn level(&self, kind: u16) -> Level {
        self.policy.level(Kind(kind))
    }

    /// How `kind` is stored, and the line that says so.
    pub(crate) fn stored(&self, kind: Kind) -> (&'static str, String) {
        let level = self.policy.level(kind);
        let word = STORED.iter().find(|(.., of)| *of == level);
        let class = kind.class();
        let holds = |of: &Selector| match of {
            Selector::Kind(one) => *one == kind,
            Selector::Range(a, b) => (a.0..=b.0).contains(&kind.0),
            Selector::Encrypted => kind.is_encrypted(),
            Selector::Class(of) => class == Some(*of),
        };
        let line = self.rules.iter().map(|(of, _)| *of).find(holds);
        let line = line.map_or_else(
            || match class {
                Some(KindClass::Ephemeral) => "ephemeral".to_owned(),
                _ => OTHERS.to_owned(),
            },
            name,
        );
        (word.map_or("whole", |(word, ..)| word), line)
    }

    /// The level of each line, by the words of the store, for the log of what was collected when.
    pub(crate) fn levels(&self) -> std::collections::BTreeMap<String, &'static str> {
        let rules = self
            .rules
            .iter()
            .map(|(of, stored)| (name(*of), level_of(*stored).as_str()));
        rules
            .chain([("default".to_owned(), level_of(self.others).as_str())])
            .collect()
    }
}

/// Every kind whole, but the encrypted ones without the text that nobody can read.
impl Default for Kinds {
    fn default() -> Kinds {
        let encrypted = vec![(Selector::Encrypted, Stored::WithoutText)];
        Kinds::of(encrypted.clone(), Stored::Whole).unwrap_or_else(|_| Kinds {
            rules: encrypted,
            others: Stored::Whole,
            policy: KindPolicy::all(Level::Full),
        })
    }
}

impl Value for Kinds {
    fn takes() -> String {
        "{ encrypted = \"without text\", \"7\" = \"not kept\", others = \"whole\" }: a kind, a range as \
         \"30000-30099\", or encrypted, regular, replaceable, addressable or others; each \"whole\", \
         \"without text\" or \"not kept\""
            .into()
    }

    fn read(item: &Item<'_>) -> Result<Kinds, Wrong> {
        let DeValue::Table(table) = item.get_ref() else {
            return Err(Wrong::default());
        };
        let Kinds {
            mut rules,
            mut others,
            ..
        } = Kinds::default();
        for (key, value) in table.iter() {
            let at = |wrong: Wrong| Wrong {
                at: Some(key.span().start),
                ..wrong
            };
            let word = string(value).map_err(at)?;
            let stored = STORED.iter().find(|(name, ..)| *name == word);
            let Some((_, stored, _)) = stored else {
                return Err(at(
                    "write \"whole\", \"without text\" or \"not kept\"".into()
                ));
            };
            let key = key.get_ref().trim();
            let group = GROUPS.iter().find(|(name, _)| *name == key);
            let of = match group {
                _ if key == OTHERS => {
                    others = *stored;
                    continue;
                }
                Some((_, group)) => *group,
                None => selector(kinds_of(key).map_err(at)?),
            };
            rules.retain(|(had, _)| *had != of);
            rules.push((of, *stored));
        }
        Kinds::of(rules, others).map_err(Wrong::from)
    }

    fn write(&self) -> String {
        let lines = lines(&self.rules, self.others);
        let lines: Vec<String> = lines
            .map(|(name, word)| match name.as_bytes().first() {
                Some(b'0'..=b'9') => format!("{} = {}", quoted(&name), quoted(word)),
                _ => format!("{name} = {}", quoted(word)),
            })
            .collect();
        format!("{{ {} }}", lines.join(", "))
    }
}

/// Each line of a rule by its name and its word, `others` last.
pub(crate) fn lines(
    rules: &[(Selector, Stored)],
    others: Stored,
) -> impl Iterator<Item = (String, &'static str)> {
    let word = |stored: Stored| {
        let found = STORED.iter().find(|(_, of, _)| *of == stored);
        found.map_or("whole", |(word, ..)| *word)
    };
    let rules = rules
        .iter()
        .map(move |(of, stored)| (name(*of), word(*stored)));
    rules.chain([(OTHERS.to_owned(), word(others))])
}

/// `[search] kinds`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SearchKinds {
    /// Those that people read, by the kind registry.
    #[default]
    Text,
    All,
    /// No search, and no index.
    None,
    List(Vec<(u16, u16)>),
}

impl SearchKinds {
    /// `None`: the search is off.
    pub(crate) fn runs(&self) -> Option<KindRuns> {
        match self {
            SearchKinds::Text => Some(KindRuns::readable()),
            SearchKinds::All => Some(KindRuns::all()),
            SearchKinds::None => None,
            SearchKinds::List(list) => {
                let all = list.iter().flat_map(|(a, b)| (*a..=*b).map(Kind));
                Some(all.collect())
            }
        }
    }
}

impl Value for SearchKinds {
    fn takes() -> String {
        "\"text\" (what people read), \"all\", \"none\", or a list, as [1, 30023, \"30000-30009\"]"
            .into()
    }

    fn read(item: &Item<'_>) -> Result<SearchKinds, Wrong> {
        let entries = match item.get_ref() {
            DeValue::Array(entries) if !entries.is_empty() => entries,
            _ => {
                return match string(item)? {
                    "text" => Ok(SearchKinds::Text),
                    "all" => Ok(SearchKinds::All),
                    "none" => Ok(SearchKinds::None),
                    _ => Err(Wrong::default()),
                };
            }
        };
        let kinds = entries.iter().map(|entry| {
            let kinds = match entry.get_ref() {
                DeValue::Integer(n) => kinds_of(n.as_str()),
                _ => string(entry).and_then(kinds_of),
            };
            kinds.map_err(|wrong| Wrong {
                at: Some(entry.span().start),
                ..wrong
            })
        });
        kinds.collect::<Result<_, _>>().map(SearchKinds::List)
    }

    fn write(&self) -> String {
        match self {
            SearchKinds::Text => quoted("text"),
            SearchKinds::All => quoted("all"),
            SearchKinds::None => quoted("none"),
            SearchKinds::List(list) => {
                let kinds = list.iter().map(|kinds| match kinds {
                    (a, b) if a == b => a.to_string(),
                    range => quoted(&kinds_text(*range)),
                });
                format!("[{}]", kinds.collect::<Vec<_>>().join(", "))
            }
        }
    }
}
