//! The kind registry (docs/spec/data.md#kind-registry): `config/kinds.tsv`, the one list of kinds. The compiler reads
//! it, so a line that is not in the form of the specification stops the build, and no run can meet one.

use std::collections::BTreeMap;

use crate::Kind;

const TEXT: &str = include_str!("../../../config/kinds.tsv");

/// Every line of the file, in its order. A build that stops here prints the first wrong line.
pub static LINES: [Line; lines(TEXT)] = match read(TEXT) {
    Ok(lines) => lines,
    Err(line) => panic!("{}", line),
};

/// The kinds whose content is ciphertext by their NIP (docs/spec/config.md#encrypted): a storage group only. It decides
/// how much of an event is stored, never what a session proves: that is `RESTRICTED`, which this group leaves as it is.
pub const ENCRYPTED: [Kind; count(Mark::Encrypted)] = set(Mark::Encrypted);

/// The kinds that relays serve only to a party of the event, so absence is never claimed for them
/// (docs/spec/collect.md#restricted). Part of the logical model (docs/spec/data.md#freeze).
pub const RESTRICTED: [Kind; count(Mark::Restricted)] = set(Mark::Restricted);

/// The kinds whose content a person writes to be read (docs/spec/config.md#search-kinds): what the text index of the
/// search holds by default.
pub const READABLE: [Kind; count(Mark::Text)] = set(Mark::Text);

/// The kinds whose events are each signed by a fresh key, by their NIP: such an event makes no author
/// (docs/spec/statistics.md#author-kind).
pub const ONE_TIME_KEY: [Kind; count(Mark::OneTimeKey)] = set(Mark::OneTimeKey);

/// Kinds without the mark `encrypted` or `restricted` that a relay can refuse to an anonymous reader as it refuses the
/// marked ones: the direct and file messages of NIP-17, the MLS welcome, and two numbers beside the gift wrap (measured:
/// `Kind::is_private`).
const UNMARKED_PRIVATE: [Kind; 5] = [Kind(14), Kind(15), Kind(444), Kind(1058), Kind(1060)];

/// One line of the registry: one kind, or a closed range of kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub first: Kind,
    pub last: Kind,
    pub name: &'static str,
    /// The NIP that defines the kind, as `01` or `B0`; empty when none does.
    pub nip: &'static str,
    pub family: Family,
    pub marks: &'static [Mark],
}

/// What sets a kind apart: `encrypted`, its content is ciphertext; `restricted`, relays serve it only to a party of the
/// event; `text`, a person writes its content to be read. An open list.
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
#[serde(rename_all = "snake_case")]
pub enum Mark {
    Encrypted,
    Restricted,
    Text,
    OneTimeKey,
}

/// The group of a kind, for a readable picture of the traffic. An open list.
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
pub enum Family {
    Profile,
    Note,
    Reaction,
    Message,
    List,
    Payment,
    Relay,
    Moderation,
    Media,
    Market,
    Group,
    Machine,
    Other,
}

impl Mark {
    pub fn as_str(self) -> &'static str {
        match self {
            Mark::Encrypted => "encrypted",
            Mark::Restricted => "restricted",
            Mark::Text => "text",
            Mark::OneTimeKey => "one_time_key",
        }
    }
}

impl Family {
    /// Every family, in the order of their words.
    pub const ALL: [Family; 13] = [
        Family::Group,
        Family::List,
        Family::Machine,
        Family::Market,
        Family::Media,
        Family::Message,
        Family::Moderation,
        Family::Note,
        Family::Other,
        Family::Payment,
        Family::Profile,
        Family::Reaction,
        Family::Relay,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Family::Profile => "profile",
            Family::Note => "note",
            Family::Reaction => "reaction",
            Family::Message => "message",
            Family::List => "list",
            Family::Payment => "payment",
            Family::Relay => "relay",
            Family::Moderation => "moderation",
            Family::Media => "media",
            Family::Market => "market",
            Family::Group => "group",
            Family::Machine => "machine",
            Family::Other => "other",
        }
    }

    /// The name of the family on a page. It is the word of the API where this says what the kinds are; "media" was read as
    /// photos and video, and most of its events can be torrents.
    pub fn name(self) -> &'static str {
        match self {
            Family::Media => "media, files and torrents",
            family => family.as_str(),
        }
    }

    const fn read(word: &str) -> Option<Family> {
        Some(match word.as_bytes() {
            b"profile" => Family::Profile,
            b"note" => Family::Note,
            b"reaction" => Family::Reaction,
            b"message" => Family::Message,
            b"list" => Family::List,
            b"payment" => Family::Payment,
            b"relay" => Family::Relay,
            b"moderation" => Family::Moderation,
            b"media" => Family::Media,
            b"market" => Family::Market,
            b"group" => Family::Group,
            b"machine" => Family::Machine,
            b"other" => Family::Other,
            _ => return None,
        })
    }
}

impl Kind {
    /// The line that names the kind: its own, else the range that holds it.
    pub fn line(self) -> Option<&'static Line> {
        line(&LINES, self)
    }

    /// Empty for a kind that no line names.
    pub fn name(self) -> &'static str {
        self.line().map_or("", |l| l.name)
    }

    /// Empty when no NIP defines the kind.
    pub fn nip(self) -> &'static str {
        self.line().map_or("", |l| l.nip)
    }

    pub fn family(self) -> Family {
        self.line().map_or(Family::Other, |l| l.family)
    }

    pub fn is_encrypted(self) -> bool {
        ENCRYPTED.contains(&self)
    }

    pub fn is_restricted(self) -> bool {
        RESTRICTED.contains(&self)
    }

    pub fn has_one_time_key(self) -> bool {
        ONE_TIME_KEY.contains(&self)
    }

    /// A relay can close a `REQ` that lists the kind with `auth-required:` and serve the same `REQ` without it: a kind
    /// with the mark `encrypted` or `restricted`, or one of `UNMARKED_PRIVATE` (docs/spec/collect.md#live-filter).
    pub fn is_private(self) -> bool {
        self.is_encrypted() || self.is_restricted() || UNMARKED_PRIVATE.contains(&self)
    }
}

/// Each kind that `lines` name with its line, ranges written out: the kinds whose `Kind::line` is not `None`.
pub fn rows(lines: &[Line]) -> BTreeMap<Kind, &Line> {
    let (single, ranges): (Vec<&Line>, Vec<&Line>) = lines.iter().partition(|l| l.first == l.last);
    // The lines of one kind last: each takes the place of the range that holds it.
    ranges
        .into_iter()
        .chain(single)
        .flat_map(|l| (l.first.0..=l.last.0).map(move |k| (Kind(k), l)))
        .collect()
}

fn line(lines: &[Line], kind: Kind) -> Option<&Line> {
    let single = lines.iter().find(|l| l.first == kind && l.last == kind);
    single.or_else(|| lines.iter().find(|l| l.first <= kind && kind <= l.last))
}

/// `text` before and after the first `sep`.
const fn cut(text: &str, sep: u8) -> Option<(&str, &str)> {
    let mut i = 0;
    while i < text.len() {
        if text.as_bytes()[i] == sep {
            let (head, tail) = text.split_at(i);
            return Some((head, tail.split_at(1).1));
        }
        i += 1;
    }
    None
}

const fn lines(mut text: &str) -> usize {
    let mut n = 0;
    while let Some((_, rest)) = cut(text, b'\n') {
        text = rest;
        n += 1;
    }
    n
}

/// The lines of `text`, else the first wrong one: a line that `Line::read` refuses, a kind that an earlier line of one
/// kind names or passes, a range that begins in or before an earlier range, or a last line with no end.
const fn read<const N: usize>(mut text: &'static str) -> Result<[Line; N], &'static str> {
    let mut lines = [Line {
        first: Kind(0),
        last: Kind(0),
        name: "",
        nip: "",
        family: Family::Other,
        marks: &[],
    }; N];
    let (mut single, mut range) = (None, None);
    let mut n = 0;
    while let Some((text_line, rest)) = cut(text, b'\n') {
        let Some(line) = Line::read(text_line) else {
            return Err(text_line);
        };
        let before = if line.first.0 == line.last.0 {
            &mut single
        } else {
            &mut range
        };
        if let Some(before) = *before
            && line.first.0 <= before
        {
            return Err(text_line);
        }
        *before = Some(line.last.0);
        lines[n] = line;
        text = rest;
        n += 1;
    }
    if text.is_empty() {
        Ok(lines)
    } else {
        Err(text)
    }
}

impl Line {
    const fn read(line: &'static str) -> Option<Line> {
        let mut fields = [""; 5];
        let mut rest = line;
        let mut i = 0;
        while i < 4 {
            let Some((field, tail)) = cut(rest, b'\t') else {
                return None;
            };
            fields[i] = field;
            rest = tail;
            i += 1;
        }
        fields[4] = rest;
        let [kind, name, nip, family, marks] = fields;
        let (first, last) = match cut(kind, b'-') {
            Some((first, last)) => (number(first), number(last)),
            None => (number(kind), number(kind)),
        };
        let marks: &[Mark] = match marks.as_bytes() {
            b"" => &[],
            b"encrypted" => &[Mark::Encrypted],
            b"restricted" => &[Mark::Restricted],
            b"encrypted restricted" => &[Mark::Encrypted, Mark::Restricted],
            b"text" => &[Mark::Text],
            b"encrypted one_time_key" => &[Mark::Encrypted, Mark::OneTimeKey],
            b"encrypted restricted one_time_key" => {
                &[Mark::Encrypted, Mark::Restricted, Mark::OneTimeKey]
            }
            _ => return None,
        };
        match (first, last, Family::read(family)) {
            // A mark is a decision on one kind, so a range has none.
            (Some(first), Some(last), Some(family))
                if first == last || (first < last && marks.is_empty()) =>
            {
                Some(Line {
                    first: Kind(first),
                    last: Kind(last),
                    name,
                    nip,
                    family,
                    marks,
                })
            }
            _ => None,
        }
    }

    const fn has(&self, mark: Mark) -> bool {
        let mut i = 0;
        while i < self.marks.len() {
            if matches!(
                (self.marks[i], mark),
                (Mark::Encrypted, Mark::Encrypted)
                    | (Mark::Restricted, Mark::Restricted)
                    | (Mark::Text, Mark::Text)
                    | (Mark::OneTimeKey, Mark::OneTimeKey)
            ) {
                return true;
            }
            i += 1;
        }
        false
    }
}

/// A kind as the file writes it: digits, with no sign and no leading zero, which `from_str_radix` would take.
const fn number(text: &str) -> Option<u16> {
    if text.len() > 1 && !matches!(text.as_bytes()[0], b'1'..=b'9') {
        return None;
    }
    match u16::from_str_radix(text, 10) {
        Ok(n) => Some(n),
        Err(_) => None,
    }
}

const fn count(mark: Mark) -> usize {
    let (mut i, mut n) = (0, 0);
    while i < LINES.len() {
        if LINES[i].has(mark) {
            n += 1;
        }
        i += 1;
    }
    n
}

const fn set<const N: usize>(mark: Mark) -> [Kind; N] {
    let mut kinds = [Kind(0); N];
    let (mut i, mut n) = (0, 0);
    while i < LINES.len() {
        if LINES[i].has(mark) {
            kinds[n] = LINES[i].first;
            n += 1;
        }
        i += 1;
    }
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Property: every line that is not in the form of docs/spec/data.md#kind-registry stops the read and is the line
    /// that it names. Source of truth: the table of the fields there, one case for each way to miss it.
    #[test]
    fn a_wrong_line_is_named() {
        const GOOD: &str = "1\tshort text note\t10\tnote\t\n";
        for (why, wrong) in [
            ("four fields", "3\tfollow list\t02\tlist"),
            ("six fields", "3\tfollow list\t02\tlist\t\t"),
            ("an empty line", ""),
            ("no kind", "\tfollow list\t02\tlist\t"),
            ("a word as kind", "three\tfollow list\t02\tlist\t"),
            ("a sign", "+3\tfollow list\t02\tlist\t"),
            ("a leading zero", "03\tfollow list\t02\tlist\t"),
            ("a kind above 65535", "65536\tx\t\tother\t"),
            ("a range above 65535", "65535-65536\tx\t\tother\t"),
            ("a reversed range", "9-3\tx\t\tother\t"),
            ("a range with one end", "3-\tx\t\tother\t"),
            ("three ends", "3-4-5\tx\t\tother\t"),
            ("a family of no list", "3\tfollow list\t02\tlists\t"),
            ("a family in upper case", "3\tfollow list\t02\tList\t"),
            ("an unknown mark", "3\tfollow list\t02\tlist\tsecret"),
            ("a mark twice", "3\tx\t02\tlist\tencrypted encrypted"),
            (
                "the marks in the other order",
                "3\tx\t02\tlist\trestricted encrypted",
            ),
            ("a mark on a range", "3-4\tx\t02\tlist\tencrypted"),
            ("ciphertext to be read", "3\tx\t02\tlist\tencrypted text"),
            ("a carriage return", "3\tfollow list\t02\tlist\t\r"),
            ("the kind twice", "1\tnote\t10\tnote\t"),
            ("the kind twice, as a range", "1-1\tnote\t10\tnote\t"),
            (
                "a kind after a later one",
                "0\tuser metadata\t01\tprofile\t",
            ),
        ] {
            let text: &'static str = format!("{GOOD}{wrong}\n").leak();
            assert_eq!(read::<2>(text), Err(wrong), "{why}");
        }
        let unended: &'static str = format!("{GOOD}3\tfollow list\t02\tlist\t").leak();
        assert_eq!(
            read::<1>(unended),
            Err("3\tfollow list\t02\tlist\t"),
            "a last line with no end"
        );
        for (why, second) in [
            ("the range twice", "10-20"),
            ("a range in a range", "12-15"),
            ("a range that shares an end", "20-30"),
        ] {
            let wrong = format!("{second}\tx\t\tother\t");
            let text: &'static str = format!("10-20\tx\t\tother\t\n{wrong}\n").leak();
            assert_eq!(read::<2>(text), Err(wrong.as_str()), "{why}");
        }
    }

    /// Property: a line of one kind wins over a range that holds it, before or after it in the file; a range holds
    /// both its ends; `5-5` is the one kind 5; and the first and the last kind of all can have a line.
    #[test]
    fn a_single_kind_wins_over_a_range() {
        let lines: [Line; 5] = read(
            "0-10\tfirst range\t\tother\t\n5-5\tfive\t\tnote\t\n10\tten\t\tlist\tencrypted restricted\n\
             65534\tlast but one\t\tmedia\t\n65530-65535\tlast range\tB0\tgroup\t\n",
        )
        .unwrap();
        let name = |k| line(&lines, Kind(k)).map(|l| l.name);
        assert_eq!(name(0), Some("first range"));
        assert_eq!(name(4), Some("first range"));
        assert_eq!(name(5), Some("five"));
        assert_eq!(name(9), Some("first range"));
        assert_eq!(name(10), Some("ten"));
        assert_eq!(name(11), None);
        assert_eq!(name(65529), None);
        assert_eq!(name(65530), Some("last range"));
        assert_eq!(name(65534), Some("last but one"));
        assert_eq!(name(65535), Some("last range"));
        assert_eq!(lines[2].marks, [Mark::Encrypted, Mark::Restricted]);
        let named: Vec<(u16, &str)> = rows(&lines).iter().map(|(k, l)| (k.0, l.name)).collect();
        let want: Vec<(u16, &str)> = (0..=u16::MAX).filter_map(|k| Some((k, name(k)?))).collect();
        assert_eq!(named, want);
        assert_eq!(read::<0>(""), Ok([]), "an empty file has no line");
    }
}
