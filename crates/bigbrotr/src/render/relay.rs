//! The relay commands (docs/spec/cli.md#relay): `relay list` from `bigbrotr.relays/1`, `relay show` from
//! `bigbrotr.relay/1` (its lines on what the relay keeps, asks and does are in `relay_facts`), and the pages of its
//! sessions and checks.

use std::fmt::Write;

use bigbrotr_core::doc::{
    Asked, CheckStatus, ChecksDoc, Health, Nip11VersionsDoc, OpenCheck, Received, Refused,
    RelayCountsDoc, RelayDoc, RelayItem, RelayState, RelaysBy, RelaysDoc, SessionsDoc,
};
use bigbrotr_core::relay_lines;
use bigbrotr_core::relay_state::{
    Failing, NotAsked, Standing, Words, sentence, waits_for_its_check,
};
use bigbrotr_core::service::Service;
use bigbrotr_core::{Class, shell_word};
use bigbrotr_query::missing;
use bigbrotr_store::lookup::Candidates;

use super::form::{
    Columns, DASH, DOT, Listing, between, bytes, clock, count, counted, day, first_items, heads,
    hour_minute, minute, on_addresses, or_dash, percent, second, secs_ms, thousands, whole, window,
    word,
};
use super::inert::{inert, inert_field, inert_line};
use super::mark::Mark;
use super::relay_facts;
use super::screen::{Screen, WIDTH, words, wrap};
use super::status::relays::{SPENT, beyond};
use super::status::{Next, duration, reads_nothing, runs};
use crate::cli::Style;
use crate::relay::RelayShown;
use crate::site::here;
use crate::status::{CollectNow, RelayNow};

/// The column of the text of `relay show`, after the labels.
const LABEL: usize = 12;

/// The columns of `relay list` that a wider terminal adds.
const SEEN: usize = 5;
const NO_OTHER: usize = 6;
const REACH: usize = 7;

/// The mark of a relay: that of its health while it is active, half when some of its checks failed, and `◌` while it
/// refuses this installation, which says nothing about its health; a relay that is not collected has the ring.
fn mark(
    state: RelayState,
    health: Option<Health>,
    refuses: bool,
    failing: Option<Failing>,
) -> Mark {
    match (state, health) {
        (RelayState::Active, _) if refuses => Mark::Dotted,
        (RelayState::Active, Some(Health::Up)) if failing.is_some() => Mark::Half,
        (RelayState::Active, Some(Health::Up)) => Mark::Full,
        (RelayState::Active, None | Some(Health::Unknown)) => Mark::Dotted,
        _ => Mark::Ring,
    }
}

/// The word of the column of the health: a relay that nothing asks has none, and says so.
fn health(r: &RelayItem) -> String {
    match r.not_asked {
        Some(_) => "not asked".to_owned(),
        None => or_dash(r.health.as_ref(), word),
    }
}

/// `relay list`: one row per relay, then `… N more`, the footer of `matching` and `counts`, and what the two columns
/// of the statistics mean where they stand and hold values. `-v`: what each relay asks, does with an event and keeps, under
/// its row. `-q`: the URLs; in a pipe: the rows alone, with these facts as their last columns.
pub(crate) fn relays(doc: &RelaysDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if style.quiet {
        for r in &doc.items {
            let _ = writeln!(s, "{}", inert(&r.url));
        }
        return s;
    }
    let month = doc.items.iter().find_map(|r| r.seen_on_no_other.as_ref());
    // with no relay that collect reads nothing new comes, and what the record has of each relay stands there
    let is_live = doc.counts.collected > 0;
    let seen = if is_live { "events_30d" } else { "events" };
    let seen_on = |r: &RelayItem| match is_live {
        true => r.events_30d,
        false => r.events.flatten(),
    };
    let mut header = heads(
        "relays",
        [
            "relay",
            "state",
            "health",
            "class",
            "open_p50_ms",
            seen,
            "seen_on_no_other",
            "reach",
        ],
    );
    if let (Some(no_other), Some(m)) = (header.get_mut(NO_OTHER), month) {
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
            let mut row = vec![
                inert(&r.url),
                if style.tty {
                    let mark = mark(r.state, r.health, false, r.failing);
                    format!("{} {state}", mark.show(style))
                } else {
                    state
                },
                health(r),
                or_dash(r.class.as_ref(), word),
                or_dash(r.open_p50_ms, |ms| {
                    if style.tty {
                        format!("{ms} ms")
                    } else {
                        ms.to_string()
                    }
                }),
                or_dash(seen_on(r), |n| count(style, n)),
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
                or_dash(r.reach.as_ref(), |reach| {
                    if style.tty {
                        percent(reach.reachable_share)
                    } else {
                        reach.reachable_share.to_string()
                    }
                }),
            ];
            // What the words of the row do not say.
            if !style.tty {
                row.extend(relay_facts::of_item(style, r));
                return row;
            }
            if r.failing.is_some() {
                row.push(sentence(&standing(r)));
            }
            if style.detail {
                row.extend(relay_facts::under_row(style, r));
            }
            row
        })
        .collect();
    let columns = Columns {
        header: &header.each_ref().map(String::as_str),
        right: &[SEEN, REACH],
        from: &[(SEEN, 96), (NO_OTHER, 120), (REACH, 140)],
        cut: Some(0),
    };
    listing.rows(&mut s, style, &columns, &rows);
    if !footer(&mut s, doc, style, listing) {
        return s;
    }
    let mut meaning = Vec::new();
    if columns.shows(SEEN, style) && !is_live && doc.items.iter().any(|r| seen_on(r).is_some()) {
        meaning.push(
            "seen: events of the record that were seen on the relay, those of an import included."
                .to_owned(),
        );
    }
    if columns.shows(SEEN, style) && is_live && doc.items.iter().any(|r| r.events_30d.is_some()) {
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
            here("coverage"),
        ));
    }
    if columns.shows(REACH, style) && doc.items.iter().any(|r| r.reach.is_some()) {
        meaning.push(format!(
            "reach: the part of the measured time of the last 30 days in which this installation could reach the \
             relay: {}",
            here("stats relay-reach"),
        ));
    }
    for line in meaning.iter().flat_map(|text| words(text, WIDTH)) {
        let _ = writeln!(s, "{line}");
    }
    s
}

/// The end of a list of relays on a terminal: `… N more`, then `matching` and `counts`. False when nothing follows the
/// rows: in a pipe, and before the last page. With `-v` the addresses, and the counts that are 0.
fn footer(s: &mut String, doc: &RelaysDoc, style: &Style, listing: &Listing) -> bool {
    if !style.tty || listing.more {
        return false;
    }
    let shown = u64::try_from(doc.items.len()).unwrap_or(u64::MAX);
    if !listing.all && doc.matching > shown {
        let _ = writeln!(s, "… {} more", thousands(doc.matching - shown));
    }
    let c = &doc.counts;
    let addresses = c.addresses.collected.zip(c.addresses.collected_cdn);
    let addresses = || match addresses {
        _ if c.collected == 0 => String::new(),
        None => " on addresses that are not checked yet".to_owned(),
        Some((addresses, cdn)) => format!(" {}", on_addresses(style, addresses, cdn)),
    };
    let addresses = style.detail.then(addresses).unwrap_or_default();
    let some = |what: &str, n: u64, flags: &str| {
        (style.detail || n > 0).then(|| format!("{what} {}{flags}", thousands(n)))
    };
    let collected = format!("collected {}{addresses}", thousands(c.collected));
    for facts in [
        vec![Some(format!("{} matching", thousands(doc.matching)))],
        vec![Some(collected), some("known", c.known, "")],
        vec![
            some("wait (rate limit)", c.paused, ""),
            some("refuse this installation", c.refusing, ""),
        ],
        vec![
            some("candidates", c.candidates, " (--candidates)"),
            some("aliases", c.aliases, " (--scope known --state alias)"),
        ],
    ] {
        let facts: Vec<String> = facts.into_iter().flatten().collect();
        for line in wrap(&facts, DOT, WIDTH) {
            let _ = writeln!(s, "{line}");
        }
    }
    // these counts are of the whole registry, whatever the filter of the list is
    if !style.detail {
        s.push_str("more: bigbrotr relay list -v\n");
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
            let (state, health) = (word(&r.state), health(r));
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
            let of = standing(r);
            let says =
                of.refused.is_some() || of.failing.is_some() || r.health == Some(Health::Down);
            // A socket that is connected again keeps its last error, which says nothing about now.
            let why = error.filter(|_| r.health == Some(Health::Down) || name != "connected");
            let why = why.filter(|_| of.refused.is_none()).map(inert_line);
            let facts: Vec<String> = [says.then(|| inert_line(&sentence(&of))), why]
                .into_iter()
                .flatten()
                .collect();
            let mut row = vec![
                inert(&r.url),
                format!(
                    "{} {state}",
                    mark(r.state, r.health, false, r.failing).show(style)
                ),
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
        header: &["RELAY", "STATE", "HEALTH", "SOCKET", "ATTEMPTS", "NEXT UTC"],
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

/// `relay show`: how the relay is and what collect does with it, then one labelled line per group of facts of
/// `bigbrotr.relay/1` that v0.3 fills (docs/spec/cli.md#relay, the table of lines), and with `-v` what its sockets do.
pub(crate) fn relay(shown: &RelayShown, style: &Style) -> String {
    let doc = &shown.relay;
    // A row with nothing in it is in the detail and in a pipe, where a reader counts the records.
    let has_every_row = style.detail || !style.tty;
    let mut s = Screen::new(style, LABEL);
    let (answer, fix) = answer(shown);
    s.answer(&answer, &fix);
    head(&mut s, doc);
    if doc.state == RelayState::Alias {
        if style.tty {
            s.text(
                "",
                "no measurements: while its target is not an alias itself, its sightings count under the target",
            );
        }
        return s.end();
    }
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
    let pace = doc.pace.as_ref().and_then(|p| relay_lines::pace(p, &form));
    for (label, text) in [
        ("refused", relay_lines::refused(&doc.refused, &form)),
        ("refusals", refusals(style, &doc.refused)),
        ("limited", relay_lines::limited(&doc.limited, &form)),
        ("pace", pace),
    ] {
        if let Some(text) = text {
            s.row(label, &[vec![text]]);
        }
    }
    s.row("live", &live(style, shown));
    if let Some(now) = shown.now.as_ref().filter(|_| style.detail) {
        sockets_now(&mut s, now, shown.relay.class, style);
    }
    let c = &doc.received;
    let all = [c.total, c.announced.total, c.rejected, c.open_sessions];
    if has_every_row || all.into_iter().any(|n| n > 0) {
        s.row("received", &received(style, &doc.received));
    }
    if let Some(h) = doc.collection.as_ref().and_then(|c| c.history.as_ref()) {
        let (read, next) = h.reach.words();
        let last = h.last_status.as_ref();
        let last = last.map(|status| vec![format!("last history session {}", word(status))]);
        let leaves_out = doc.leaves_out().map(|words| vec![words]);
        let facts: Vec<Vec<String>> = [
            Some([Some(read), next].into_iter().flatten().collect()),
            last,
            leaves_out,
        ]
        .into_iter()
        .flatten()
        .collect();
        s.row("history", &facts);
    }
    for (label, facts) in relay_facts::lines(style, doc) {
        s.row(label, &facts);
    }
    let latest = latest(style, doc);
    if has_every_row || latest.is_some() {
        s.row(
            "checks",
            &latest.unwrap_or_else(|| vec![vec!["none yet".to_owned()]]),
        );
    }
    let l = &doc.latency;
    if has_every_row || l.checks > 0 {
        s.row(
            "latency",
            &[
                vec![
                    format!("{} median from this installation", window(&l.last)),
                    counted(style, l.checks, "check", "checks"),
                ],
                vec![
                    format!("open {}", or_dash(l.open_p50_ms, |ms| format!("{ms} ms"))),
                    format!("read {}", or_dash(l.read_p50_ms, |ms| format!("{ms} ms"))),
                ],
            ],
        );
    }
    let o = &doc.open_success;
    if has_every_row || o.attempted > 0 {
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
    }
    if let Some(a) = &doc.asked {
        s.row("asked", &[asked(style, a)]);
    }
    let mut alerts: Vec<Vec<String>> = doc
        .alerts
        .iter()
        .map(|a| {
            let since = a.since_ms.map(|at| format!(" since {} UTC", minute(at)));
            vec![format!(
                "{}{}: {}",
                inert_line(&a.name),
                since.unwrap_or_default(),
                inert_line(&a.value)
            )]
        })
        .collect();
    if has_every_row && alerts.is_empty() {
        alerts.push(vec!["none".to_owned()]);
    }
    if !alerts.is_empty() {
        s.row("alerts", &alerts);
    }
    if style.tty {
        // a command that goes on in the next line is no command that a person can copy
        let relay = inert(&shell_word(&doc.url));
        s.whole("more:", &format!("bigbrotr stats relay {relay}"));
        if !style.detail {
            s.whole("", &format!("bigbrotr relay show {relay} -v"));
        }
    }
    s.end()
}

/// What the sessions of the relay brought. An open one with no number yet is never a 0 here.
fn received(style: &Style, c: &Received) -> Vec<Vec<String>> {
    let n = |n: u64| count(style, n);
    let mut lines = Vec::new();
    let known = [c.total, c.announced.total, c.rejected];
    if known.iter().any(|n| *n > 0) || c.open_sessions == 0 {
        lines.push(vec![
            format!("{} in the last 24 h", n(c.last_24h)),
            format!("{} announced", n(c.announced.last_24h)),
        ]);
        lines.push(vec![
            format!("{} in all", n(c.total)),
            format!("{} announced", n(c.announced.total)),
            format!("{} rejected", n(c.rejected)),
        ]);
    }
    if c.open_sessions > 0 {
        let open = counted(
            style,
            c.open_sessions,
            "session is open",
            "sessions are open",
        );
        lines.push(vec![format!("{open}, not counted yet")]);
    }
    lines
}

/// The refusals of 7 days by what the relay asks for or says no to, and when it asked for a login that still stands;
/// `None` with neither.
fn refusals(style: &Style, r: &Refused) -> Option<String> {
    let by = [
        ("login", r.by.login),
        ("rate", r.by.rate),
        ("payment", r.by.payment),
        ("blocked", r.by.blocked),
    ];
    let by = by.iter().filter(|(_, n)| *n > 0);
    let by: Vec<String> = by
        .map(|(word, n)| format!("{word} {}", count(style, *n)))
        .collect();
    let by = (!by.is_empty()).then(|| format!("in {}: {}", window(&r.last), by.join(", ")));
    let login = r
        .login_ms
        .map(|at| format!("asked for a login {} UTC", second(at)));
    let said: Vec<String> = by.into_iter().chain(login).collect();
    (!said.is_empty()).then(|| said.join(DOT))
}

/// The parts of the line `asked`; the refusals with their answers, the most frequent first.
fn asked(style: &Style, a: &Asked) -> Vec<String> {
    let refused: u64 = a.refusals.values().sum();
    let mut refusals = counted(style, refused, "refusal", "refusals");
    if refused > 0 {
        let mut by_answer: Vec<_> = a.refusals.iter().collect();
        by_answer.sort_by_key(|(answer, n)| (std::cmp::Reverse(**n), *answer));
        let by_answer: Vec<String> = by_answer
            .iter()
            .map(|(answer, n)| format!("{} × {}", inert_line(answer), count(style, **n)))
            .collect();
        refusals = format!("{refusals} ({})", by_answer.join(", "));
    }
    vec![
        format!(
            "today: {}",
            counted(style, a.connections, "connection", "connections")
        ),
        counted(style, a.requests, "request", "requests"),
        format!("{} of history", bytes(a.history_bytes)),
        refusals,
    ]
}

/// What a relay of the list is to this installation.
fn standing(r: &RelayItem) -> Standing<'_> {
    let live = r.live.as_ref();
    let refused = live.and_then(|l| {
        let said = l.last_error.as_deref().unwrap_or("no reason kept");
        Some((l.refused_since_ms?, said))
    });
    Standing {
        state: r.state,
        reason: &r.state_reason,
        health: r.health,
        not_asked: r.not_asked.map(|word| (word, r.network)),
        copy_of: None,
        silent_since_ms: r.down_since_ms,
        refused,
        // a socket that is connected again keeps its last error, which says nothing about now
        login: live.is_some_and(|l| {
            let asks = matches!(
                l.last_error.as_deref(),
                Some("auth-required" | "restricted")
            );
            asks && l.socket != "connected"
        }),
        failing: r.failing,
    }
}

/// Why a collect that reads this relay does not read it now, and the way forward.
fn held(collect: Option<&CollectNow>) -> Option<(String, Vec<String>)> {
    let Some(c) = collect else {
        let why = "Collect has not started yet: it reads no relay.";
        return Some((why.to_owned(), vec![Service::Collect.start()]));
    };
    if !runs(c.state) {
        let why = "Collect does not run: it reads no relay.";
        return Some((why.to_owned(), vec![Service::Collect.start()]));
    }
    let (why, next) = reads_nothing(c.state, c.heartbeat_age_s, c.held_by.as_deref())?;
    let fix = match next {
        Next::Run(fix) => fix,
        Next::Nothing | Next::Said => Vec::new(),
    };
    Some((why, fix))
}

/// A user unblocked the relay, and nothing has checked it since.
fn unchecked(doc: &RelayDoc) -> bool {
    waits_for_its_check(doc.state, &doc.state_reason, doc.health, doc.down_since_ms)
}

/// How the relay is, what collect does with it, and the way forward.
fn answer(shown: &RelayShown) -> (String, Vec<String>) {
    let doc = &shown.relay;
    let refusing = doc.refused.words.is_some_and(Words::refuses);
    let asks_login = doc.refused.login_ms.is_some() && doc.health != Some(Health::Down);
    let in_run = doc.refused.words.is_some();
    let unchecked = unchecked(doc) && !in_run && !asks_login;
    let is = match doc.state {
        RelayState::Alias => {
            let is = "This URL is another address of a relay.";
            return (is.to_owned(), Vec::new());
        }
        RelayState::Blocked => {
            let is = "This relay is blocked: it is not read and not checked.";
            return (is.to_owned(), Vec::new());
        }
        _ if let Some(not_asked) = doc.not_asked => {
            let is = match not_asked {
                NotAsked::Imported => {
                    "This relay was brought by an import, and nothing has checked it.".to_owned()
                }
                NotAsked::NetworkOff => {
                    format!(
                        "This relay is not read and not checked: {}.",
                        not_asked.says(doc.network)
                    )
                }
            };
            return (is, Vec::new());
        }
        _ if unchecked => "was unblocked and is being checked",
        RelayState::Dormant if in_run || doc.state_reason.starts_with("refused") => {
            "refuses this installation"
        }
        RelayState::Dormant if doc.state_reason.starts_with("down") => "gave no answer for days",
        RelayState::Dormant if doc.down_since_ms.is_some() => "does not answer",
        RelayState::Dormant if doc.health.is_none() => "is not checked by this installation",
        RelayState::Dormant => "was not checked yet",
        RelayState::Active if refusing => "refuses this installation",
        RelayState::Active if in_run => "refuses this installation for now",
        RelayState::Active if asks_login => {
            "asks for a login (NIP-42): nothing can be read without it"
        }
        RelayState::Active => match doc.health {
            Some(Health::Up) if doc.failing.is_some() => "is up, but not always",
            Some(Health::Up) => "is up",
            Some(Health::Down) => "is down",
            Some(Health::Unknown) if doc.latest.open.is_some() => "has no check of the last hours",
            Some(Health::Unknown) => "was not checked yet",
            None => "is not checked by this installation",
        },
    };
    if doc.live.is_some()
        && doc.state == RelayState::Active
        && let Some((why, fix)) = held(shown.collect.as_ref())
    {
        return (format!("This relay {is}. {why}"), fix);
    }
    if asks_login && doc.state == RelayState::Active && doc.refused.words.is_none() {
        let off = shown.collect.as_ref().and_then(|c| c.auth_clock_off_s);
        return if let Some(s) = off {
            let clock = "so nothing is signed: collect answers this relay once the clock is right.";
            let why = format!("The clock of this host is off by {s} s, {clock}");
            (format!("This relay {is}. {why}"), Vec::new())
        } else if shown.auth {
            let key = "Collect answers with the identity key of this installation (bigbrotr key show), which this relay \
                       does not let read: its operator has to admit that key.";
            (format!("This relay {is}. {key}"), Vec::new())
        } else {
            let none = "Collect answers no login: with auth = \"on\" in [collect] it answers with the identity key, \
                        which some relays let read and others only once their operator admits it.";
            (format!("This relay {is}. {none}"), Vec::new())
        };
    }
    let read = match doc.live.as_ref().map(|l| l.socket.as_str()) {
        _ if unchecked => "",
        _ if doc.state == RelayState::Dormant && doc.health.is_none() => "",
        _ if doc.state == RelayState::Dormant => ": it is checked once a day",
        None => ", and collect does not read it",
        Some("connected") => ", and is read live",
        Some(_) if doc.live.as_ref().is_some_and(|l| l.refuses().is_some()) => {
            ": it refuses what live asks, and the next probe asks it again"
        }
        Some("revisit") => ", and is read each hour or each day",
        Some("refused") => ": it is asked again when its pause ends",
        Some("backoff") => ": it is asked again by itself",
        Some("spent") => ", and collect waits for its next new connection",
        Some(_) => ", and collect connects to it now",
    };
    (format!("This relay {is}{read}."), Vec::new())
}

/// The URL, `204 · clearnet · class nip77`, then the line `state` with its mark and the sentence of the relay
/// (`relay_state::sentence`); a `dormant` relay shows its reason too, a `down` one who else sees it up, and
/// an alias when it was decided
/// (docs/spec/cli.md#relay).
fn head(s: &mut Screen<'_>, doc: &RelayDoc) {
    let mut facts = vec![doc.relay_id.to_string(), word(&doc.network)];
    if let Some(class) = &doc.class {
        facts.push(format!("class {}", word(class)));
    }
    facts.extend(
        doc.page
            .map(|n| format!("at most {} events an answer", thousands(u64::from(n)))),
    );
    s.row("relay", &[vec![inert(&doc.url)], facts]);
    let refusing = doc.refused.words.is_some_and(Words::refuses);
    let said = relay_lines::said(&doc.refused);
    let of = Standing {
        state: doc.state,
        reason: &doc.state_reason,
        health: doc.health,
        not_asked: doc.not_asked.map(|word| (word, doc.network)),
        copy_of: doc.alias_of.as_deref(),
        silent_since_ms: doc.down_since_ms,
        refused: doc.refused.since_ms.map(|since| (since, said.as_str())),
        login: doc.refused.login_ms.is_some(),
        failing: doc.failing,
    };
    let mut says = inert_line(&sentence(&of));
    let is_unsaid = of.refused.is_none() && !of.login && of.not_asked.is_none();
    if doc.health.is_none() && doc.state == RelayState::Active && is_unsaid {
        says = format!("{says}: {}", missing::START_CENSUS);
    }
    let mut beside = vec![says];
    if doc.state == RelayState::Dormant && !unchecked(doc) && doc.not_asked.is_none() {
        beside.push(inert_line(&doc.state_reason));
        beside.extend(doc.health.map(|_| "re-checked daily".to_owned()));
    }
    let seen = doc.seen_up_by.map(|n| {
        let monitors = if n == 1 { "monitor" } else { "monitors" };
        format!("seen up by {} other {monitors} in 24 h", thousands(n))
    });
    let decided = doc.alias_at_ms;
    let decided = decided.map(|at| format!("decided {} UTC", minute(at)));
    let mark = mark(doc.state, doc.health, refusing, doc.failing);
    s.state(
        "state",
        mark,
        &word(&doc.state),
        &[beside, seen.into_iter().chain(decided).collect()],
    );
}

/// What live asks of the relay, by the word of `live_filter` (docs/spec/collect.md#live-filter).
fn asks(filter: &str) -> String {
    match filter {
        "kept" => "the kinds of the configuration".to_owned(),
        "known" => "the known kinds".to_owned(),
        "public" => "the known kinds but the private ones".to_owned(),
        "all" => "all kinds".to_owned(),
        other => inert_line(other),
    }
}

/// The words of a fault of a socket (`relay_status.last_error`): a reason of `checks`, or another text with a space for
/// each `-`.
fn fault(error: &str) -> String {
    let words = match error {
        "timeout" => "no answer in time",
        "no-name" => "its name does not exist",
        "dns" => "the resolver of this host gave no answer",
        "port-closed" => "its port is closed",
        "unreachable" => "no way to its address",
        "tls" => "TLS failed",
        "http" => "an HTTP answer in place of a WebSocket",
        "protocol" => "it broke the protocol",
        "auth-required" => "it asks for a login",
        "payment-required" => "it asks for a payment",
        "restricted" => "it serves only some readers",
        "blocked" => "it blocks this reader",
        "rate-limited" => "it limits the rate",
        "blocked-address" => "its address is one that this installation does not dial",
        other => return inert_line(&other.replace('-', " ")),
    };
    words.to_owned()
}

/// What collect does with the relay: its socket and session, then what comes in now, and why nothing does.
fn live(style: &Style, shown: &RelayShown) -> Vec<Vec<String>> {
    let Some(l) = &shown.relay.live else {
        return vec![vec!["not collected".to_owned()]];
    };
    let sockets = format!(
        "sockets live {}, history {}",
        l.sockets.live, l.sockets.history
    );
    let session = match (l.session, l.since_ms) {
        (Some(id), Some(t)) => format!("session {} open since {} UTC", count(style, id), second(t)),
        (Some(id), None) => format!("session {} open", count(style, id)),
        _ if l.socket == "connected"
            && (shown.now.as_ref()).is_some_and(|now| now.broad_filters_refused.is_none()) =>
        {
            let why = match shown.relay.class {
                Some(_) => "its probe found no event, so it is not known to answer",
                None => "its probe has not run yet",
            };
            format!("no live session: {why}")
        }
        _ => "no live session".to_owned(),
    };
    let mut socket = format!("socket {}", inert_line(&l.socket));
    if let Some(why) = l.refuses() {
        socket.push_str(&format!(" (the relay {why})"));
    } else if l.socket == "revisit" {
        socket.push_str(&format!(" ({})", beyond(l.no_live.as_deref())));
    }
    let mut lines = vec![vec![socket, sockets], vec![session]];
    let Some(now) = &shown.now else {
        return lines;
    };
    lines.push(
        now.live_rate
            .iter()
            .map(|r| format!("{} events/s now", count(style, whole(f64::from(*r)))))
            .collect(),
    );
    lines.push(
        now.live_filter
            .iter()
            .map(|f| format!("asks {}", asks(f)))
            .collect(),
    );
    if l.socket == "spent" {
        // `attempts` counts the one that waits.
        let next = now.next_attempt_ms;
        lines.push(vec![next.map_or_else(
            || SPENT.to_owned(),
            |t| format!("{SPENT}: the next at {} UTC", second(t)),
        )]);
    } else if now.attempts > 0 {
        let mut wait = vec![counted(
            style,
            unsigned(now.attempts),
            "attempt failed",
            "attempts failed",
        )];
        wait.extend(
            now.next_attempt_ms
                .map(|t| format!("next attempt {} UTC", second(t))),
        );
        lines.push(wait);
    }
    // A socket that is connected again keeps its last error, which says nothing about now.
    let error = now.last_error.as_deref();
    let error = error.filter(|_| l.socket != "connected" || !style.tty);
    lines.push(
        error
            .iter()
            .map(|e| match style.tty {
                true => format!("last error: {}", fault(e)),
                false => format!("last error: {}", inert_line(e)),
            })
            .collect(),
    );
    lines.push(
        now.seen_on_no_other
            .iter()
            .map(|share| {
                format!(
                    "{} of the new events of the last 24 h came from no other relay",
                    percent(f64::from(*share))
                )
            })
            .collect(),
    );
    lines
}

/// The limits that collect keeps to at this relay and its host, what the relay refuses, and what waits for it. `class`: of
/// its last probe.
fn sockets_now(s: &mut Screen<'_>, now: &RelayNow, class: Option<Class>, style: &Style) {
    let n = |v: i64| count(style, unsigned(v));
    let size = |v: Option<i64>| or_dash(v, |v| bytes(unsigned(v)));
    let h = &now.host;
    s.row(
        "host",
        &[
            vec![
                h.requests_per_minute_max.map_or_else(
                    || format!("requests today {}", n(h.requests_today)),
                    |max| {
                        let today = n(h.requests_today);
                        format!("requests today {today} (at most {max} a minute)")
                    },
                ),
                format!("refusals today {}", n(h.refusals_today)),
                h.paused_until_ms.map_or_else(
                    || "no pause".to_owned(),
                    |until| format!("paused until {} UTC", second(until)),
                ),
            ],
            [
                Some(format!(
                    "new connections left {} of {} ({})",
                    h.relay_connections_left,
                    h.relay_connections_max,
                    match (h.host_connections_left, h.host_connections_max) {
                        (Some(left), Some(max)) => format!("host {left} of {max}"),
                        _ => "your own host: no limit".to_owned(),
                    }
                )),
                h.next_connection_ms
                    .map(|t| format!("the next at {} UTC", second(t))),
            ]
            .into_iter()
            .flatten()
            .collect(),
        ],
    );
    let of = |result: &str| {
        let checks = now.spot_checks_today.as_ref();
        checks.and_then(|c| c.get(result)).copied().unwrap_or(0)
    };
    s.row(
        "spot checks",
        &[vec![
            format!("today {} passed", count(style, of("passed"))),
            format!("{} failed", count(style, of("failed"))),
            format!("{} not checkable", count(style, of("not_checkable"))),
        ]],
    );
    s.row(
        "serves",
        &[vec![
            match now.broad_filters_refused {
                None if class.is_some() => "broad filters not known: no event yet",
                None => "broad filters not probed",
                Some(false) => "broad filters served",
                // docs/spec/collect.md#set-proof
                Some(true) if class == Some(Class::Nip77) => {
                    "read by its sets, never shown whole: it refuses broad filters"
                }
                Some(true) => "broad filters refused",
            }
            .to_owned(),
            now.depth_limit.map_or_else(
                || "no depth limit found".to_owned(),
                // `created_at` is in seconds.
                |limit| {
                    format!(
                        "no history before {} UTC",
                        second(limit.saturating_mul(1000))
                    )
                },
            ),
        ]],
    );
    let invalid: Vec<String> = match &now.invalid {
        None => vec![DASH.to_owned()],
        Some(v) => v
            .as_object()
            .into_iter()
            .flatten()
            .map(|(reason, n)| format!("{} {}", inert(reason), inert(&n.to_string())))
            .collect(),
    };
    s.row(
        "invalid",
        &[if invalid.is_empty() {
            vec!["none today".to_owned()]
        } else {
            invalid
        }],
    );
    s.row(
        "silence",
        &[vec![or_dash(now.silence_closes, |closed| {
            counted(
                style,
                unsigned(closed),
                "request closed after 30 s today",
                "requests closed after 30 s today",
            )
        })]],
    );
    s.row(
        "reading",
        &[vec![
            format!(
                "bucket {}",
                or_dash(now.bucket, |b| count(style, whole(f64::from(b))))
            ),
            format!(
                "read pauses today {}",
                or_dash(now.read_pause_ms, |p| duration(unsigned(p)))
            ),
            format!("{} of credit in flight", size(now.credit_bytes)),
        ]],
    );
    s.row(
        "cold",
        &[vec![
            format!(
                "{} (live and history at most {} each)",
                size(now.cold_bytes),
                or_dash(now.cold_per_relay_bytes, bytes)
            ),
            format!(
                "oldest unconfirmed {}",
                now.pinned_ms
                    .map_or_else(|| "none".to_owned(), |t| format!("{} UTC", second(t)))
            ),
        ]],
    );
    s.row(
        "wanted",
        &[vec![format!(
            "{} ids",
            or_dash(now.wanted, |ids| n(ids.into()))
        )]],
    );
    s.row("written", &[vec![format!("{} UTC", second(now.at_ms))]]);
}

/// A count of PostgreSQL, which has no unsigned type; none is below 0.
fn unsigned(v: impl TryInto<u64>) -> u64 {
    v.try_into().unwrap_or(0)
}

/// The values of the lines of `core::relay_lines`, as every other line of this view has them.
fn form(style: &Style) -> relay_lines::Form {
    relay_lines::Form {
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

/// `14:05 UTC · open 187 ms ok · v4`, its phases, then `read 243 ms ok`; `None` before the first check.
fn latest(style: &Style, doc: &RelayDoc) -> Option<Vec<Vec<String>>> {
    let (open, read) = (doc.latest.open.as_ref(), doc.latest.read.as_ref());
    let at = open.map(|o| o.at_ms).or(read.map(|r| r.at_ms))?;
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
    Some(lines)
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
                or_dash(x.t_from.zip(x.t_to), |(from, to)| {
                    format!("{} → {}", created(from), created(to))
                }),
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
    let row = |value: String, numbers: [Option<u64>; 3]| -> Vec<String> {
        let numbers = numbers.map(|n| or_dash(n, |n| count(style, n)));
        std::iter::once(value).chain(numbers).collect()
    };
    let items = doc.items.iter().map(|i| {
        let value = or_dash(i.value.as_ref(), |v| inert(v));
        row(value, [Some(i.relays), i.addresses, i.addresses_cdn])
    });
    let total = [Some(doc.total), doc.addresses, doc.addresses_cdn];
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
