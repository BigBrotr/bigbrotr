//! Property: the pipe form is tab-separated with no header and words for symbols; `-q` keeps only the result
//! (`relay list`: the URLs; `status`: the verdict line); `TERM=dumb` gives ASCII only. Source of truth: the rows
//! "Pipe or file" and "-q" and the symbol list of docs/spec/cli.md#output, applied to the documents of
//! docs/spec/api.md (`crates/core/tests/golden/`).

use bigbrotr_core::doc::{ChecksDoc, EventDoc, EventRelaysDoc, ReadingsDoc, RelaysDoc, StatusDoc};

use super::ascii;
use super::event::event;
use super::examples::{checks, event_relays, golden, readings, relays};
use super::relay::relay;
use super::status::status;
use crate::cli::{Style, terminal_width};
use crate::relay::RelayShown;
use bigbrotr_store::ops::progress::{ascii_terminal, dumb_terminal};

/// `relay show` of the relay of api.md.
fn shown() -> RelayShown {
    RelayShown {
        relay: golden("relay"),
        now: Some(super::status::tests::relay_now()),
        collect: Some(super::status::tests::collect_now()),
        auth: false,
    }
}

/// The text of each v0.3 read document of api.md in `style`, by command.
fn texts(style: &Style) -> Vec<(&'static str, String)> {
    let page: EventRelaysDoc = golden("event_relays");
    vec![
        ("status", status(&golden::<StatusDoc>("status"), style)),
        (
            "event",
            event(&golden::<EventDoc>("event"), &page.items, style),
        ),
        ("event --relays", event_relays(&page, style)),
        ("relay list", relays(&golden::<RelaysDoc>("relays"), style)),
        ("relay show", relay(&shown(), style)),
        (
            "--readings",
            readings(&golden::<ReadingsDoc>("readings"), style),
        ),
        ("--checks", checks(&golden::<ChecksDoc>("checks"), style)),
    ]
}

const PIPE: Style = Style {
    tty: false,
    color: false,
    quiet: false,
    detail: false,
    cite: false,
    width: 80,
};
const TTY: Style = Style {
    tty: true,
    color: false,
    quiet: false,
    detail: false,
    cite: false,
    width: 80,
};

/// A number written with a thousands separator: a digit, a comma, three digits.
fn grouped(text: &str) -> bool {
    let b = text.as_bytes();
    b.windows(5)
        .any(|w| w[0].is_ascii_digit() && w[1] == b',' && w[2..].iter().all(u8::is_ascii_digit))
}

#[test]
fn pipe_is_tab_separated_words() {
    for (command, text) in texts(&PIPE) {
        assert!(!text.is_empty(), "{command}");
        for symbol in ['✓', '✗', '!'] {
            assert!(!text.contains(symbol), "{command}: {symbol} in {text}");
        }
        assert!(
            !grouped(&text),
            "{command}: a separator in a number: {text}"
        );
        assert!(!text.contains("\n\n"), "{command}: an empty line: {text}");
    }
    // A table has one row per item, tab-separated, and no header.
    let tables = [
        ("relay list", relays(&golden("relays"), &PIPE), 2),
        ("--readings", readings(&golden("readings"), &PIPE), 2),
        ("--checks", checks(&golden("checks"), &PIPE), 2),
    ];
    for (command, text, items) in tables {
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(rows.len(), items, "{command}: {text}");
        assert!(rows.iter().all(|r| r.contains('\t')), "{command}: {text}");
        let header = TTY_HEADERS.iter().any(|h| text.contains(h));
        assert!(!header, "{command}: {text}");
    }
    let relays_pipe = relays(&golden("relays"), &PIPE);
    assert!(
        relays_pipe.starts_with(
            "ws://b4voatfe…ct52c63.onion\tactive\tup\tnip77\t1904\t410204\t0.072\t0.971\topen\t\
             stored, kept 24 h\tno limit seen, 365 d declared\t212\n"
        ),
        "{relays_pipe}"
    );
    // The two tags of the event of api.md are two fields.
    let event_pipe = event(
        &golden("event"),
        &golden::<EventRelaysDoc>("event_relays").items,
        &PIPE,
    );
    assert!(
        event_pipe.contains("\ntags\tt nostr\tt relays\n"),
        "{event_pipe}"
    );
    // Each line of `status` and `relay show` is its label, a tab, then its parts.
    let status_pipe = status(&golden("status"), &PIPE);
    let relay_pipe = relay(&shown(), &PIPE);
    let nothing_lost = "Nothing was deleted, and nothing stored was lost.";
    for line in status_pipe.lines().chain(relay_pipe.lines()) {
        assert!(line.contains('\t') || line == nothing_lost, "{line}");
    }
    assert!(
        relay_pipe
            .contains("\naliases\twss://relay.example.com/inbox\twss://relay.example.com/nostr\n"),
        "{relay_pipe}"
    );
    assert!(
        status_pipe.contains("\nnotify\ton\tlast alert sent 09:12 UTC\n"),
        "{status_pipe}"
    );
    // A state without its mark, a value past its threshold with the word of its mark, and each way forward a record.
    for line in [
        "verdict\tfail\tCollectionPaused: 41.0 GB free, live stops below 41.3 GB\tsince 09:12 UTC",
        "more\tbigbrotr status disk",
        "collect\tpaused\tlive subscriptions closed\twhat live misses now is fetched again when it goes on",
        "stored\t859347126 events\t857204118 from 1702 relays\ttoday 401220\tyesterday 1104871\t8301557004 sightings up to 2027-05-17",
        "backup\ts3\tlast ok 31 h ago warning:\tlast proven 12 d ago",
        "alerts\tDiskLow\twarn\tsince 2027-07-06 11:20 UTC\t41 GB free, below 62 GB",
    ] {
        assert!(
            status_pipe.contains(&format!("{line}\n")),
            "{line}: {status_pipe}"
        );
    }
}

/// The first words of the header of each table on a terminal.
const TTY_HEADERS: [&str; 3] = ["RELAY", "STARTED (UTC)", "TIME (UTC)"];

#[test]
fn quiet_keeps_the_result() {
    for style in [TTY, PIPE] {
        let quiet = Style {
            quiet: true,
            ..style
        };
        let doc: StatusDoc = golden("status");
        let text = status(&doc, &quiet);
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.starts_with("verdict"), "{text}");
        assert_eq!(
            text,
            status(&doc, &style).lines().next().unwrap().to_owned() + "\n"
        );
        // The answer of a detail screen, with no way forward. It has no verdict, so it does not say that there is
        // nothing to do.
        let answer = relay(&shown(), &quiet);
        assert!(answer.ends_with(", and is read live.\n"), "{answer}");
        assert!(relay(&shown(), &style).starts_with(&answer), "{answer}");
        let list = relays(&golden("relays"), &quiet);
        assert_eq!(
            list,
            "ws://b4voatfe…ct52c63.onion\nws://mlzqqphw…te63hyzr.onion\n"
        );
    }
    // On a terminal the table has its header first.
    for (text, header) in [
        (relays(&golden("relays"), &TTY), TTY_HEADERS[0]),
        (readings(&golden("readings"), &TTY), TTY_HEADERS[1]),
        (checks(&golden("checks"), &TTY), TTY_HEADERS[2]),
    ] {
        assert!(text.starts_with(header), "{text}");
    }
}

#[test]
fn dumb_terminal_is_ascii() {
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        }
    };
    assert!(dumb_terminal(&env(&[("TERM", "dumb")])));
    assert!(ascii_terminal(&env(&[
        ("TERM", "dumb"),
        ("LANG", "C.UTF-8")
    ])));
    assert!(!dumb_terminal(&env(&[("TERM", "xterm-256color")])));
    // POSIX precedence: LC_ALL, then LC_CTYPE, then LANG; the first set and not empty names the encoding.
    assert!(!ascii_terminal(&env(&[("LANG", "en_US.UTF-8")])));
    assert!(!ascii_terminal(&env(&[
        ("LC_ALL", "C.utf8"),
        ("LANG", "C")
    ])));
    assert!(ascii_terminal(&env(&[
        ("LC_ALL", "C"),
        ("LANG", "en_US.UTF-8")
    ])));
    assert!(ascii_terminal(&env(&[
        ("LC_ALL", ""),
        ("LC_CTYPE", "POSIX")
    ])));
    assert!(ascii_terminal(&env(&[("LANG", "de_DE.ISO-8859-1")])));
    assert!(!ascii_terminal(&env(&[])));
    // The ASCII form of every text, on a terminal and in a pipe, holds ASCII only.
    for style in [TTY, PIPE] {
        for (command, text) in texts(&style) {
            let plain = ascii(&text);
            assert!(plain.is_ascii(), "{command}: {plain}");
            assert_eq!(plain.lines().count(), text.lines().count(), "{command}");
        }
    }
    let status_ascii = ascii(&status(&golden("status"), &TTY));
    assert!(
        status_ascii.contains("\nnotify    on | last alert sent 09:12 UTC\n"),
        "{status_ascii}"
    );
}

/// Property: the width is `COLUMNS` when it is a number, else the size of the terminal, else 80, and a narrower
/// terminal counts as 80. Source of truth: docs/spec/cli.md#first-screen, rule 1.
#[test]
fn width_of_the_terminal() {
    for (columns, size, want) in [
        (Some("132"), Some(100), 132),
        (Some(""), Some(100), 100),
        (Some("wide"), Some(100), 100),
        (Some("0"), Some(100), 100),
        (Some("-1"), None, 80),
        (Some("40"), Some(100), 80),
        (None, Some(100), 100),
        (None, Some(20), 80),
        // A terminal that knows no size says 0.
        (None, Some(0), 80),
        (None, None, 80),
    ] {
        let env = |name: &str| columns.filter(|_| name == "COLUMNS").map(str::to_owned);
        assert_eq!(terminal_width(&env, size), want, "{columns:?} {size:?}");
    }
}
