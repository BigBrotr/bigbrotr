//! `bigbrotr event` (docs/spec/cli.md#event): the event, where it was seen and where its absence is proven, from
//! `bigbrotr.event/1` and the first page of its `bigbrotr.event_relays/1`; `--relays` from the page that it asks
//! for. The content, the tags and every relay URL are stranger text: each passes `inert`, cut to a line.

use std::fmt::Write;
use std::num::NonZeroU64;

use bigbrotr_core::doc::{
    EventDoc, EventRelay, EventRelaysDoc, Presence, Proof, Provenance, RelaySighting,
};
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{Access, Kind, Method, PubKey};

use super::form::{
    DASH, DOT, Listing, count, day, labelled, milli, minute, second, secs_ms, span, table,
    thousands, word,
};
use super::inert::{LINE_CHARS, inert, inert_cut, inert_line};
use crate::cli::Style;

/// The column of the line labels of the event block.
const LABEL: usize = 9;

/// The text of `event`: the event block, the write relays and the presence line, the relays that served or announced
/// it, then what `absent` and `unknown` mean.
pub(crate) fn event(doc: &EventDoc, page: &EventRelaysDoc, style: &Style) -> String {
    let mut s = String::new();
    let sep = if style.tty { DOT } else { "\t" };
    let e = &doc.event;
    let v = &doc.verified;
    let mark = |good: bool| if good { style.ok() } else { style.fail() };
    let head = [
        format!("kind {}", e.kind),
        format!("created {} UTC", second(secs_ms(e.created_at))),
        format!("level {}", word(&doc.level)),
        format!(
            "id {} signature {} (checked at {})",
            mark(v.id),
            mark(v.sig),
            word(&v.at)
        ),
    ];
    let _ = writeln!(s, "{}", head.join(sep));
    let line = |s: &mut String, label: &str, text: &str| labelled(s, style, LABEL, label, text);
    line(&mut s, "id", &inert_line(&e.id));
    if let Some(address) = address(e.kind, &e.pubkey, e.tags.as_deref()) {
        let stored = doc.versions.map_or(1, NonZeroU64::get);
        let version = match (doc.marks.replaced, stored) {
            (true, _) => "replaced by a newer version".to_owned(),
            (false, 1) => "current version, the only one stored".to_owned(),
            (false, n) => format!(
                "current version of {} (older ones: --json, marks.replaced)",
                thousands(n)
            ),
        };
        line(&mut s, "address", &format!("{address}{sep}{version}"));
    }
    line(&mut s, "author", &npub(&e.pubkey));
    let not_stored = format!("{DASH} (not stored at level {})", word(&doc.level));
    line(
        &mut s,
        "content",
        &e.content.as_deref().map_or(not_stored.clone(), content),
    );
    line(
        &mut s,
        "tags",
        &e.tags.as_deref().map_or(not_stored, |t| tags(t, style)),
    );
    if style.tty {
        let _ = writeln!(s);
    }
    let (Provenance::All, Some(presence)) = (doc.provenance, &doc.presence) else {
        let _ = writeln!(s, "provenance not recorded in this period");
        return s;
    };
    let _ = writeln!(
        s,
        "{}",
        match &doc.write_relays {
            Some(w) => format!(
                "on {} of the author's {} write relays (their kind 10002 {} of {}, the list at created_at)",
                count(style, w.served + w.announced),
                count(style, w.declared),
                short(&w.relay_list),
                day(secs_ms(w.list_created_at))
            ),
            None => "no kind 10002 of the author stored here held at created_at".to_owned(),
        }
    );
    presence_lines(&mut s, style, presence.at_ms, &presence.counts);
    let row = |item: &EventRelay, seen: &RelaySighting| {
        vec![
            relay_cell(style, &item.relay),
            word(&item.presence),
            how(seen),
            milli(seen.first_seen_ms),
            seen.delay_ms.map_or_else(|| DASH.to_owned(), delay),
        ]
    };
    let rows: Vec<Vec<String>> = page
        .items
        .iter()
        .flat_map(|item| item.sightings.iter().map(move |seen| row(item, seen)))
        .collect();
    if !rows.is_empty() {
        let header = [
            "relay",
            "presence",
            "method",
            "first seen (UTC)",
            "after created_at",
        ];
        table(&mut s, style, "  ", &header, &[], &rows);
    }
    if style.tty {
        legend(&mut s, &presence.counts, e.created_at);
    }
    s
}

/// `of 100 collected relays, at … UTC: served on 4 · announced on 1 · absent at the last check on 61 · unknown on
/// 34`, then the reasons of `unknown` that hold a relay.
fn presence_lines(s: &mut String, style: &Style, at_ms: i64, p: &Presence) {
    let n = |v: u64| count(style, v);
    let _ = writeln!(
        s,
        "of {} collected relays, at {} UTC: served on {} · announced on {} · absent at the last check on {} · \
         unknown on {}",
        n(p.relays),
        second(at_ms),
        n(p.served),
        n(p.announced),
        n(p.absent),
        n(p.unknown)
    );
    if p.unknown == 0 {
        return;
    }
    let r = &p.unknown_by_reason;
    let reasons: Vec<String> = [
        ("not asked", r.not_asked),
        ("refused", r.refused),
        ("not provable", r.not_provable),
        ("restricted kind", r.restricted_kind),
        ("removed", r.removed),
    ]
    .iter()
    .filter(|(_, v)| *v > 0)
    .map(|(name, v)| format!("{name} {}", n(*v)))
    .collect();
    let _ = writeln!(s, "  unknown: {}", reasons.join(DOT));
}

/// What `absent` and `unknown` mean, for the words that hold a relay.
fn legend(s: &mut String, p: &Presence, created_at: u64) {
    if p.absent > 0 {
        let _ = writeln!(
            s,
            "absent    an ok history session covered {} without it, or a later audit found it gone · each as of \
             its session's end\n          --relays --presence absent lists them with proofs and dates",
            super::form::clock(secs_ms(created_at))
        );
    }
    if p.unknown > 0 {
        let _ = writeln!(
            s,
            "unknown   not asked: no ok session covers that time yet · refused: the relay refused that window\n          \
             not provable: a session exists but cannot prove absence · removed: the window was removed (prune, \
             keep)\n          restricted kind: relays serve this kind only to a party, so absence is never \
             claimed (collect.md#restricted)"
        );
    }
}

/// `event --relays`: each relay of the page with its word, the time that its absence holds from, and what proves the
/// word.
pub(crate) fn relays(page: &EventRelaysDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if page.provenance == Provenance::Off {
        let _ = writeln!(s, "provenance not recorded in this period");
        return s;
    }
    let row = |item: &EventRelay| {
        vec![
            relay_cell(style, &item.relay),
            word(&item.presence),
            item.absent_as_of_ms.map_or_else(|| DASH.to_owned(), minute),
            proof(item, style),
        ]
    };
    let rows: Vec<Vec<String>> = page.items.iter().map(row).collect();
    let header = ["RELAY", "PRESENCE", "AS OF (UTC)", "PROOF"];
    listing.rows(&mut s, style, &header, &[], &rows);
    listing.next(&mut s, style, page.next.as_ref());
    s
}

/// What proves the word of a relay: the proof of an `absent`, the reason of an `unknown`, else its sightings.
fn proof(item: &EventRelay, style: &Style) -> String {
    let removed = |at_ms: i64, how: String| match served_before(item, at_ms) {
        Some(served) => format!("served {served}, {how}"),
        None => how,
    };
    match (&item.proof, &item.reason) {
        (Some(Proof::Session(p)), _) => format!(
            "session {} {} {} over {} → {}, {}",
            p.id,
            word(&p.method),
            word(&p.access),
            day(secs_ms(p.t_from)),
            day(secs_ms(p.t_to)),
            word(&p.status)
        ),
        (Some(Proof::Transition(t)), _) => {
            let cause = t.cause.map_or_else(String::new, |c| {
                format!(" ({})", word(&c).replace('_', " "))
            });
            removed(t.at_ms, format!("gone in session {}{cause}", t.session))
        }
        (Some(Proof::Retention(r)), _) => removed(
            r.at_ms,
            format!(
                "below the horizon {} of session {} ({})",
                second(secs_ms(r.t_min)),
                r.session,
                word(&r.cause)
            ),
        ),
        (None, Some(reason)) => word(reason).replace('_', " "),
        (None, None) => {
            let seen = |s: &RelaySighting| {
                let alias = s.alias.as_ref();
                let by =
                    alias.map_or_else(String::new, |a| format!(" by {}", relay_cell(style, a)));
                format!("{} {}{by}", how(s), milli(s.first_seen_ms))
            };
            let all: Vec<String> = item.sightings.iter().map(seen).collect();
            all.join(", ")
        }
    }
}

/// The first sighting that brought the event from the relay before the removal of `at_ms`: `live 2026-11-28 …`.
fn served_before(item: &EventRelay, at_ms: i64) -> Option<String> {
    let before = |s: &&RelaySighting| s.method != Method::Neg && s.first_seen_ms <= at_ms;
    let first = item.sightings.iter().find(before)?;
    Some(format!("{} {}", how(first), milli(first.first_seen_ms)))
}

/// How a sighting came: its method, `auth` when the session was logged in, or the import run that brought it.
fn how(seen: &RelaySighting) -> String {
    let method = match seen.import_id {
        Some(id) => format!("imported (import {id})"),
        None => word(&seen.method),
    };
    match seen.access {
        Access::Anon => method,
        Access::Auth => format!("{method} auth"),
    }
}

/// A relay URL of a page: cut to a line on a terminal.
fn relay_cell(style: &Style, relay: &str) -> String {
    if style.tty {
        inert_cut(relay, LINE_CHARS)
    } else {
        inert(relay)
    }
}

/// "after created_at": `< 2 s` under 2 s, because `created_at` has whole seconds and client clocks differ by seconds
/// (docs/spec/cli.md#event); else `+4.1 s`, `+2 h`.
fn delay(ms: i64) -> String {
    match u64::try_from(ms) {
        Ok(ms) if ms < 2_000 => "< 2 s".to_owned(),
        Ok(ms) => format!("+{}", span(ms)),
        Err(_) => format!("-{}", span(ms.unsigned_abs())),
    }
}

/// The first line of the content, cut to a line; ` …` when more follows.
fn content(text: &str) -> String {
    let first = text.split(['\n', '\r']).next().unwrap_or("");
    let shown = inert_cut(first, LINE_CHARS);
    if !text[first.len()..].trim().is_empty() && !shown.ends_with('…') {
        format!("{shown} …")
    } else {
        shown
    }
}

/// `t attic · client nostrudel`: each tag as its values with spaces; on a terminal the line cut to a line, in a pipe
/// each tag a field of its own, so a tab inside a tag is an escape and never a separator; `none` with no tag.
fn tags(list: &[Vec<String>], style: &Style) -> String {
    if list.is_empty() {
        return "none".to_owned();
    }
    let joined: Vec<String> = list.iter().map(|t| t.join(" ")).collect();
    if style.tty {
        inert_cut(&joined.join(DOT), LINE_CHARS)
    } else {
        let each: Vec<String> = joined.iter().map(|t| inert(t)).collect();
        each.join("\t")
    }
}

/// The coordinate of a replaceable or addressable event, `30023:52f22665…39a1:attic-log`; `None` for other kinds.
fn address(kind: u16, pubkey: &str, tags: Option<&[Vec<String>]>) -> Option<String> {
    let d = match Kind(kind).class()? {
        KindClass::Replaceable => "",
        KindClass::Addressable => tags?
            .iter()
            .find(|t| t.first().is_some_and(|n| n == "d"))
            .and_then(|t| t.get(1))
            .map_or("", String::as_str),
        KindClass::Regular | KindClass::Ephemeral => return None,
    };
    Some(format!(
        "{kind}:{}:{}",
        short(pubkey),
        inert_cut(d, LINE_CHARS)
    ))
}

/// A long id in a narrow place: `5c1e88a0…a0b2` (docs/spec/cli.md#output, "Ids").
fn short(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 13 {
        return inert_line(id);
    }
    let head: String = chars[..8].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{}…{}", inert_line(&head), inert_line(&tail))
}

/// The author as `npub1…`; the stored hex when it is not a key (no stored event has such a key).
fn npub(pubkey: &str) -> String {
    match nip19::decode(pubkey) {
        Ok(Input::Hex(id)) => nip19::encode(&Input::Author(PubKey(id.0))),
        _ => inert_line(pubkey),
    }
}

#[cfg(test)]
mod tests {
    use super::{address, content, delay, npub, short, tags};
    use crate::cli::Style;

    const TTY: Style = Style {
        tty: true,
        color: false,
        quiet: false,
    };

    // Property: the author is the npub of the stored key, the bech32 of NIP-19. Source of truth: the npub and the
    // hex of the same author in the two examples of docs/spec/cli.md#event.
    #[test]
    fn author_as_npub() {
        assert_eq!(
            npub("52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1"),
            "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj"
        );
        assert_eq!(npub("\u{1b}[2J"), "\\u{001b}[2J");
    }

    // Property: the coordinate, the shortened ids and the delays read as docs/spec/cli.md#event writes them.
    // Source of truth: `30023:52f22665…39a1:attic-log`, `5c1e88a0…a0b2`, `< 2 s` of docs/spec/cli.md#event.
    #[test]
    fn coordinate_ids_and_delays() {
        let pubkey = "52f22665a60c12d289185d950ee8813609166f6b113d178d6c0fd3901ff239a1";
        let d = vec![vec!["d".to_owned(), "attic-log".to_owned()]];
        assert_eq!(
            address(30023, pubkey, Some(&d)).as_deref(),
            Some("30023:52f22665…39a1:attic-log")
        );
        assert_eq!(
            address(10002, pubkey, Some(&[])).as_deref(),
            Some("10002:52f22665…39a1:")
        );
        assert_eq!(address(1, pubkey, Some(&d)), None);
        assert_eq!(short("5c1e88a0…a0b2"), "5c1e88a0…a0b2");
        assert_eq!(delay(1_104), "< 2 s");
        assert_eq!(delay(4_080), "+4.1 s");
        assert_eq!(delay(7_200_000), "+2 h");
        assert_eq!(delay(-3_000), "-3.0 s");
    }

    // Property: the content shows its first line and says when more follows; a long line or a long list of tags is
    // cut, and nothing of it moves the cursor. Source of truth: `# Attic log, week 2 …` of docs/spec/cli.md#event,
    // and the line limit.
    #[test]
    fn content_and_tags_are_one_short_line() {
        assert_eq!(
            content("# Attic log, week 2\n\nMore text."),
            "# Attic log, week 2 …"
        );
        assert_eq!(content("one line"), "one line");
        let long = content(&"\u{1b}]0;x\u{7}".repeat(1000));
        assert!(long.chars().count() <= super::LINE_CHARS && long.ends_with('…'));
        assert!(!long.contains('\u{1b}'));
        let many: Vec<Vec<String>> = (0..1000)
            .map(|_| vec!["p".to_owned(), "f".repeat(64)])
            .collect();
        let line = tags(&many, &TTY);
        assert_eq!(line.chars().count(), super::LINE_CHARS);
        assert_eq!(tags(&[], &TTY), "none");
    }

    // Property: in a pipe each tag is one field: the separator is a tab, and a tab inside a tag value is its escape,
    // so the two never give the same bytes. Source of truth: the row "Pipe or file" of docs/spec/cli.md#output
    // (tab-separated) and the escapes of docs/spec/security.md#output.
    #[test]
    fn tags_in_a_pipe_are_fields() {
        let pipe = Style { tty: false, ..TTY };
        let tag = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            tags(
                &[tag(&["t", "attic"]), tag(&["client", "nostrudel"])],
                &pipe
            ),
            "t attic\tclient nostrudel"
        );
        assert_eq!(
            tags(&[tag(&["t", "a\tb"]), tag(&["client", "x"])], &pipe),
            "t a\\u{0009}b\tclient x"
        );
    }
}
