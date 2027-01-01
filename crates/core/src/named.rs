//! The relays that an event names: that is how this installation finds them. Texts of an event are hostile: each passes
//! `url::canonical`, and an event gives a bounded number of them.

use crate::Kind;
use crate::url::{RelayUrl, canonical};

/// Of one event, the first ones: a real list has tens, and a spammer writes thousands.
pub const MOST: usize = 100;

const CONTACTS: Kind = Kind(3);
const RELAY_LIST: Kind = Kind(10_002);
const MONITORED: Kind = Kind(30_166);

/// Where the address came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NamedIn {
    /// The relays that an author uses (NIP-65), or the older form of it in a list of contacts.
    RelayList,
    /// What another monitor looks at (NIP-66).
    Monitor,
    /// A tag of any event.
    Tag,
    /// The list of this program.
    Seed,
    Import,
    Person,
}

impl NamedIn {
    pub const ALL: [NamedIn; 6] = [
        NamedIn::RelayList,
        NamedIn::Monitor,
        NamedIn::Tag,
        NamedIn::Seed,
        NamedIn::Import,
        NamedIn::Person,
    ];

    pub fn of_word(word: &str) -> Option<NamedIn> {
        NamedIn::ALL.into_iter().find(|one| one.word() == word)
    }

    pub fn word(self) -> &'static str {
        match self {
            NamedIn::RelayList => "relay_list",
            NamedIn::Monitor => "monitor",
            NamedIn::Tag => "tag",
            NamedIn::Seed => "seed",
            NamedIn::Import => "import",
            NamedIn::Person => "person",
        }
    }
}

/// The relays that an event of `kind` names, each once, and the root of each host beside them: what is written after the
/// host is often no relay of its own, and the root is.
pub fn named(kind: Kind, tags: &[Vec<String>], content: &str) -> Vec<(RelayUrl, NamedIn)> {
    let of_tag = |name: &'static str, by: NamedIn| {
        let values = tags
            .iter()
            .filter(move |t| t.first().is_some_and(|n| n == name));
        values.filter_map(move |t| Some((t.get(1)?.clone(), by)))
    };
    let mut texts: Vec<(String, NamedIn)> = match kind {
        RELAY_LIST => of_tag("r", NamedIn::RelayList).take(MOST).collect(),
        MONITORED => of_tag("d", NamedIn::Monitor).take(MOST).collect(),
        _ => {
            let links = tags
                .iter()
                .flat_map(|t| t.iter().skip(1))
                .filter(|v| is_link(v));
            links
                .take(MOST)
                .map(|v| (v.clone(), NamedIn::Tag))
                .collect()
        }
    };
    if kind == CONTACTS
        && let Ok(serde_json::Value::Object(relays)) = serde_json::from_str(content)
    {
        texts.splice(
            0..0,
            relays.into_iter().map(|(url, _)| (url, NamedIn::RelayList)),
        );
        texts.truncate(MOST);
    }
    let mut out: Vec<(RelayUrl, NamedIn)> = Vec::new();
    for (text, by) in texts {
        let Ok(url) = canonical(&text) else { continue };
        for url in [root(&url), Some(url)].into_iter().flatten() {
            if !out.iter().any(|(known, _)| *known == url) {
                out.push((url, by));
            }
        }
    }
    out
}

/// The root of the host of `url`; `None`: it is one.
fn root(url: &RelayUrl) -> Option<RelayUrl> {
    let path = Some(url.path()).filter(|path| !path.is_empty())?;
    canonical(url.as_str().strip_suffix(path)?).ok()
}

fn is_link(value: &str) -> bool {
    let start: String = value
        .trim_start()
        .chars()
        .take(6)
        .collect::<String>()
        .to_ascii_lowercase();
    start == "wss://" || start.starts_with("ws://")
}
