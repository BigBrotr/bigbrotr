//! The relay commands (docs/spec/cli.md#relay): `relay list` from `bigbrotr.relays/1`, `relay show` from
//! `bigbrotr.relay/1`, and the pages of its sessions and checks. The lines of v0.4 and v0.5 (`collection`,
//! `removals`, `nip11`, `ssl`, `dns · http`, the write check) come with the stages that fill their fields.

use std::fmt::Write;

use bigbrotr_census::refusal;
use bigbrotr_core::doc::{
    CheckStatus, ChecksDoc, Health, MissingWord, Nip11VersionsDoc, OpenCheck, RelayCountsDoc,
    RelayDoc, RelayState, RelaysBy, RelaysDoc, SessionsDoc,
};
use bigbrotr_core::relay_state::Words;
use bigbrotr_query::missing;
use bigbrotr_store::lookup::Candidates;

use super::form::{
    Columns, DOT, Listing, between, clock, count, day, first_items, heads, hour_minute, minute,
    on_addresses, or_dash, percent, second, secs_ms, thousands, window, word,
};
use super::inert::{inert, inert_field, inert_line};
use super::mark::Mark;
use super::screen::{Screen, WIDTH, words, wrap};
use super::status::docs;
use crate::cli::Style;

/// The column of the text of `relay show`, after the labels.
const LABEL: usize = 12;

/// The columns of `relay list` that a wider terminal adds.
const SEEN: usize = 5;
const NO_OTHER: usize = 6;

/// The mark of a relay: that of its health while it is active, and `◌` while it refuses this installation, which says
/// nothing about its health; a relay that is not collected has the ring.
fn mark(state: RelayState, health: Option<Health>, refuses: bool) -> Mark {
    match (state, health) {
        (RelayState::Active, _) if refuses => Mark::Dotted,
        (RelayState::Active, Some(Health::Up)) => Mark::Full,
        (RelayState::Active, Some(Health::Flaky)) => Mark::Half,
        (RelayState::Active, None | Some(Health::Unknown)) => Mark::Dotted,
        _ => Mark::Ring,
    }
}

/// `relay list`: one row per relay, then `… N more`, the footer of `matching` and `counts`, and what the two columns
/// of the statistics mean where they stand and hold values. `-q`: the URLs; in a pipe: the rows alone.
pub(crate) fn relays(doc: &RelaysDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if style.quiet {
        for r in &doc.items {
            let _ = writeln!(s, "{}", inert(&r.url));
        }
        return s;
    }
    let month = doc.items.iter().find_map(|r| r.seen_on_no_other.as_ref());
    let mut header = heads(
        "relays",
        [
            "url",
            "state",
            "health",
            "class",
            "open_p50_ms",
            "events_30d",
            "seen_on_no_other",
        ],
    );
    if let (Some(no_other), Some(m)) = (header.last_mut(), month) {
        let _ = write!(no_other, " {}", inert_line(&m.month));
        if m.low_coverage == Some(true) {
            no_other.push_str(" (low coverage)");
        }
    }
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|r| {
            let state = word(&r.state);
            vec![
                inert(&r.url),
                if style.tty {
                    format!("{} {state}", mark(r.state, r.health, false).show(style))
                } else {
                    state
                },
                or_dash(r.health.as_ref(), word),
                or_dash(r.class.as_ref(), word),
                or_dash(r.open_p50_ms, |ms| {
                    if style.tty {
                        format!("{ms} ms")
                    } else {
                        ms.to_string()
                    }
                }),
                or_dash(r.events_30d, |n| count(style, n)),
                or_dash(r.seen_on_no_other.as_ref(), |o| {
                    if style.tty {
                        format!(
                            "{} (of {} covering)",
                            percent(o.share),
                            or_dash(o.relays_covered, thousands)
                        )
                    } else {
                        o.share.to_string()
                    }
                }),
            ]
        })
        .collect();
    let columns = Columns {
        header: &header.each_ref().map(String::as_str),
        right: &[SEEN],
        from: &[(SEEN, 96), (NO_OTHER, 120)],
        cut: Some(0),
    };
    listing.rows(&mut s, style, &columns, &rows);
    if !footer(&mut s, doc, style, listing) {
        return s;
    }
    let mut meaning = Vec::new();
    if columns.shows(SEEN, style) && doc.items.iter().any(|r| r.events_30d.is_some()) {
        meaning.push(
            "seen 30d: events of the last 30 days seen by this installation on the relay."
                .to_owned(),
        );
    }
    if let Some(m) = month.filter(|_| columns.shows(NO_OTHER, style)) {
        meaning.push(format!(
            "on no other: events of {} seen on this relay and on no other collected relay, restricted kinds left \
             out, as a share of its events that month; \"of {} covering\" is relays_covered, the collected relays \
             that covered the month and could have held its events: {}",
            inert_line(&m.month),
            or_dash(m.relays_covered, thousands),
            docs(env!("CARGO_PKG_VERSION"), "coverage"),
        ));
    }
    for line in meaning.iter().flat_map(|text| words(text, WIDTH)) {
        let _ = writeln!(s, "{line}");
    }
    s
}

/// The end of a list of relays on a terminal: `… N more`, then `matching` and `counts`. False when nothing follows the
/// rows: in a pipe, and before the last page.
fn footer(s: &mut String, doc: &RelaysDoc, style: &Style, listing: &Listing) -> bool {
    if !style.tty || listing.more {
        return false;
    }
    let shown = u64::try_from(doc.items.len()).unwrap_or(u64::MAX);
    if !listing.all && doc.matching > shown {
        let _ = writeln!(s, "… {} more", thousands(doc.matching - shown));
    }
    let c = &doc.counts;
    let addresses = on_addresses(style, c.addresses.collected, c.addresses.collected_cdn);
    for facts in [
        vec![format!("{} matching", thousands(doc.matching))],
        vec![
            format!("collected {} {addresses}", thousands(c.collected)),
            format!("known {}", thousands(c.known)),
        ],
        vec![
            format!("paused (rate limit) {}", thousands(c.paused)),
            format!("refuse this installation {}", thousands(c.refusing)),
        ],
        vec![
            format!("candidates {} (--candidates)", thousands(c.candidates)),
            format!("aliases {} (--aliases)", thousands(c.aliases)),
        ],
    ] {
        for line in wrap(&facts, DOT, WIDTH) {
            let _ = writeln!(s, "{line}");
        }
    }
    true
}

/// `relay list --socket` and `--health down`: the socket of collect at each relay, and under its row since when it is
/// down or refused, and why. No time counts to `as_of_ms`: it is the end of the record, not the time of the read.
pub(crate) fn sockets(doc: &RelaysDoc, style: &Style, listing: &mut Listing) -> String {
    if style.quiet {
        return relays(doc, style, listing);
    }
    let instant = |ms: Option<i64>| or_dash(ms, |ms| format!("{}Z", second(ms).replace(' ', "T")));
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|r| {
            let (state, health) = (word(&r.state), or_dash(r.health.as_ref(), word));
            let socket = r.live.as_ref();
            let refused = socket.and_then(|s| s.refused_since_ms);
            let error = socket.and_then(|s| s.last_error.as_deref());
            let name = or_dash(socket, |s| inert_line(&s.socket));
            let attempts = or_dash(socket, |s| s.attempts.to_string());
            let next = socket.and_then(|s| s.next_attempt_ms);
            if !style.tty {
                return vec![
                    inert(&r.url),
                    state,
                    health,
                    name,
                    attempts,
                    instant(next),
                    instant(r.down_since_ms),
                    instant(refused),
                    or_dash(error, inert),
                ];
            }
            let since = |word: &str, at: Option<i64>| {
                at.map(|ms| format!("{word} since {} UTC", minute(ms)))
            };
            // A socket that is connected again keeps its last error, which says nothing about now.
            let why = error.filter(|_| r.health == Some(Health::Down) || name != "connected");
            let facts: Vec<String> = [
                since("down", r.down_since_ms),
                since("refused", refused),
                why.map(inert_line),
            ]
            .into_iter()
            .flatten()
            .collect();
            let mut row = vec![
                inert(&r.url),
                format!("{} {state}", mark(r.state, r.health, false).show(style)),
                health,
                name,
                attempts,
                // A wait is a day at most, or a little more: the year says nothing.
                or_dash(next, |ms| minute(ms).split_off(5)),
            ];
            if !facts.is_empty() {
                row.push(facts.join(DOT));
            }
            row
        })
        .collect();
    let mut s = String::new();
    let columns = Columns {
        header: &["URL", "STATE", "HEALTH", "SOCKET", "ATTEMPTS", "NEXT UTC"],
        right: &[4],
        from: &[],
        cut: Some(0),
    };
    listing.rows(&mut s, style, &columns, &rows);
    footer(&mut s, doc, style, listing);
    s
}

/// `relay list --candidates`: one row per URL, and under it the reason of its last attempt.
pub(crate) fn candidates(doc: &Candidates, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if style.quiet {
        for c in &doc.items {
            let _ = writeln!(s, "{}", inert(&c.url));
        }
        return s;
    }
    if style.tty && doc.matching == 0 {
        return "no candidates\n".to_owned();
    }
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|c| {
            let mut row = vec![
                inert(&c.url),
                word(&c.network),
                inert_field(style, &c.source),
                word(&c.status),
                c.attempts.to_string(),
                or_dash(c.next_attempt_ms, minute),
            ];
            match &c.last_reason {
                Some(reason) if style.tty => {
                    row.push(format!("last attempt: {}", inert_line(reason)))
                }
                reason if !style.tty => row.push(or_dash(reason.as_deref(), inert)),
                _ => {}
            }
            row
        })
        .collect();
    let columns = Columns {
        header: &[
            "URL",
            "NETWORK",
            "SOURCE",
            "STATUS",
            "ATTEMPTS",
            "NEXT ATTEMPT UTC",
        ],
        right: &[4],
        from: &[],
        cut: Some(0),
    };
    // The page after the last candidate has no row to align.
    if !rows.is_empty() {
        listing.rows(&mut s, style, &columns, &rows);
    }
    if style.tty && !listing.more {
        let _ = writeln!(s, "{} candidates", thousands(doc.matching));
        listing.next(&mut s, style, doc.next.as_ref());
    }
    s
}

/// `relay show`: the URL and what the relay is, its state, then one labelled line per group of facts of
/// `bigbrotr.relay/1` that v0.3 fills (docs/spec/cli.md#relay, the table of lines).
pub(crate) fn relay(doc: &RelayDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    head(&mut s, doc);
    s.row(
        "discovered",
        &[vec![
            format!("{} UTC", second(doc.discovered.at_ms)),
            format!("source {}", inert_field(style, &doc.discovered.source)),
        ]],
    );
    if !doc.aliases.is_empty() {
        let list: Vec<&str> = doc.aliases.iter().map(String::as_str).collect();
        if style.tty {
            let counted = "their sightings count here".to_owned();
            s.row("aliases", &[vec![first_items("URL", &list)], vec![counted]]);
        } else {
            // Each alias is a field of its own.
            s.row("aliases", &[list.into_iter().map(inert).collect()]);
        }
    }
    if let Some(twin) = &doc.twin {
        s.row(
            "twin",
            &[vec![format!("same host also as {}", inert(twin))]],
        );
    }
    let form = form(style);
    let pace = doc.pace.as_ref().and_then(|p| refusal::pace(p, &form));
    for (label, text) in [
        ("refused", refusal::refused(&doc.refused, &form)),
        ("limited", refusal::limited(&doc.limited, &form)),
        ("pace", pace),
    ] {
        if let Some(text) = text {
            s.row(label, &[vec![text]]);
        }
    }
    s.row("live", &live(style, doc));
    let c = &doc.received;
    s.row(
        "received",
        &[
            vec![format!(
                "{} in the sessions of the last 24 h",
                count(style, c.last_24h)
            )],
            vec![
                format!("{} in all sessions", count(style, c.total)),
                format!("{} rejected", count(style, c.rejected)),
            ],
        ],
    );
    if let Some(h) = doc.collection.as_ref().and_then(|c| c.history.as_ref()) {
        s.row(
            "history",
            &[
                vec![
                    format!("from {}", or_dash(h.t_from, |t| day(secs_ms(t)))),
                    format!(
                        "{} of the window covered",
                        or_dash(h.covered_share, percent)
                    ),
                ],
                vec![format!("last history session {}", word(&h.last_status))],
            ],
        );
    }
    s.row("checks", &latest(style, doc));
    let l = &doc.latency;
    s.row(
        "latency",
        &[
            vec![
                format!("{} median from this installation", window(&l.last)),
                format!("{} checks", count(style, l.checks)),
            ],
            vec![
                format!("open {}", or_dash(l.open_p50_ms, |ms| format!("{ms} ms"))),
                format!("read {}", or_dash(l.read_p50_ms, |ms| format!("{ms} ms"))),
            ],
        ],
    );
    let o = &doc.open_success;
    s.row(
        "rounds",
        &[vec![
            format!("{}: {} ok", window(&o.last), count(style, o.ok)),
            format!("{} limited", count(style, o.limited)),
            format!("{} refused", count(style, o.refused)),
            format!(
                "{} unknown of {}",
                count(style, o.unknown),
                count(style, o.attempted)
            ),
        ]],
    );
    let mut alerts: Vec<Vec<String>> = doc
        .alerts
        .iter()
        .map(|a| {
            vec![format!(
                "{} since {} UTC: {}",
                inert_line(&a.name),
                minute(a.since_ms),
                inert_line(&a.value)
            )]
        })
        .collect();
    if alerts.is_empty() {
        alerts.push(vec!["none".to_owned()]);
    }
    s.row("alerts", &alerts);
    s.end()
}

/// `wss://relay.example.com · relay 204 · clearnet · class nip77`, then the line `state` with its mark. A relay whose
/// run of refused rounds is 7 days or more shows "refuses this installation" in place of its health word; `down` reads
/// "unreachable from this installation"; a `dormant` relay shows its reason (docs/spec/cli.md#relay).
fn head(s: &mut Screen<'_>, doc: &RelayDoc) {
    let mut facts = vec![format!("relay {}", doc.relay_id), word(&doc.network)];
    if let Some(class) = &doc.class {
        facts.push(format!("class {}", word(class)));
    }
    s.name(&inert(&doc.url), &facts);
    let refusing = doc.refused.words.is_some_and(Words::refuses);
    let beside = match doc.state {
        RelayState::Active => vec![match doc.health {
            _ if refusing => refusal::REFUSES.to_owned(),
            Some(Health::Down) => "unreachable from this installation".to_owned(),
            Some(h) => format!("health {}", word(&h)),
            None => format!(
                "health {}: {}",
                missing::label(MissingWord::NotMeasured),
                missing::START_CENSUS
            ),
        }],
        RelayState::Dormant => {
            let mut facts = vec![inert_line(&doc.state_reason)];
            if let (Some(t), "refused-30d") = (doc.refused.since_ms, doc.state_reason.as_str()) {
                facts.push(format!("refused since {}", day(t)));
            }
            facts.push("re-checked daily".to_owned());
            facts
        }
        _ => Vec::new(),
    };
    let mark = mark(doc.state, doc.health, refusing);
    s.state("state", mark, &word(&doc.state), &[beside]);
}

fn live(style: &Style, doc: &RelayDoc) -> [Vec<String>; 2] {
    let Some(l) = &doc.live else {
        return [vec!["not collected".to_owned()], Vec::new()];
    };
    let sockets = format!(
        "sockets live {}, history {}",
        l.sockets.live, l.sockets.history
    );
    let session = match (l.session, l.since_ms) {
        (Some(id), Some(t)) => format!("session {} open since {} UTC", count(style, id), second(t)),
        (Some(id), None) => format!("session {} open", count(style, id)),
        _ => "no live session".to_owned(),
    };
    [
        vec![format!("socket {}", inert_line(&l.socket)), sockets],
        vec![session],
    ]
}

/// The values of the lines of `census::refusal`, as every other line of this view has them.
fn form(style: &Style) -> refusal::Form {
    refusal::Form {
        day,
        clock,
        count: if style.tty {
            thousands
        } else {
            |n| n.to_string()
        },
        window,
        inert: if style.tty { inert_line } else { inert },
    }
}

/// `14:05 UTC · open 187 ms ok · v4`, its phases, then `read 243 ms ok`.
fn latest(style: &Style, doc: &RelayDoc) -> Vec<Vec<String>> {
    let (open, read) = (doc.latest.open.as_ref(), doc.latest.read.as_ref());
    let Some(at) = open.map(|o| o.at_ms).or(read.map(|r| r.at_ms)) else {
        return vec![vec!["none yet".to_owned()]];
    };
    let mut lines = vec![vec![format!("{} UTC", hour_minute(at))]];
    if let Some(o) = open {
        let (status, reason) = (o.status, o.reason.as_deref());
        let text = result(style, o.ms, status, reason, o.reason_text.as_deref());
        lines[0].push(format!("open {text}"));
        lines[0].extend(o.family.as_deref().map(inert_line));
        lines.push(phases(o));
    }
    if let Some(r) = read {
        let (status, reason) = (r.status, r.reason.as_deref());
        let text = result(style, r.ms, status, reason, r.reason_text.as_deref());
        lines.push(vec![format!("read {text}")]);
    }
    lines
}

/// `dns 18 · tcp 61 · tls 72 · upgrade 54`; nothing for a check that measured none.
fn phases(o: &OpenCheck) -> Vec<String> {
    let p = &o.phases_ms;
    let phases = [
        ("dns", p.dns),
        ("tcp", p.tcp),
        ("tls", p.tls),
        ("upgrade", p.upgrade),
    ];
    if phases.iter().all(|(_, ms)| ms.is_none()) {
        return Vec::new();
    }
    phases
        .iter()
        .map(|(name, ms)| format!("{name} {}", or_dash(*ms, |ms| ms.to_string())))
        .collect()
}

/// The result of one check: `187 ms ok`, `fail timeout: no TCP connect in 10 s`.
fn result(
    style: &Style,
    ms: Option<u64>,
    status: CheckStatus,
    reason: Option<&str>,
    text: Option<&str>,
) -> String {
    let mut out = ms.map_or_else(String::new, |ms| format!("{ms} ms "));
    out.push_str(&word(&status));
    if let Some(r) = reason {
        let _ = write!(out, " {}", inert_line(r));
        if let Some(t) = text {
            let _ = write!(out, ": {}", inert_field(style, t));
        }
    }
    out
}

/// `relay show --sessions`: one row per session, newest first, then the cursor of the next page.
pub(crate) fn sessions(doc: &SessionsDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|x| {
            vec![
                minute(x.started_ms),
                x.id.to_string(),
                word(&x.method),
                word(&x.access),
                format!("{} → {}", created(x.t_from), created(x.t_to)),
                count(style, x.found),
                count(style, x.missing),
                word(&x.status),
                x.ended_ms
                    .map_or_else(|| "open".to_owned(), |e| between(x.started_ms, e)),
            ]
        })
        .collect();
    let columns = Columns {
        header: &[
            "STARTED (UTC)",
            "SESSION",
            "METHOD",
            "ACCESS",
            "WINDOW (UTC)",
            "FOUND",
            "MISSING",
            "STATUS",
            "TOOK",
        ],
        right: &[5, 6],
        from: &[(6, 96), (3, 120), (8, 120)],
        cut: Some(4),
    };
    listing.rows(&mut s, style, &columns, &rows);
    listing.next(&mut s, style, doc.next.as_ref());
    s
}

/// `relay list --count-by`: one row per value, the most relays first, and on a terminal the total, whose addresses are
/// distinct, so they are no sum.
pub(crate) fn counts(doc: &RelayCountsDoc, style: &Style) -> String {
    let row = |value: String, numbers: [u64; 3]| -> Vec<String> {
        let numbers = numbers.map(|n| count(style, n));
        std::iter::once(value).chain(numbers).collect()
    };
    let items = doc.items.iter().map(|i| {
        let value = or_dash(i.value.as_ref(), |v| inert(v));
        row(value, [i.relays, i.addresses, i.addresses_cdn])
    });
    let total = [doc.total, doc.addresses, doc.addresses_cdn];
    let total = style.tty.then(|| row("total".to_owned(), total));
    let rows: Vec<Vec<String>> = items.chain(total).collect();
    let by = match doc.by {
        RelaysBy::State => "STATE",
        RelaysBy::Health => "HEALTH",
        RelaysBy::Network => "NETWORK",
        RelaysBy::Country => "COUNTRY",
    };
    let columns = Columns {
        header: &[by, "RELAYS", "ADDRESSES", "ON A CDN"],
        right: &[1, 2, 3],
        from: &[],
        cut: None,
    };
    let mut s = String::new();
    Listing::default().rows(&mut s, style, &columns, &rows);
    s
}

/// `relay show --nip11`: one row per version, the one that the relay gave last first.
pub(crate) fn nip11(doc: &Nip11VersionsDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if style.tty && doc.items.is_empty() {
        let _ = writeln!(s, "no NIP-11 document of this relay is stored");
        return s;
    }
    let items = doc.items.iter().map(|v| {
        let [last, first] = [v.last_fetched_ms, v.first_fetched_ms].map(minute);
        vec![last, first, inert(&v.sha256)]
    });
    let rows: Vec<Vec<String>> = items.collect();
    let columns = Columns {
        header: &["LAST FETCHED (UTC)", "FIRST FETCHED (UTC)", "SHA-256"],
        right: &[],
        from: &[],
        cut: None,
    };
    listing.rows(&mut s, style, &columns, &rows);
    listing.next(&mut s, style, doc.next.as_ref());
    s
}

/// A `created_at` bound of a window: the day when it falls on midnight UTC, else the time to the second.
fn created(secs: u64) -> String {
    let ms = secs_ms(secs);
    if secs.is_multiple_of(86_400) {
        day(ms)
    } else {
        second(ms)
    }
}

/// `relay show --checks`: one row per check, newest first, then the cursor of the next page.
pub(crate) fn checks(doc: &ChecksDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|c| {
            let reason = match (&c.reason, &c.reason_text) {
                (Some(r), Some(t)) => format!("{}: {}", inert_line(r), inert_field(style, t)),
                (Some(r), None) => inert_line(r),
                _ => String::new(),
            };
            vec![
                minute(c.at_ms),
                word(&c.kind),
                c.round.to_string(),
                word(&c.status),
                or_dash(c.ms, |ms| ms.to_string()),
                reason,
            ]
        })
        .collect();
    let columns = Columns {
        header: &["TIME (UTC)", "TYPE", "ROUND", "STATUS", "MS", "REASON"],
        cut: Some(5),
        ..Columns::default()
    };
    listing.rows(&mut s, style, &columns, &rows);
    listing.next(&mut s, style, doc.next.as_ref());
    s
}
