//! Text from strangers made inert for a terminal (docs/spec/security.md#output), and the ASCII form of a whole text
//! (docs/spec/cli.md#output). Every string that a relay or an author wrote (content, tags, URLs, names, error texts)
//! passes `inert` before it joins a line.

use std::fmt::Write;

use super::mark::Mark;
use crate::cli::Style;

/// The longest line of stranger text that a view prints: content, tags and URLs are cut to it, with `…`.
pub(crate) const LINE_CHARS: usize = 200;

/// `text` with each control character (C0, DEL, C1), each bidirectional control and each invisible character as a
/// visible escape `\u{202e}`, so no byte of it moves the cursor, starts an escape sequence, reorders a line or hides
/// a character. The rest is unchanged.
pub(crate) fn inert(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if hidden(c) {
            let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// A character that a terminal does not show as itself: the controls (C0, DEL, C1, `char::is_control`), the
/// bidirectional and invisible ones that docs/spec/security.md#output lists (U+200B to U+200F, U+202A to U+202E,
/// U+2066 to U+2069), and the others of the same kind: the Arabic letter mark, the line and paragraph separators
/// (some terminals break the line there), the word joiner and the invisible operators, and the byte order mark.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// A JSON text with each hidden character as the JSON escape `\u202e`: the same value for a JSON reader, and no
/// byte that a terminal does not show as itself. `serde_json` escapes the C0 controls only; the hidden characters can
/// stand only inside strings, where the escape is valid.
pub(crate) fn inert_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if hidden(c) {
            let _ = write!(out, "\\u{:04x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// A stranger string as one field of a line: `inert`, cut to `LINE_CHARS`.
pub(crate) fn inert_line(text: &str) -> String {
    inert_cut(text, LINE_CHARS)
}

/// A stranger string that can be long: one field of a line on a terminal, whole in a pipe, which is never cut
/// (docs/spec/cli.md#first-screen, rule 1).
pub(crate) fn inert_field(style: &Style, text: &str) -> String {
    if style.tty {
        inert_line(text)
    } else {
        inert(text)
    }
}

/// `inert(text)` cut to `max` characters: the cut text ends with `…`.
pub(crate) fn inert_cut(text: &str, max: usize) -> String {
    let shown = inert(text);
    if shown.chars().count() <= max {
        return shown;
    }
    let mut out: String = shown.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The ASCII form of a text for people: each mark becomes its ASCII form (`Mark`), and every other character outside
/// ASCII a visible escape, but for the few signs that a sentence uses. Applied to the whole text when the terminal
/// wants ASCII, so no renderer has an ASCII path of its own.
pub(crate) fn ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        match sign(c) {
            Some(word) => out.push_str(word),
            None => {
                let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
            }
        }
    }
    out
}

/// The ASCII form of a mark or of a sign that a sentence uses.
fn sign(c: char) -> Option<&'static str> {
    Mark::ascii(c).or(match c {
        '–' => Some("-"),
        '←' => Some("<-"),
        '×' => Some("x"),
        '≥' => Some(">="),
        '≤' => Some("<="),
        _ => None,
    })
}

/// The columns of `c` on a terminal. A mark or a sign has those of its ASCII form, the widest that a terminal shows for
/// it; a character of a wide script and a wide picture have two, any other one.
pub(crate) fn columns(c: char) -> usize {
    sign(c).map_or(1 + usize::from(wide(c)), str::len)
}

/// A character that a terminal shows in two columns: the wide blocks of Unicode UAX #11, and its wide signs of U+2300
/// to U+2BFF.
pub(crate) fn wide(c: char) -> bool {
    matches!(
        u32::from(c),
        0x1100..=0x115f
            | 0x231a..=0x231b
            | 0x2329..=0x232a
            | 0x23e9..=0x23ec
            | 0x23f0
            | 0x23f3
            | 0x25fd..=0x25fe
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267f
            | 0x2693
            | 0x26a1
            | 0x26aa..=0x26ab
            | 0x26bd..=0x26be
            | 0x26c4..=0x26c5
            | 0x26ce
            | 0x26d4
            | 0x26ea
            | 0x26f2..=0x26f3
            | 0x26f5
            | 0x26fa
            | 0x26fd
            | 0x2705
            | 0x270a..=0x270b
            | 0x2728
            | 0x274c
            | 0x274e
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27b0
            | 0x27bf
            | 0x2b1b..=0x2b1c
            | 0x2b50
            | 0x2b55
            | 0x2e80..=0xa4cf
            | 0xa960..=0xa97f
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe30..=0xfe6f
            | 0xff01..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f300..=0x1faff
            | 0x20000..=0x3fffd
    )
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{LINE_CHARS, ascii, inert, inert_cut, wide};

    /// The code points that docs/spec/security.md#output lists, each of which must come out as a visible escape.
    fn listed() -> Vec<char> {
        ('\u{200b}'..='\u{200f}')
            .chain('\u{202a}'..='\u{202e}')
            .chain('\u{2066}'..='\u{2069}')
            .collect()
    }

    /// A control byte of a terminal: C0, DEL or C1.
    fn control(c: char) -> bool {
        matches!(u32::from(c), 0..=0x1f | 0x7f..=0x9f)
    }

    // Property: a fixture with every listed bidirectional and invisible control, every C0 and C1 byte, and the ESC
    // sequences of a colour, a cursor move, a screen clear, an OSC title and an OSC 8 link gives text with no control
    // byte, in which each listed code point is its visible escape and the printable text stays. Source of truth: the
    // lists of docs/spec/security.md#output and the C0 and C1 ranges of ECMA-48.
    #[test]
    fn fixture_has_no_control_byte() {
        let mut fixture: String = listed().into_iter().collect();
        fixture.extend((0u32..0x20).chain(0x7f..0xa0).filter_map(char::from_u32));
        fixture.push_str("\x1b[31mred\x1b[0m \x1b[2J\x1b[H \x1b]0;title\x07 \x1b]8;;https://x.example\x1b\\link\x1b]8;;\x1b\\ \u{9b}31m");
        fixture.push_str("attic \u{202e}evil.exe\u{202c} ok");
        let out = inert(&fixture);
        assert!(!out.chars().any(control), "{out:?}");
        for c in listed() {
            let escape = format!("\\u{{{:04x}}}", u32::from(c));
            assert!(out.contains(&escape), "{escape} missing in {out:?}");
            assert!(!out.contains(c), "{c:?} left in {out:?}");
        }
        assert!(out.contains("\\u{001b}[31mred\\u{001b}[0m"), "{out}");
        assert!(out.contains("attic \\u{202e}evil.exe\\u{202c} ok"), "{out}");
        // A line is one line: no line feed, carriage return, line or paragraph separator stays.
        assert_eq!(inert("a\nb\rc\u{2028}d\u{2029}e").lines().count(), 1);
    }

    // Property: a long text is cut to the limit and says so with `…`; a short one stays whole. Source of truth:
    // the count of characters, and the `…` symbol of docs/spec/cli.md#output.
    #[test]
    fn long_text_is_cut() {
        let long = "x".repeat(10 * LINE_CHARS);
        let cut = inert_cut(&long, LINE_CHARS);
        assert_eq!(cut.chars().count(), LINE_CHARS);
        assert!(cut.ends_with('…'));
        assert_eq!(inert_cut("short", LINE_CHARS), "short");
        // The escapes count: a line of controls is cut too.
        let controls = "\u{1b}".repeat(LINE_CHARS);
        assert_eq!(inert_cut(&controls, LINE_CHARS).chars().count(), LINE_CHARS);
    }

    // Property: the ASCII form holds only ASCII bytes, the marks take the forms of docs/spec/cli.md#first-screen, and
    // other characters their escapes. Source of truth: the list of marks of docs/spec/cli.md#first-screen.
    #[test]
    fn ascii_words() {
        assert_eq!(
            ascii("✓ 10 ok · 0 warnings → … — █▁ ✗ ≥ 2"),
            "+ 10 ok | 0 warnings -> ... - #. x >= 2"
        );
        assert_eq!(ascii("日本"), "\\u{65e5}\\u{672c}");
    }

    // Property: a character of a wide script and a wide picture have two columns, a letter and a sign of one column
    // beside them one. Source of truth: `East_Asian_Width` (W, F) of each character in the Unicode character database.
    #[test]
    fn wide_characters() {
        assert!("日本한ア⌚⏰♈⚡☕⛔✨❌➕⭐🚀".chars().all(wide));
        assert!(!"aéЖאع☀☎⚠⚢✂❤➡⬝".chars().any(wide));
    }

    /// A string that a hostile relay or author writes: colour, cursor and screen sequences, an OSC title and link, a
    /// C1 CSI, bidirectional overrides, a zero-width space, a line feed, a tab, and a line far longer than a terminal.
    fn hostile() -> String {
        format!(
            "\u{1b}[31m\u{1b}[2J\u{1b}]0;owned\u{7}\u{1b}]8;;https://x.example\u{1b}\\a\u{9b}1m\u{202e}gpj.exe\u{2066}\u{200b}\n\tx{}",
            "y".repeat(5000)
        )
    }

    /// One copy of `doc` for each string in it, with that string hostile; a copy that is no longer a document (the
    /// string was a word of a closed list, or a hex key) is left out: the parser refuses it before any render.
    fn hostile_copies<T: serde::de::DeserializeOwned>(doc: &serde_json::Value) -> Vec<(String, T)> {
        let mut paths = Vec::new();
        strings(doc, String::new(), &mut paths);
        paths
            .into_iter()
            .filter_map(|p| {
                let mut copy = doc.clone();
                *copy.pointer_mut(&p).unwrap() = serde_json::Value::String(hostile());
                serde_json::from_value(copy).ok().map(|d| (p, d))
            })
            .collect()
    }

    fn strings(v: &serde_json::Value, at: String, out: &mut Vec<String>) {
        match v {
            serde_json::Value::String(_) => out.push(at),
            serde_json::Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    strings(x, format!("{at}/{i}"), out);
                }
            }
            serde_json::Value::Object(o) => {
                for (k, x) in o {
                    strings(
                        x,
                        format!("{at}/{}", k.replace('~', "~0").replace('/', "~1")),
                        out,
                    );
                }
            }
            _ => {}
        }
    }

    // Property: a hostile string in any string field of any v0.3 read document leaves the text with no control byte
    // but the line feeds and the tabs of the form, no listed code point, the same count of lines and tabs as the
    // document with its own strings, and, but in `-q`, no line on a terminal longer than 1,000 characters: the one line
    // of the cursor of the next page is whole, because a part of a cursor is none. Source of truth: the lists of
    // docs/spec/security.md#output and ECMA-48, docs/spec/cli.md#first-screen (rule 4: a cursor is never broken), and
    // the text of the document with its own strings.
    #[test]
    fn hostile_documents_render_inert() {
        use bigbrotr_core::doc::{
            ChecksDoc, EventDoc, EventRelaysDoc, RelayDoc, RelaysDoc, SessionsDoc, StatusDoc,
        };
        use bigbrotr_store::ops::backup::list::ListDoc;
        use serde_json::Value;

        use crate::cli::Style;
        use crate::render::examples::{
            backup_list, backups, checks, cli_status, event_relays, every_relay, golden, relays,
            sessions,
        };
        use crate::render::status::tests as screens;
        use crate::render::{event, relay, status};
        use crate::status::RelayDoc as StatusRelayDoc;
        use crate::status::backup::BackupDoc;
        use crate::status::parts::{CollectDoc, DiskDoc, HistoryDoc};
        use crate::status::relays::RelaysDoc as OutOfLive;

        fn json(doc: impl serde::Serialize) -> Value {
            serde_json::to_value(doc).unwrap()
        }

        let styles = [true, false].map(|tty| Style {
            tty,
            color: false,
            quiet: false,
            width: 80,
        });
        let quiet = styles.map(|s| Style { quiet: true, ..s });
        // A relay of each word, with each kind of proof and an alias URL.
        let of_event = every_relay("wss://www.nos.lol");
        let page: EventRelaysDoc = serde_json::from_value(of_event.clone()).unwrap();
        let event_doc: EventDoc = golden("event");
        type Render = Box<dyn Fn(&Style) -> String>;
        let mut renders: Vec<(String, Render)> = Vec::new();
        macro_rules! each {
            ($name:literal, $doc:expr, $ty:ty, $render:expr) => {
                let render = std::rc::Rc::new($render);
                let doc: Value = $doc;
                let plain: $ty = serde_json::from_value(doc.clone()).unwrap();
                let r = render.clone();
                renders.push((
                    format!("{} (own strings)", $name),
                    Box::new(move |st: &Style| r(&plain, st)),
                ));
                for (path, copy) in hostile_copies::<$ty>(&doc) {
                    let r = render.clone();
                    renders.push((
                        format!("{}{path}", $name),
                        Box::new(move |st: &Style| r(&copy, st)),
                    ));
                }
            };
        }
        // With two more jobs: the text leaves out a job whose name it does not know, and names the next two as before.
        let planned = |mut doc: Value| {
            let next = doc["roles"]["maintain"]["next"].as_array_mut().unwrap();
            for job in ["compaction", "scrub"] {
                next.push(serde_json::json!({ "job": job, "at_ms": next[0]["at_ms"] }));
            }
            doc
        };
        each!(
            "status",
            planned(golden("status")),
            StatusDoc,
            status::status
        );
        each!(
            "status of cli.md",
            planned(cli_status()),
            StatusDoc,
            status::status
        );
        each!(
            "status collect",
            json(screens::stages()),
            CollectDoc,
            status::collect
        );
        each!(
            "status history",
            json(screens::slow_history()),
            HistoryDoc,
            status::history
        );
        each!(
            "status disk",
            json(screens::full_disk()),
            DiskDoc,
            status::disk
        );
        let mut far = screens::one_relay();
        far.last_error = Some("closed".to_owned());
        far.invalid = Some(serde_json::json!({ "id": "2" }));
        each!("status relay", json(far), StatusRelayDoc, status::relay);
        each!(
            "status relays",
            json(screens::out_of_live()),
            OutOfLive,
            status::relays_part
        );
        let mut backup = json(screens::failed_backup());
        backup["failures"] = 1.into();
        backup["failed"] = serde_json::json!([{"table": "events", "partition": "202705", "at_ms": 1,
            "backup": "2027-05-11T0140Z", "detail": "3 rows of 10"}]);
        each!("status backup", backup, BackupDoc, status::backup_part);
        // The optional strings that the examples leave null or empty, filled: a delivery error, a warning, an
        // alert of a relay, a failed check with its reason, and the answer of each kind of refusal.
        let mut filled: Value = planned(golden("status"));
        filled["notify"]["last_error"] = "connection refused".into();
        filled["warnings"] = golden::<Value>("status")["alerts"].clone();
        each!("status filled", filled, StatusDoc, status::status);
        for (name, words) in [
            ("relay paused", "paused"),
            ("relay blocked", "bot_protection"),
        ] {
            let mut relay: Value = golden("relay");
            relay["alerts"] =
                serde_json::json!([{"name": "CertExpiry", "since_ms": 1, "value": "in 9 days"}]);
            relay["latest"]["open"]["status"] = "fail".into();
            relay["latest"]["open"]["reason"] = "timeout".into();
            relay["latest"]["open"]["reason_text"] = "no TCP connect in 10 s".into();
            relay["refused"] = serde_json::json!({"last": "7d", "count": 3, "last_ms": 1, "paused_until_ms": 2,
                "since_ms": 1, "words": words, "answer": {"http_status": 429, "retry_after": "600",
                "server": "nginx", "cf_mitigated": "challenge", "via": "1.1 proxy"}});
            let render = relay::relay;
            let plain: RelayDoc = serde_json::from_value(relay.clone()).unwrap();
            renders.push((
                format!("{name} (own strings)"),
                Box::new(move |st: &Style| render(&plain, st)),
            ));
            for (path, copy) in hostile_copies::<RelayDoc>(&relay) {
                renders.push((
                    format!("{name}{path}"),
                    Box::new(move |st: &Style| render(&copy, st)),
                ));
            }
        }
        each!("relays", golden("relays"), RelaysDoc, relays);
        each!("relay", golden("relay"), RelayDoc, relay::relay);
        each!("sessions", golden("sessions"), SessionsDoc, sessions);
        each!("checks", golden("checks"), ChecksDoc, checks);
        let mut tagged = backup_list();
        tagged["items"][0]["tag"] = "before-0.5.0".into();
        each!("backups", tagged, ListDoc, backups);
        each!(
            "event",
            golden("event"),
            EventDoc,
            move |d: &EventDoc, st: &Style| event::event(d, &page, st)
        );
        each!(
            "event table",
            of_event.clone(),
            EventRelaysDoc,
            move |d: &EventRelaysDoc, st: &Style| event::event(&event_doc, d, st)
        );
        each!("event_relays", of_event, EventRelaysDoc, event_relays);
        // The strings of strangers, each at least once: content and tags, a relay URL and its reasons, an alert.
        let names: Vec<&str> = renders.iter().map(|(n, _)| n.as_str()).collect();
        for field in [
            "event/event/content",
            "event/event/tags/0/1",
            "event table/items/0/relay",
            "event_relays/items/0/relay",
            "event_relays/items/3/sightings/1/alias",
            "relays/items/0/url",
            "relay/state_reason",
            "relay/latest/nip11/software",
            "checks/items/1/reason_text",
            "status/alerts/0/value",
            "status/verdict/fix/0",
            "status collect/stages/derived/tables/0",
            "status history/most_parts/partition",
            "status disk/months/oldest/0/month",
            "status relay/last_error",
            "status relay/url",
            "status relays/paused/0/reasons/0",
            "status relays/backoff/0/reason",
            "status backup/failed/0/detail",
            "status backup/run/error",
            "status backup/fix/0",
            "status filled/notify/last_error",
            "status filled/warnings/0/value",
            "status filled/roles/maintain/next/0/job",
            "relay paused/alerts/0/value",
            "relay paused/latest/open/reason_text",
            "relay paused/refused/answer/retry_after",
            "relay blocked/refused/answer/cf_mitigated",
        ] {
            assert!(names.contains(&field), "{field} not among {names:?}");
        }
        // A long value goes on in its own column, 9 or more, so on a terminal the lines that start before it count; the
        // proof under a row of `--relays` goes on in column 2, where no row starts.
        let shape = |doc: &str, tty: bool, text: &str| {
            let column = " ".repeat(if doc == "event_relays" { 2 } else { 9 });
            let own = |l: &&str| !tty || !l.starts_with(&column);
            (text.lines().filter(own).count(), text.matches('\t').count())
        };
        let mut own = std::collections::BTreeMap::new();
        for (name, render) in &renders {
            for style in styles.iter().chain(&quiet) {
                let text = render(style);
                let doc = name
                    .split_once('/')
                    .map_or(name.trim_end_matches(" (own strings)"), |(d, _)| d);
                let key = (doc.to_owned(), style.tty, style.quiet);
                if name.ends_with("(own strings)") {
                    own.insert(key, shape(doc, style.tty, &text));
                    continue;
                }
                assert!(
                    !text.chars().any(|c| control(c) && c != '\n' && c != '\t'),
                    "{name}: {text:?}"
                );
                assert!(!text.chars().any(|c| listed().contains(&c)), "{name}");
                assert_eq!(
                    Some(&shape(doc, style.tty, &text)),
                    own.get(&key),
                    "{name} tty={} quiet={}: {text}",
                    style.tty,
                    style.quiet
                );
                if style.tty {
                    assert!(!text.contains('\t'), "{name}: {text:?}");
                }
                // `-q` is for scripts: it keeps each value whole (a relay URL is at most 2,048 characters).
                if style.tty && !style.quiet {
                    let long = text.lines().filter(|l| l.chars().count() > 1000);
                    let long: Vec<&str> = long.collect();
                    let of_cursor = name.ends_with("/next");
                    assert!(
                        long.iter()
                            .all(|l| of_cursor && l.starts_with("next: --cursor "))
                            && long.len() <= 1,
                        "{name}: {text}"
                    );
                }
            }
        }
    }

    /// `text` with each escape `\u{<hex>}` taken out.
    fn without_escapes(text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(i) = rest.find("\\u{") {
            out.push_str(&rest[..i]);
            let after = &rest[i + 3..];
            match after.find('}') {
                Some(j) if j > 0 && after[..j].chars().all(|c| c.is_ascii_hexdigit()) => {
                    rest = &after[j + 1..];
                }
                _ => {
                    out.push_str("\\u{");
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }

    proptest! {
        // Property: for any string with listed code points, ESC and CSI bytes mixed in, `inert` leaves no control
        // byte and no listed code point, keeps every other character in its order, and the ASCII form of the result
        // is ASCII. Source of truth: the ranges of docs/spec/security.md#output and ECMA-48, checked against the
        // input.
        #[test]
        fn random_strings_are_inert(s in any::<String>(), picks in proptest::collection::vec(0usize..14, 0..20)) {
            let list = listed();
            let mut text = s;
            for p in picks {
                text.push(list[p % list.len()]);
                text.push('\u{1b}');
                text.push('\u{9b}');
            }
            let out = inert(&text);
            prop_assert!(!out.chars().any(control));
            prop_assert!(!out.chars().any(|c| list.contains(&c)));
            let kept: String = text.chars().filter(|c| !super::hidden(*c)).collect();
            prop_assert_eq!(without_escapes(&out), without_escapes(&kept));
            prop_assert!(ascii(&out).is_ascii());
        }
    }
}
