//! The seed list of a build as a file (docs/spec/census.md#seeds, #seeds-exclude), held to the rules by which
//! `gates/seeds/build` holds its own list, and read by the parser of the binary.

use std::fs;
use std::path::Path;

use bigbrotr_store::testkit::fresh_name;

use super::{Removed, root};

#[path = "../../../../gates/seeds/src/file.rs"]
#[allow(
    dead_code,
    unreachable_pub,
    reason = "a module of another crate, whose times the rules read"
)]
mod file;
#[path = "../../../../gates/seeds/src/list.rs"]
#[allow(unreachable_pub, reason = "a module of another crate")]
mod list;
#[path = "../../src/config/seeds.rs"]
#[allow(dead_code, reason = "the test reads a list, and estimates nothing")]
mod parser;

use list::Exclude;

/// How many relays the list of `text` has, when each rule holds and the binary reads every number of it.
fn parses(text: &str, exclude: &Exclude) -> Result<usize, String> {
    let relays = list::check(text, exclude)?;
    let read = parser::parse(text)?;
    read.nip77_share?;
    read.bytes?;
    read.text?;
    read.text_all?;
    assert_eq!(read.lines.len(), relays);
    Ok(relays)
}

/// The list that the folder `config` ships, `None` with none. A list needs the file of the relays that asked to leave
/// beside it.
fn shipped(config: &Path) -> Result<Option<usize>, String> {
    let (seeds, excluded) = (config.join("seeds.txt"), config.join("seeds-exclude.txt"));
    if !seeds.exists() && !excluded.exists() {
        return Ok(None);
    }
    let exclude = Exclude::read(&excluded)?;
    if !seeds.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&seeds).map_err(|e| e.to_string())?;
    parses(&text, &exclude).map(Some)
}

/// Property: a seed list has the header of the specification with every number, a window of at least 6 h, and one line per
/// relay, `<canonical URL>  # <share> <relays per event>`, one URL per host, with shares over 0 that rise to 1 at
/// most and at least one relay per event; it names no URL of the host of a relay that asked to leave, whether it asked by a URL or by the host. A list without the file of these relays is refused, and so is a
/// line of that file with no day, no issue, or no relay in its one form. The files of this checkout hold all of it; a
/// checkout with none passes, and `release-check` refuses to release it. Source of truth: docs/spec/census.md#seeds
/// ("Criteria", "Header", "Per line") and #seeds-exclude, and the two files in `seeds/`, written by hand.
#[test]
fn seeds_file_parses() {
    let good = include_str!("seeds/list.txt");
    let excluded = include_str!("seeds/excluded.txt");
    let exclude = Exclude::parse(excluded).unwrap();
    assert_eq!(parses(good, &exclude), Ok(3));
    let third = "ws://c.example:8080  # 1.000 1.56";
    let relays = &good[good.find("wss://a.example").unwrap()..];
    for (from, to, why) in [
        // The header: a key that is missing, two in the other order, a short window, numbers that are none.
        ("# nip77_share: 0.41 0.72\n", "", "the header has the keys"),
        (
            "# text: 143 42\n# text_all: 311 121\n",
            "# text_all: 311 121\n# text: 143 42\n",
            "the header has the keys",
        ),
        ("T18:00Z", "T17:59Z", "no pass of 6 h"),
        ("T18:00Z", "T11:00Z", "no pass of 6 h"),
        ("2027-01-19T12:00Z/", "", "no pass of 6 h"),
        ("rate: 1940000", "rate: 1.9M", "network_rate"),
        ("share: 0.41 0.72", "share: 0.72 0.41", "no NIP-77 share"),
        ("total 1 478", "total 1 20", "below the bytes"),
        ("text: 143 42", "text: 143", "no bytes of text"),
        // The lines.
        (relays, "", "the list has no relay"),
        (
            "wss://a.example  # 0.178 1.00",
            "wss://a.example",
            "line 15: not",
        ),
        (
            "wss://a.example  # 0.178 1.00",
            "wss://a.example  # 0.178",
            "line 15: not",
        ),
        ("# 0.178 1.00", "# 0.178 1.00 2", "line 15: not"),
        ("# 0.178 1.00", "# 0.178 -1", "line 15: not"),
        ("# 0.178 1.00", "# NaN 1.00", "line 15: not"),
        (
            "wss://a.example ",
            "wss://A.example ",
            "relay 1: the URL is not in its canonical form",
        ),
        (
            "wss://a.example ",
            "wss://a.example/ ",
            "relay 1: the URL is not in its canonical form",
        ),
        (
            "wss://a.example ",
            "https://a.example ",
            "relay 1: the URL is not in its canonical form",
        ),
        (
            "/nostr",
            "/4f1c8e0b7a2d9c3e5f6a1b8c7d0e9f2a3b4c5d6e7f8091a2b3c4d5e6f708192a",
            "relay 2: the URL has a secret path",
        ),
        (
            "ws://c.example:8080",
            "wss://a.example/inbox",
            "relay 3, wss://a.example/inbox: a second URL",
        ),
        (
            "0.301",
            "0.177",
            "relay 2, wss://b.example/nostr: the share",
        ),
        (
            "1.000 1.56",
            "1.001 1.56",
            "relay 3, ws://c.example:8080: the share",
        ),
        (
            "0.178 1.00",
            "0.000 1.00",
            "relay 1, wss://a.example: the share is 0",
        ),
        (
            "0.301 1.20",
            "0.301 0.99",
            "relay 2, wss://b.example/nostr: the share is 0 or an event has under one relay",
        ),
        // An address that does not last: a name that somebody else can have tomorrow, and a path that a bot made up.
        (
            "wss://a.example ",
            "wss://some-quick-name.trycloudflare.com ",
            "relay 1, wss://some-quick-name.trycloudflare.com: a name that does not last",
        ),
        (
            "/nostr",
            "/alpha-prism",
            "relay 2, wss://b.example/alpha-prism: a name that does not last, or a path that a bot made up",
        ),
        // The relays that asked to leave: each URL of the host, also when the request names one of them.
        (
            third,
            "wss://left.example/nostr  # 1.000 1.56",
            "relay 3, wss://left.example/nostr: its operator asked",
        ),
        (
            third,
            "ws://left.example:81  # 1.000 1.56",
            "relay 3, ws://left.example:81: its operator asked",
        ),
        (
            third,
            "wss://gone.example  # 1.000 1.56",
            "relay 3, wss://gone.example: its operator asked",
        ),
        (
            third,
            "ws://gone.example:81/x  # 1.000 1.56",
            "relay 3, ws://gone.example:81/x: its operator asked",
        ),
    ] {
        let text = good.replacen(from, to, 1);
        assert_ne!(text, good, "{from}");
        let error = parses(&text, &exclude).unwrap_err();
        assert!(error.contains(why), "{from:?} as {to:?}: {error}");
    }

    let form = "write the day and the issue";
    let relay = "neither a URL in its canonical form";
    for (line, why) in [
        ("gone.example", form),
        ("gone.example  # 2027-01-02", form),
        ("gone.example  # #12", form),
        ("gone.example  # 2027-02-30 #12", form),
        ("gone.example  # 2027-01-02 #0", form),
        ("gone.example  # 2027-01-02 12", form),
        ("Gone.example  # 2027-01-02 #12", relay),
        ("wss://gone.example/  # 2027-01-02 #12", relay),
        ("gone.example:81  # 2027-01-02 #12", relay),
        ("b\u{fc}cher.example  # 2027-01-02 #12", relay),
        ("https://gone.example  # 2027-01-02 #12", relay),
    ] {
        let error = Exclude::parse(&format!("# a comment\n{line}\n")).unwrap_err();
        assert!(
            error.starts_with("line 2: ") && error.contains(why),
            "{line}: {error}"
        );
    }
    // A host is one whole name: a name below it is another one, and an IDN has the form of the canonical URL.
    let url = |text: &str| bigbrotr_core::url::canonical(text).unwrap();
    let idn = Exclude::parse("xn--bcher-kva.example  # 2027-01-02 #12\n").unwrap();
    assert!(idn.holds(&url("wss://B\u{fc}cher.example./x")));
    assert!(!idn.holds(&url("wss://a.xn--bcher-kva.example")));
    assert_eq!(
        Exclude::parse("# None asked yet.\n"),
        Ok(Exclude::default())
    );

    // The files of a folder.
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(fresh_name());
    fs::create_dir_all(&dir).unwrap();
    let _removed = Removed(dir.clone());
    assert_eq!(shipped(&dir), Ok(None));
    fs::write(dir.join("seeds.txt"), good).unwrap();
    let error = shipped(&dir).unwrap_err();
    assert!(error.contains("seeds-exclude.txt is missing"), "{error}");
    fs::write(dir.join("seeds-exclude.txt"), excluded).unwrap();
    assert_eq!(shipped(&dir), Ok(Some(3)));
    fs::write(
        dir.join("seeds-exclude.txt"),
        "a.example  # 2027-01-02 #12\n",
    )
    .unwrap();
    let error = shipped(&dir).unwrap_err();
    assert!(
        error.contains("wss://a.example: its operator asked"),
        "{error}"
    );

    // The files of this checkout.
    if let Err(error) = shipped(&root().join("config")) {
        panic!("config: {error}");
    }
}
