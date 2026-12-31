//! `bigbrotr event` (docs/spec/cli.md#event): the event, where it was seen and where its absence is proven, from
//! `bigbrotr.event/1` and the first page of its `bigbrotr.event_relays/1`; `--relays` from the page that it asks
//! for. The content, the tags and every relay URL are stranger text: each passes `inert`, cut to a line.

use std::fmt::Write;
use std::num::NonZeroU64;

use bigbrotr_core::doc::{
    EventDoc, EventPresence, EventRelay, EventRelaysDoc, Missing, MissingWord, Presence,
    PresenceWord, Proof, Provenance, RelaySighting, RemovalCause, Verified,
};
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::time::{AFTER_9999, created, created_day};
use bigbrotr_core::{Access, Kind, Method, PubKey};
use bigbrotr_store::lookup::EventRelayFilter;

use super::facts::why;
use super::form::{
    Columns, DASH, DOT, Listing, count, counted, day, first_items, milli, minute, second, secs_ms,
    span, table, thousands, word,
};
use super::inert::{LINE_CHARS, inert, inert_cut, inert_field, inert_line};
use super::mark::Mark;
use super::screen::{Screen, WIDTH, words};
use crate::cli::Style;
use crate::site::here;

/// The column of the text of the event block, and of what `absent` and `unknown` mean.
const LABEL: usize = 9;
const LEGEND: usize = 10;

/// The four words of presence, each with its mark: the relay served the bytes, it only listed the id, a proof says that
/// it does not hold the event, nothing tells.
const SERVED: (Mark, &str) = (Mark::Full, "served");
const ANNOUNCED: (Mark, &str) = (Mark::Half, "announced");
const ABSENT: (Mark, &str) = (Mark::Ring, "absent");
const UNKNOWN: (Mark, &str) = (Mark::Dotted, "unknown");

const NOT_RECORDED: &str = "provenance not recorded in this period";

fn marked(word: PresenceWord) -> (Mark, &'static str) {
    match word {
        PresenceWord::Served => SERVED,
        PresenceWord::Announced => ANNOUNCED,
        PresenceWord::Absent => ABSENT,
        PresenceWord::Unknown => UNKNOWN,
    }
}

/// What cites the event, or why that is not known. `None`: a document of before these counts.
fn cited(doc: &EventDoc, style: &Style) -> Option<Vec<String>> {
    let Some(r) = doc.references else {
        return why(&doc.missing, "references").map(|word| vec![word.label().to_owned()]);
    };
    Some(vec![
        counted(style, r.cited_by_notes, "note", "notes"),
        counted(style, r.reactions, "reaction", "reactions"),
        counted(style, r.reposts, "repost", "reposts"),
        counted(style, r.zaps, "zap receipt", "zap receipts"),
    ])
}

/// The text of `event`: the event block, the write relays and the presence lines, the relays that served or announced
/// it, then what `absent` and `unknown` mean.
pub(crate) fn event(doc: &EventDoc, relays: &[EventRelay], style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let e = &doc.event;
    let head = [
        format!("kind {}", e.kind),
        match created(e.created_at) {
            after if after == AFTER_9999 => format!("created {after}"),
            at => format!("created {at} UTC"),
        },
        format!("level {}", word(&doc.level)),
    ];
    s.line(&head.join(if style.tty { DOT } else { "\t" }));
    s.row("id", &[vec![inert_line(&e.id)]]);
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
        s.row("address", &[vec![address], vec![version]]);
    }
    s.row("verified", &verified(&doc.verified, style));
    s.row("author", &[vec![npub(&e.pubkey)]]);
    let not_stored = || vec![format!("{DASH} (not stored at level {})", word(&doc.level))];
    let text = e.content.as_deref().map(|text| vec![content(text, style)]);
    s.row("content", &[text.unwrap_or_else(not_stored)]);
    let list = e.tags.as_deref().map(|t| tags(t, style));
    s.row("tags", &[list.unwrap_or_else(not_stored)]);
    for (i, sentence) in doc.asked().iter().enumerate() {
        let sentence = inert_line(sentence);
        s.whole(if i == 0 || !style.tty { "marks" } else { "" }, &sentence);
    }
    if let Some(cited) = cited(doc, style) {
        s.row("cited by", &[cited]);
    }
    s.gap();
    let Some(presence) = &doc.presence else {
        s.line(&match doc.provenance {
            Provenance::Off => NOT_RECORDED.to_owned(),
            Provenance::All => format!("provenance {}", MissingWord::NotScanned.label()),
        });
        return s.end();
    };
    match &doc.write_relays {
        Some(w) => {
            let on = format!(
                "on {} of the author's {} write relays",
                count(style, w.served + w.announced),
                count(style, w.declared)
            );
            // a relay that says nothing of the event is not one without it
            let unknown = (w.unknown > 0).then(|| format!("{} unknown", count(style, w.unknown)));
            s.name(&on, unknown.as_slice());
            let list = format!(
                "their kind 10002 {} of {}, the list at created_at",
                short(&w.relay_list),
                created_day(w.list_created_at)
            );
            s.line(&if style.tty { format!("  {list}") } else { list });
        }
        None => s.line("no kind 10002 of the author stored here held at created_at"),
    }
    let mut s = s.end();
    s.push_str(&presence_lines(style, presence, &doc.missing));
    let row = |item: &EventRelay, seen: &RelaySighting| {
        vec![
            inert_field(style, &item.relay),
            with_mark(marked(item.presence), style),
            how(seen),
            milli(seen.first_seen_ms),
            seen.delay_ms.map_or_else(|| DASH.to_owned(), delay),
        ]
    };
    let rows: Vec<Vec<String>> = relays
        .iter()
        .flat_map(|item| item.sightings.iter().map(move |seen| row(item, seen)))
        .collect();
    if !rows.is_empty() {
        let columns = Columns {
            header: &[
                "relay",
                "presence",
                "method",
                "first seen (UTC)",
                "after created_at",
            ],
            from: &[(4, 96)],
            cut: Some(0),
            ..Columns::default()
        };
        table(&mut s, style, "  ", &columns, &rows);
    }
    if style.tty {
        s.push_str(&legend(style, &presence.counts, e.created_at));
    }
    s
}

/// `✓ id and signature · checked at admission`: one line, or one for each of the two when only one of them is good.
fn verified(v: &Verified, style: &Style) -> Vec<Vec<String>> {
    let line = |good: bool, what: &str| {
        let mark = if good { style.ok() } else { style.fail() };
        vec![format!("{mark} {what}")]
    };
    let mut lines = if v.id == v.sig {
        vec![line(v.id, "id and signature")]
    } else {
        vec![line(v.id, "id"), line(v.sig, "signature")]
    };
    if let Some(last) = lines.last_mut() {
        last.push(format!("checked at {}", word(&v.at)));
    }
    lines
}

/// In the place of `of 0 relays`: collect had read no relay, and the import that brought the event names none.
fn uncounted(at_ms: i64) -> String {
    format!(
        "{}: this installation had read no relay at {} UTC, and no import names one that had it",
        MissingWord::NotCollected.label(),
        second(at_ms)
    )
}

/// `of 100 relays, at … UTC`, then a line for each word of presence with its count; `unknown` has the reasons
/// that hold a relay.
fn presence_lines(style: &Style, presence: &EventPresence, missing: &Missing) -> String {
    let (at_ms, p) = (presence.at_ms, &presence.counts);
    let n = |v: u64| count(style, v);
    let mut s = Screen::new(style, 2);
    if p.relays == 0 {
        let said = format!("which relays had it: {}", uncounted(at_ms));
        for line in if style.tty {
            words(&said, WIDTH)
        } else {
            vec![said]
        } {
            s.line(&line);
        }
        return s.end();
    }
    s.line(&format!(
        "of {}, at {} UTC",
        counted(style, p.relays, "relay", "relays"),
        second(at_ms)
    ));
    let reasons = reasons(p, style);
    let of = &p.gone_by_cause;
    let deletions =
        || why(missing, "presence.gone_by_cause.deleted").map_or(DASH, MissingWord::label);
    let causes: Vec<String> = [
        (RemovalCause::Retention, Some(of.retention)),
        (RemovalCause::Superseded, Some(of.superseded)),
        (RemovalCause::Deleted, of.deleted),
        (RemovalCause::Expired, Some(of.expired)),
        (RemovalCause::Unexplained, Some(of.unexplained)),
    ]
    .iter()
    .filter(|(_, v)| *v != Some(0))
    .map(|(cause, v)| {
        let v = v.map_or_else(|| deletions().to_owned(), n);
        format!("{} {v}", word(cause))
    })
    .collect();
    let gone = match &causes[..] {
        [] => "gone 0".to_owned(),
        causes => format!("gone {}: {}", n(p.gone), causes.join(", ")),
    };
    let last_check = vec!["at the last check".to_owned(), gone];
    for ((mark, word), relays, facts) in [
        (SERVED, p.served, Vec::new()),
        (ANNOUNCED, p.announced, Vec::new()),
        (ABSENT, p.absent, last_check),
        (UNKNOWN, p.unknown, reasons),
    ] {
        let mut group = vec![n(relays)];
        if relays > 0 {
            group.extend(facts);
        }
        if style.tty {
            s.state("", mark, word, &[group]);
        } else {
            s.row(word, &[group]);
        }
    }
    s.end()
}

/// The reasons of `unknown` that hold a relay, each with its count.
fn reasons(p: &Presence, style: &Style) -> Vec<String> {
    let r = &p.unknown_by_reason;
    let reasons = [
        ("not asked", r.not_asked),
        ("refused", r.refused),
        ("not provable", r.not_provable),
        ("restricted kind", r.restricted_kind),
        ("removed", r.removed),
    ];
    let held = reasons.iter().filter(|(_, v)| *v > 0);
    held.map(|(name, v)| format!("{name} {}", count(style, *v)))
        .collect()
}

/// `served 3, announced 1, absent 12, unknown 1 (not asked 1)`, and how to see the relays with a word that was not
/// `asked`. `None` for the question about one relay, and where the installation records no relay.
fn summary(page: &EventRelaysDoc, asked: &EventRelayFilter, style: &Style) -> Option<String> {
    let (Some(p), EventRelayFilter::Words(asked)) = (&page.presence, asked) else {
        return None;
    };
    if p.relays == 0 {
        return Some(uncounted(page.at_ms));
    }
    let words = [
        (PresenceWord::Served, p.served),
        (PresenceWord::Announced, p.announced),
        (PresenceWord::Absent, p.absent),
        (PresenceWord::Unknown, p.unknown),
    ];
    let counts = words.map(|(word, n)| format!("{} {}", marked(word).1, count(style, n)));
    let mut s = counts.join(", ");
    if p.unknown > 0 {
        let _ = write!(s, " ({})", reasons(p, style).join(", "));
    }
    let left = words.iter().filter(|(w, n)| *n > 0 && !asked.contains(w));
    let left: Vec<&str> = left.map(|(word, _)| marked(*word).1).collect();
    if !left.is_empty() {
        let _ = write!(s, "; --presence {} for the others", left.join(","));
    }
    Some(s)
}

/// What `event --relays` says beside a page with no relay.
pub(crate) fn no_relay(page: &EventRelaysDoc, asked: &EventRelayFilter, style: &Style) -> String {
    let said = summary(page, asked, style).map(|s| format!(": {s}"));
    format!("no relay to list{}", said.unwrap_or_default())
}

/// The word of a presence, with its mark on a terminal.
fn with_mark((mark, word): (Mark, &str), style: &Style) -> String {
    if style.tty {
        format!("{} {word}", mark.show(style))
    } else {
        word.to_owned()
    }
}

/// What `absent` and `unknown` mean, for the words and the reasons that hold a relay.
fn legend(style: &Style, p: &Presence, created_at: u64) -> String {
    let mut s = Screen::new(style, LEGEND);
    if p.absent > 0 {
        let covered = super::form::clock(secs_ms(created_at));
        s.row(
            "absent",
            &[
                vec![format!(
                    "an ok history session covered {covered} without it, or a later audit found it gone; each as of \
                     its session's start"
                )],
                vec!["--relays --presence absent lists them with proofs and dates".to_owned()],
            ],
        );
    }
    let r = &p.unknown_by_reason;
    let restricted = format!(
        "restricted kind: relays serve this kind only to a party, so absence is never claimed: {}",
        here("presence")
    );
    let reasons: Vec<Vec<String>> = [
        (r.not_asked, "not asked: no ok session covers that time yet"),
        (r.refused, "refused: the relay refused that window"),
        (
            r.not_provable,
            "not provable: a session exists but cannot prove absence",
        ),
        (r.restricted_kind, restricted.as_str()),
        (r.removed, "removed: the window was removed (prune, keep)"),
    ]
    .iter()
    .filter(|(relays, _)| *relays > 0)
    .map(|(_, text)| vec![(*text).to_owned()])
    .collect();
    if !reasons.is_empty() {
        s.row("unknown", &reasons);
    }
    s.end()
}

/// `event --relays`: each relay of the page with its word and the time that its absence holds from, and what proves the
/// word under it.
pub(crate) fn relays(
    page: &EventRelaysDoc,
    asked: &EventRelayFilter,
    style: &Style,
    listing: &mut Listing,
) -> String {
    let mut s = String::new();
    if page.provenance == Provenance::Off {
        let _ = writeln!(s, "{NOT_RECORDED}");
        return s;
    }
    if style.tty && listing.first() {
        for line in summary(page, asked, style)
            .iter()
            .flat_map(|s| words(s, WIDTH))
        {
            let _ = writeln!(s, "{line}");
        }
    }
    let row = |item: &EventRelay| {
        vec![
            inert_field(style, &item.relay),
            with_mark(marked(item.presence), style),
            item.absent_as_of_ms.map_or_else(|| DASH.to_owned(), minute),
            proof(item, style),
        ]
    };
    let rows: Vec<Vec<String>> = page.items.iter().map(row).collect();
    let columns = Columns {
        header: &["RELAY", "PRESENCE", "AS OF (UTC)"],
        cut: Some(0),
        ..Columns::default()
    };
    listing.rows(&mut s, style, &columns, &rows);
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
            let cause = t
                .cause
                .map_or_else(String::new, |c| format!(" ({})", word(&c)));
            removed(t.at_ms, format!("gone in session {}{cause}", t.session))
        }
        (Some(Proof::Retention(r)), _) => removed(
            r.at_ms,
            format!(
                "below the {}horizon {} of session {} ({})",
                r.kind.map_or_else(String::new, |k| format!("kind {k} ")),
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
                    alias.map_or_else(String::new, |a| format!(" by {}", inert_field(style, a)));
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

/// "after created_at": `< 2 s` under 2 s, because `created_at` has whole seconds and client clocks differ by seconds
/// (docs/spec/cli.md#event); else `+4.1 s`, `+2 h`.
fn delay(ms: i64) -> String {
    match u64::try_from(ms) {
        Ok(ms) if ms < 2_000 => "< 2 s".to_owned(),
        Ok(ms) => format!("+{}", span(ms)),
        Err(_) => format!("-{}", span(ms.unsigned_abs())),
    }
}

/// The first line of the content on a terminal, cut at `LINE_CHARS`; ` …` when more follows. A pipe has all of it.
pub(super) fn content(text: &str, style: &Style) -> String {
    if !style.tty {
        return inert(text);
    }
    let first = text.split(['\n', '\r']).next().unwrap_or("");
    let shown = inert_cut(first, LINE_CHARS);
    if !text[first.len()..].trim().is_empty() && !shown.ends_with('…') {
        format!("{shown} …")
    } else {
        shown
    }
}

/// `2 tags: t attic, client nostrudel`: each tag as its values with spaces, the first three on a terminal; in a pipe
/// each tag a field of its own, so a tab inside a tag is an escape and never a separator; `none` with no tag.
fn tags(list: &[Vec<String>], style: &Style) -> Vec<String> {
    if list.is_empty() {
        return vec!["none".to_owned()];
    }
    let joined: Vec<String> = list.iter().map(|t| t.join(" ")).collect();
    if style.tty {
        let items: Vec<&str> = joined.iter().map(String::as_str).collect();
        vec![first_items("tag", &items)]
    } else {
        joined.iter().map(|t| inert(t)).collect()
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
pub(super) fn short(id: &str) -> String {
    inert_line(&nip19::short(id))
}

/// The author as `npub1…`; the stored hex when it is not a key (no stored event has such a key).
pub(super) fn npub(pubkey: &str) -> String {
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
        detail: false,
        cite: false,
        width: 80,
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

    // Property: on a terminal the content shows its first line and says when more follows, a long line is cut, a long list
    // of tags prints its count and its first three, and nothing of it moves the cursor; a pipe has the whole content, on
    // one line. Source of truth: `# Attic log, week 2 …` of docs/spec/cli.md#event, the line limit, and rule 1 of
    // docs/spec/cli.md#first-screen.
    #[test]
    fn content_and_tags_are_one_short_line() {
        assert_eq!(
            content("# Attic log, week 2\n\nMore text.", &TTY),
            "# Attic log, week 2 …"
        );
        assert_eq!(content("one line", &TTY), "one line");
        let long = content(&"\u{1b}]0;x\u{7}".repeat(1000), &TTY);
        assert!(long.chars().count() <= super::LINE_CHARS && long.ends_with('…'));
        assert!(!long.contains('\u{1b}'));
        let pipe = Style { tty: false, ..TTY };
        assert_eq!(content("a\nb", &pipe), "a\\u{000a}b");
        assert_eq!(content(&"x".repeat(5_000), &pipe).len(), 5_000);
        let many: Vec<Vec<String>> = (0..1000)
            .map(|_| vec!["p".to_owned(), "f".repeat(64)])
            .collect();
        let item = format!("p {}…", "f".repeat(57));
        let shown = format!("1,000 tags: {item}, {item}, {item} … 997 more");
        assert_eq!(tags(&many, &TTY), [shown]);
        assert_eq!(tags(&[], &TTY), ["none"]);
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
            ["t attic", "client nostrudel"]
        );
        assert_eq!(
            tags(&[tag(&["t", "a\tb"]), tag(&["client", "x"])], &pipe),
            ["t a\\u{0009}b", "client x"]
        );
    }
}
