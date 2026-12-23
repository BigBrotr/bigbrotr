//! The kind registry (docs/spec/data.md#kind-registry). Sources of truth: the file `config/kinds.tsv`, read here again
//! by its rules of form, and the kind tables of docs/spec/config.md#encrypted, #search-kinds and
//! docs/spec/collect.md#restricted.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use bigbrotr_core::Kind;
use bigbrotr_core::kinds::{ENCRYPTED, Family, LINES, ONE_TIME_KEY, READABLE, RESTRICTED};

const FAMILIES: [&str; 13] = [
    "profile",
    "note",
    "reaction",
    "message",
    "list",
    "payment",
    "relay",
    "moderation",
    "media",
    "market",
    "group",
    "machine",
    "other",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The kinds of the first cell of each table row of the section `anchor` of a specification file.
fn table(file: &str, anchor: &str) -> BTreeSet<u16> {
    let text = std::fs::read_to_string(root().join("docs/spec").join(file)).unwrap();
    let start = text.find(&format!("<a id=\"{anchor}\"></a>")).unwrap();
    let section = &text[start..];
    let section = &section[..section[1..].find("<a id=").unwrap()];
    section
        .lines()
        .filter_map(|l| l.strip_prefix("| ")?.split(" |").next())
        .flat_map(|cell| cell.split(", "))
        .filter_map(|k| k.parse().ok())
        .collect()
}

/// Every line has five fields: a kind or a range, a name in lower case, a NIP of two characters or none, a family of
/// the list, and marks of the three words; no kind is named by two lines of one kind; and each kind reads as its own
/// line says, or, without one, as the range that holds it.
#[test]
fn file_parses() {
    let text = std::fs::read_to_string(root().join("config/kinds.tsv")).unwrap();
    assert!(text.ends_with('\n') && !text.contains('\r'));
    let mut single = BTreeSet::new();
    let mut ranges = Vec::new();
    let mut families = BTreeSet::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [kind, name, nip, family, marks] = fields[..] else {
            panic!("{line:?}: {} fields", fields.len());
        };
        assert!(
            !name.is_empty() && name.trim() == name && name.to_lowercase() == name,
            "{line:?}: the name"
        );
        assert!(
            nip.is_empty()
                || (nip.len() == 2
                    && nip
                        .bytes()
                        .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())),
            "{line:?}: the NIP"
        );
        assert!(FAMILIES.contains(&family), "{line:?}: the family");
        families.insert(family);
        let marks: Vec<&str> = marks.split(' ').filter(|m| !m.is_empty()).collect();
        assert!(
            marks
                .iter()
                .all(|m| ["encrypted", "restricted", "text", "one_time_key"].contains(m)),
            "{line:?}: the marks"
        );
        let want = (name, nip, family, marks);
        match kind.split_once('-') {
            None => {
                let kind: u16 = kind.parse().unwrap();
                assert!(single.insert(kind), "{line:?}: a second line of the kind");
                assert_eq!(read(kind), want, "{line:?}");
            }
            Some((first, last)) => {
                let (first, last): (u16, u16) = (first.parse().unwrap(), last.parse().unwrap());
                assert!(first <= last, "{line:?}: a reversed range");
                ranges.push((first, last, want));
            }
        }
    }
    for (first, last, want) in ranges {
        let own: Vec<u16> = (first..=last).filter(|k| !single.contains(k)).collect();
        assert!(
            own.len() > 1,
            "{first}-{last}: a range of no kind of its own"
        );
        for k in own {
            assert_eq!(read(k), want, "kind {k} of {first}-{last}");
        }
    }
    assert_eq!(LINES.len(), text.lines().count());
    assert_eq!(families.len(), FAMILIES.len(), "a family with no line");
}

/// What the registry says of a kind, in the words of the file.
fn read(kind: u16) -> (&'static str, &'static str, &'static str, Vec<&'static str>) {
    let k = Kind(kind);
    let marks = k.line().map_or(&[][..], |l| l.marks);
    let marks: Vec<&str> = marks.iter().map(|m| m.as_str()).collect();
    assert_eq!(k.is_encrypted(), marks.contains(&"encrypted"), "{kind}");
    assert_eq!(k.is_restricted(), marks.contains(&"restricted"), "{kind}");
    assert_eq!(
        k.has_one_time_key(),
        marks.contains(&"one_time_key"),
        "{kind}"
    );
    (k.name(), k.nip(), k.family().as_str(), marks)
}

/// The three sets are the tables of the specification, and the code holds none as a list of its own.
#[test]
fn one_list() {
    let numbers = |set: &[Kind]| set.iter().map(|k| k.0).collect::<BTreeSet<u16>>();
    assert_eq!(numbers(&ENCRYPTED), table("config.md", "encrypted"));
    assert_eq!(numbers(&RESTRICTED), table("collect.md", "restricted"));
    assert_eq!(numbers(&RESTRICTED), BTreeSet::from([4, 78, 1059, 30078]));
    assert_eq!(numbers(&READABLE), table("config.md", "search-kinds"));
    assert_eq!(numbers(&ONE_TIME_KEY), BTreeSet::from([445, 1059]));
    for k in 0..=u16::MAX {
        assert_eq!(Kind(k).is_encrypted(), ENCRYPTED.contains(&Kind(k)), "{k}");
        assert_eq!(
            Kind(k).is_restricted(),
            RESTRICTED.contains(&Kind(k)),
            "{k}"
        );
    }

    let sets = [
        &ENCRYPTED[..],
        &RESTRICTED[..],
        &READABLE[..],
        &ONE_TIME_KEY[..],
    ]
    .map(numbers);
    let mut read = 0;
    for file in code() {
        let text = std::fs::read_to_string(&file).unwrap();
        let text = text.split("\nmod tests {").next().unwrap();
        read += 1;
        if let Some(line) = sets.iter().find_map(|set| listed(text, set)) {
            panic!(
                "{}:{line}: a second list of a set of config/kinds.tsv",
                file.display()
            );
        }
    }
    assert!(read > 200, "{read} files of code read");
    // The search finds a list in each form that code gives it, and passes a number that stands alone.
    for list in [
        "const R: [u16; 4] = [4, 78, 1059, 30078];",
        "[\n    Kind(4),\n    Kind(78),\n    Kind(1_059),\n    Kind(30_078),\n]",
        "WHERE kind IN (4, 1059, 78)",
        "4 | 13 | 445 | 1059 | 1234 | 7374 | 7375 | 7376 | 10013 | 17375 | 31234 => true,",
    ] {
        assert!(sets.iter().any(|set| listed(list, set).is_some()), "{list}");
    }
    for other in [
        "AND kind != 1059",
        "// kinds 4, 78, 1059 and 30078",
        "-- 4, 78, 1059",
    ] {
        assert!(
            sets.iter().all(|set| listed(other, set).is_none()),
            "{other}"
        );
    }
}

/// The line where 20 lines of `text` name all the kinds of `set` but one at most, if any do. A comment is no code.
fn listed(text: &str, set: &BTreeSet<u16>) -> Option<usize> {
    let kinds: Vec<BTreeSet<u16>> = text
        .lines()
        .map(|l| {
            let code = l.split("//").next().unwrap().split("--").next().unwrap();
            code.replace('_', "")
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter_map(|word| word.parse().ok())
                .filter(|k| set.contains(k))
                .collect()
        })
        .collect();
    let near = |i: usize| {
        kinds[i..]
            .iter()
            .take(20)
            .flatten()
            .collect::<BTreeSet<_>>()
    };
    (0..kinds.len())
        .find(|&i| !kinds[i].is_empty() && near(i).len() + 1 >= set.len())
        .map(|i| i + 1)
}

/// The files of the code: the sources and the job SQL of each crate, the schema files and the sources of the tools in
/// `gates/`, without tests; `fixture.rs` is the self-test of the seed tool, whose truth is a list of its own.
fn code() -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut folders = ["crates", "migrations", "gates"]
        .map(|f| root().join(f))
        .to_vec();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap();
            if path.is_dir() {
                if name != "tests" && name != "target" {
                    folders.push(path);
                }
            } else if name != "tests.rs"
                && name != "fixture.rs"
                && ["rs", "sql", "html", "js"]
                    .iter()
                    .any(|e| name.ends_with(&format!(".{e}")))
            {
                files.push(path);
            }
        }
    }
    files
}

/// A kind with no line has the family `other`, no name, no NIP and no mark; the first and the last kind of all are read.
#[test]
fn unknown_is_other() {
    assert_eq!(read(3), ("follow list", "02", "list", vec![]));
    let unnamed: Vec<u16> = (0..=u16::MAX)
        .filter(|k| !LINES.iter().any(|l| (l.first.0..=l.last.0).contains(k)))
        .collect();
    assert!(unnamed.contains(&65535) && unnamed.contains(&2));
    for k in unnamed {
        assert_eq!(read(k), ("", "", "other", vec![]), "kind {k}");
        assert_eq!(Kind(k).family(), Family::Other);
    }
}
