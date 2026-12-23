//! `bigbrotr event` (docs/spec/cli.md#event): the event, where it was seen and where its absence is proven, from
//! `bigbrotr.event/1` and the first page of its `bigbrotr.sightings/1`; `--absence` from the page of the absent
//! relays. The content, the tags and every relay URL are stranger text: each passes `inert`, cut to a line.

use std::fmt::Write;

use bigbrotr_core::doc::{
    EventDoc, Presence, Proof, Provenance, SeenWord, Sighting, SightingsDoc, Transition, Verified,
};
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{Kind, PubKey};

use super::form::{
    Columns, DASH, DOT, Listing, count, day, first_items, milli, minute, second, secs_ms, span,
    table, word,
};
use super::inert::{LINE_CHARS, inert, inert_cut, inert_line};
use super::mark::Mark;
use super::screen::Screen;
use super::status::docs;
use crate::cli::Style;

/// The column of the text of the event block, and of what `absent` and `unknown` mean.
const LABEL: usize = 9;
const LEGEND: usize = 10;

/// The four words of presence, each with its mark: the relay served the bytes, it only listed the id, a proof says that
/// it does not hold the event, nothing tells.
const SERVED: (Mark, &str) = (Mark::Full, "served");
const ANNOUNCED: (Mark, &str) = (Mark::Half, "announced");
const ABSENT: (Mark, &str) = (Mark::Ring, "absent");
const UNKNOWN: (Mark, &str) = (Mark::Dotted, "unknown");

fn seen(word: SeenWord) -> (Mark, &'static str) {
    match word {
        SeenWord::Served => SERVED,
        SeenWord::Announced => ANNOUNCED,
    }
}

/// The text of `event`: the event block, the write relays and the presence lines, the relays that served or announced
/// it, then what `absent` and `unknown` mean.
pub(crate) fn event(doc: &EventDoc, page: &SightingsDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    let e = &doc.event;
    let head = [
        format!("kind {}", e.kind),
        format!("created {} UTC", second(secs_ms(e.created_at))),
        format!("level {}", word(&doc.level)),
    ];
    s.line(&head.join(if style.tty { DOT } else { "\t" }));
    s.row("id", &[vec![inert_line(&e.id)]]);
    if let Some(address) = address(e.kind, &e.pubkey, e.tags.as_deref()) {
        let version = if doc.marks.replaced {
            "replaced by a newer version"
        } else {
            "current version (older ones: --json, marks.replaced)"
        };
        s.row("address", &[vec![address], vec![version.to_owned()]]);
    }
    s.row("verified", &verified(&doc.verified, style));
    s.row("author", &[vec![npub(&e.pubkey)]]);
    let not_stored = || vec![format!("{DASH} (not stored at level {})", word(&doc.level))];
    let text = e.content.as_deref().map(|text| vec![content(text, style)]);
    s.row("content", &[text.unwrap_or_else(not_stored)]);
    let list = e.tags.as_deref().map(|t| tags(t, style));
    s.row("tags", &[list.unwrap_or_else(not_stored)]);
    s.gap();
    let (Provenance::All, Some(presence)) = (doc.provenance, &doc.presence) else {
        s.line("provenance not recorded in this period");
        return s.end();
    };
    match &doc.write_relays {
        Some(w) => {
            s.name(
                &format!(
                    "on {} of the author's {} write relays",
                    count(style, w.served + w.announced),
                    count(style, w.declared)
                ),
                &[],
            );
            let list = format!(
                "their kind 10002 {} of {}, the list at created_at",
                short(&w.relay_list),
                day(secs_ms(w.list_created_at))
            );
            s.line(&if style.tty { format!("  {list}") } else { list });
        }
        None => s.line("no kind 10002 of the author stored here held at created_at"),
    }
    let mut s = s.end();
    s.push_str(&presence_lines(style, presence.at_ms, &presence.counts));
    let rows: Vec<Vec<String>> = page
        .items
        .iter()
        .filter_map(|item| match item {
            Sighting::Seen {
                relay,
                presence: word_seen,
                method,
                first_seen_ms,
                delay_ms,
                ..
            } => Some(vec![
                relay_cell(style, relay),
                with_mark(seen(*word_seen), style),
                word(method),
                milli(*first_seen_ms),
                delay_ms.map_or_else(|| DASH.to_owned(), delay),
            ]),
            _ => None,
        })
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

/// `of 100 collected relays, at … UTC`, then a line for each word of presence with its count; `unknown` has the reasons
/// that hold a relay.
fn presence_lines(style: &Style, at_ms: i64, p: &Presence) -> String {
    let n = |v: u64| count(style, v);
    let mut s = Screen::new(style, 2);
    s.line(&format!(
        "of {} collected relays, at {} UTC",
        n(p.relays),
        second(at_ms)
    ));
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
    let last_check = vec!["at the last check".to_owned()];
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
                     its session's end"
                )],
                vec!["--absence lists them with proofs and dates".to_owned()],
            ],
        );
    }
    let r = &p.unknown_by_reason;
    let restricted = format!(
        "restricted kind: relays serve this kind only to a party, so absence is never claimed: {}",
        docs(env!("CARGO_PKG_VERSION"), "presence")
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

/// `event --absence`: each relay of the page with its word and the time its absence holds from, and its proof under it.
pub(crate) fn absence(page: &SightingsDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if page.provenance == Provenance::Off {
        let _ = writeln!(s, "provenance not recorded in this period");
        return s;
    }
    let rows: Vec<Vec<String>> = page
        .items
        .iter()
        .map(|item| match item {
            Sighting::Absent {
                relay,
                absent_as_of_ms,
                proof,
                ..
            } => vec![
                relay_cell(style, relay),
                with_mark(ABSENT, style),
                minute(*absent_as_of_ms),
                proof_text(proof),
            ],
            Sighting::Unknown { relay, reason, .. } => vec![
                relay_cell(style, relay),
                with_mark(UNKNOWN, style),
                DASH.to_owned(),
                word(reason).replace('_', " "),
            ],
            Sighting::Seen {
                relay,
                presence: word_seen,
                method,
                first_seen_ms,
                ..
            } => vec![
                relay_cell(style, relay),
                with_mark(seen(*word_seen), style),
                DASH.to_owned(),
                format!("{} {}", word(method), milli(*first_seen_ms)),
            ],
        })
        .collect();
    let columns = Columns {
        header: &["RELAY", "PRESENCE", "AS OF (UTC)"],
        cut: Some(0),
        ..Columns::default()
    };
    listing.rows(&mut s, style, &columns, &rows);
    listing.next(&mut s, style, page.next.as_ref());
    s
}

/// The proof of an `absent`: the session that covered the time without the event, or the audit that found it gone
/// after the relay served it; the time it holds from is the column before.
fn proof_text(proof: &Proof) -> String {
    match proof {
        Proof::Session { session: p } => format!(
            "session {} {} {} over {} → {}, {}",
            p.id,
            word(&p.method),
            word(&p.access),
            day(secs_ms(p.t_from)),
            day(secs_ms(p.t_to)),
            word(&p.status)
        ),
        Proof::Transition {
            transition: Transition { session, cause, .. },
            served_before,
        } => format!(
            "served {} {}, gone in session {}{}",
            word(&served_before.method),
            milli(served_before.first_seen_ms),
            session,
            cause.map_or_else(String::new, |c| format!(
                " ({})",
                word(&c).replace('_', " ")
            ))
        ),
        Proof::Retention {
            retention: r,
            served_before,
        } => format!(
            "{}below the horizon {} of session {} ({})",
            served_before.map_or_else(String::new, |s| format!(
                "served {} {}, ",
                word(&s.method),
                milli(s.first_seen_ms)
            )),
            second(secs_ms(r.t_min)),
            r.session,
            word(&r.cause)
        ),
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
