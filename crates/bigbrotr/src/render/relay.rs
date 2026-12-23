//! The relay commands (docs/spec/cli.md#relay): `relay list` from `bigbrotr.relays/1`, `relay show` from
//! `bigbrotr.relay/1`, and the pages of its sessions and checks. The lines of v0.4 and v0.5 (`collection`,
//! `removals`, `nip11`, `ssl`, `dns · http`, the write check) come with the stages that fill their fields.

use std::fmt::Write;

use bigbrotr_census::refusal;
use bigbrotr_core::doc::{
    CheckStatus, ChecksDoc, Health, OpenCheck, ReadCheck, RelayDoc, RelayState, RelaysDoc,
    SessionsDoc,
};
use bigbrotr_core::relay_state::Words;

use super::form::thousands;
use super::form::{
    DOT, Listing, between, clock, count, day, hour_minute, labelled, minute, on_addresses, or_dash,
    percent, second, secs_ms, window, word,
};
use super::inert::{inert, inert_cut, inert_line};
use crate::cli::Style;

/// The widest URL in the column of a table on a terminal; the view of one relay cuts it at `LINE_CHARS`.
const URL_CHARS: usize = 60;

/// The column of the line labels of `relay show`.
const LABEL: usize = 12;

/// A URL of a relay as stored: whole in a pipe and in `-q`, cut to the column on a terminal.
fn url(style: &Style, url: &str) -> String {
    if style.tty {
        inert_cut(url, URL_CHARS)
    } else {
        inert(url)
    }
}

/// `relay list`: one row per relay, then `… N more`, the footer of `matching` and `counts`, and what the two columns
/// of the statistics mean once they hold values. `-q`: the URLs; in a pipe: the rows alone.
pub(crate) fn relays(doc: &RelaysDoc, style: &Style, listing: &mut Listing) -> String {
    let mut s = String::new();
    if style.quiet {
        for r in &doc.items {
            let _ = writeln!(s, "{}", inert(&r.url));
        }
        return s;
    }
    let month = doc.items.iter().find_map(|r| r.seen_on_no_other.as_ref());
    let no_other = match month {
        Some(m) if m.low_coverage == Some(true) => {
            format!("ON NO OTHER {} (low coverage)", inert_line(&m.month))
        }
        Some(m) => format!("ON NO OTHER {}", inert_line(&m.month)),
        None => "ON NO OTHER".to_owned(),
    };
    let rows: Vec<Vec<String>> = doc
        .items
        .iter()
        .map(|r| {
            vec![
                url(style, &r.url),
                word(&r.state),
                word(&r.health),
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
    let header = [
        "URL", "STATE", "HEALTH", "CLASS", "OPEN P50", "SEEN 30D", &no_other,
    ];
    listing.rows(&mut s, style, &header, &[5], &rows);
    if !style.tty || listing.more {
        return s;
    }
    let shown = u64::try_from(doc.items.len()).unwrap_or(u64::MAX);
    if !listing.all && doc.matching > shown {
        let _ = writeln!(s, "… {} more", thousands(doc.matching - shown));
    }
    let c = &doc.counts;
    let _ = writeln!(
        s,
        "{} matching · collected {} {} · known {} · paused (rate limit) {} · refuse this installation {} · \
         candidates {} (--candidates) · aliases {} (--aliases)",
        thousands(doc.matching),
        thousands(c.collected),
        on_addresses(style, c.addresses.collected, c.addresses.collected_cdn),
        thousands(c.known),
        thousands(c.paused),
        thousands(c.refusing),
        thousands(c.candidates),
        thousands(c.aliases),
    );
    if doc.items.iter().any(|r| r.events_30d.is_some()) {
        let _ = writeln!(
            s,
            "seen 30d: events of the last 30 days seen by this installation on the relay."
        );
    }
    if let Some(m) = month {
        let _ = writeln!(
            s,
            "on no other: events of {} seen on this relay and on no other collected relay, restricted kinds\n\
             left out, as a share of its events that month; \"of {} covering\" is relays_covered, the collected\n\
             relays that covered the month and could have held its events (statistics.md#coverage).",
            inert_line(&m.month),
            or_dash(m.relays_covered, thousands)
        );
    }
    s
}

/// `relay show`: the header, then one labelled line per fact of `bigbrotr.relay/1` that v0.3 fills
/// (docs/spec/cli.md#relay, the table of lines).
pub(crate) fn relay(doc: &RelayDoc, style: &Style) -> String {
    let mut s = String::new();
    let sep = if style.tty { DOT } else { "\t" };
    let line = |s: &mut String, label: &str, parts: &[String]| {
        labelled(s, style, LABEL, label, &parts.join(sep));
    };
    let _ = writeln!(s, "{}", header(doc).join(sep));
    line(
        &mut s,
        "discovered",
        &[
            format!("{} UTC", second(doc.discovered.at_ms)),
            format!("source {}", inert_line(&doc.discovered.source)),
        ],
    );
    if !doc.aliases.is_empty() {
        // One line on a terminal, cut as one; in a pipe each alias is a field of its own.
        let list = if style.tty {
            inert_line(&doc.aliases.join(DOT))
        } else {
            let each: Vec<String> = doc.aliases.iter().map(|a| inert(a)).collect();
            each.join("\t")
        };
        line(
            &mut s,
            "aliases",
            &[format!("{list} (their sightings count here)")],
        );
    }
    if let Some(twin) = &doc.twin {
        line(
            &mut s,
            "twin",
            &[format!("same host also as {}", inert_line(twin))],
        );
    }
    let form = form(style);
    if let Some(text) = refusal::refused(&doc.refused, &form) {
        line(&mut s, "refused", &[text]);
    }
    if let Some(text) = refusal::limited(&doc.limited, &form) {
        line(&mut s, "limited", &[text]);
    }
    if let Some(text) = doc.pace.as_ref().and_then(|p| refusal::pace(p, &form)) {
        line(&mut s, "pace", &[text]);
    }
    line(
        &mut s,
        "live",
        &match &doc.live {
            None => vec!["not collected".to_owned()],
            Some(l) => vec![
                format!("socket {}", inert_line(&l.socket)),
                format!(
                    "sockets live {}, history {}",
                    l.sockets.live, l.sockets.history
                ),
                match (l.session, l.since_ms) {
                    (Some(id), Some(t)) => {
                        format!("session {} open since {} UTC", count(style, id), second(t))
                    }
                    (Some(id), None) => format!("session {} open", count(style, id)),
                    _ => "no live session".to_owned(),
                },
            ],
        },
    );
    let c = &doc.received;
    line(
        &mut s,
        "received",
        &[
            format!(
                "{} in the sessions of the last 24 h",
                count(style, c.last_24h)
            ),
            format!("{} in all sessions", count(style, c.total)),
            format!("{} rejected", count(style, c.rejected)),
        ],
    );
    if let Some(h) = doc.collection.as_ref().and_then(|c| c.history.as_ref()) {
        line(
            &mut s,
            "history",
            &[
                format!("from {}", or_dash(h.t_from, |t| day(secs_ms(t)))),
                format!(
                    "{} of the window covered by ok sessions",
                    percent(h.covered_share)
                ),
                format!("last history session {}", word(&h.last_status)),
            ],
        );
    }
    line(&mut s, "checks", &checks_line(style, doc));
    let l = &doc.latency;
    line(
        &mut s,
        "latency",
        &[
            format!(
                "{} median from this installation: open {}",
                window(&l.last),
                or_dash(l.open_p50_ms, |ms| format!("{ms} ms"))
            ),
            format!(
                "read {} ({} checks)",
                or_dash(l.read_p50_ms, |ms| format!("{ms} ms")),
                count(style, l.checks)
            ),
        ],
    );
    let o = &doc.open_success;
    line(
        &mut s,
        "rounds",
        &[
            format!("{}: {} ok", window(&o.last), count(style, o.ok)),
            format!("{} limited", count(style, o.limited)),
            format!("{} refused", count(style, o.refused)),
            format!(
                "{} unknown of {}",
                count(style, o.unknown),
                count(style, o.attempted)
            ),
        ],
    );
    let alerts: Vec<String> = doc
        .alerts
        .iter()
        .map(|a| {
            format!(
                "{} since {} UTC: {}",
                inert_line(&a.name),
                minute(a.since_ms),
                inert_line(&a.value)
            )
        })
        .collect();
    if alerts.is_empty() {
        line(&mut s, "alerts", &["none".to_owned()]);
    } else {
        line(&mut s, "alerts", &alerts);
    }
    s
}

/// `wss://relay.example.com · clearnet · state active · health up · class nip77`. A relay whose run of refused
/// rounds is 7 days or more shows "refuses this installation" in place of its health word; `down` reads
/// "unreachable from this installation"; a `dormant` relay shows its reason (docs/spec/cli.md#relay).
fn header(doc: &RelayDoc) -> Vec<String> {
    let mut parts = vec![
        inert_line(&doc.url),
        format!("relay {}", doc.relay_id),
        word(&doc.network),
    ];
    let refusing = doc.refused.words.is_some_and(Words::refuses);
    match doc.state {
        RelayState::Active => {
            parts.push("state active".to_owned());
            parts.push(match doc.health {
                _ if refusing => refusal::REFUSES.to_owned(),
                Health::Down => "unreachable from this installation".to_owned(),
                h => format!("health {}", word(&h)),
            });
        }
        RelayState::Dormant => {
            let reason = inert_line(&doc.state_reason);
            parts.push(match doc.refused.since_ms {
                Some(t) if doc.state_reason == "refused-30d" => {
                    format!("state dormant ({reason}, refused since {})", day(t))
                }
                _ => format!("state dormant ({reason})"),
            });
            parts.push("re-checked daily".to_owned());
        }
        other => parts.push(format!("state {}", word(&other))),
    }
    if let Some(class) = &doc.class {
        parts.push(format!("class {}", word(class)));
    }
    parts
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
        inert: inert_line,
    }
}

/// `14:05 UTC · open 187 ms ok (dns 18 · tcp 61 · tls 72 · upgrade 54) v4 · read 243 ms ok`.
fn checks_line(style: &Style, doc: &RelayDoc) -> Vec<String> {
    let (open, read) = (doc.latest.open.as_ref(), doc.latest.read.as_ref());
    let Some(at) = open.map(|o| o.at_ms).or(read.map(|r| r.at_ms)) else {
        return vec!["none yet".to_owned()];
    };
    let mut parts = vec![format!("{} UTC", hour_minute(at))];
    if let Some(o) = open {
        parts.push(open_text(style, o));
    }
    if let Some(r) = read {
        parts.push(read_text(r));
    }
    parts
}

/// The result of one check: `187 ms ok`, `fail timeout: no TCP connect in 10 s`.
fn result(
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
            let _ = write!(out, ": {}", inert_line(t));
        }
    }
    out
}

fn open_text(style: &Style, o: &OpenCheck) -> String {
    let mut out = format!(
        "open {}",
        result(
            o.ms,
            o.status,
            o.reason.as_deref(),
            o.reason_text.as_deref()
        )
    );
    let p = &o.phases_ms;
    let phases = [
        ("dns", p.dns),
        ("tcp", p.tcp),
        ("tls", p.tls),
        ("upgrade", p.upgrade),
    ];
    if phases.iter().any(|(_, v)| v.is_some()) {
        let list: Vec<String> = phases
            .iter()
            .map(|(name, v)| format!("{name} {}", or_dash(*v, |ms| ms.to_string())))
            .collect();
        let _ = write!(out, " ({})", list.join(if style.tty { DOT } else { ", " }));
    }
    if let Some(f) = &o.family {
        let _ = write!(out, " {}", inert_line(f));
    }
    out
}

fn read_text(r: &ReadCheck) -> String {
    format!(
        "read {}",
        result(
            r.ms,
            r.status,
            r.reason.as_deref(),
            r.reason_text.as_deref()
        )
    )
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
    let header = [
        "STARTED (UTC)",
        "SESSION",
        "METHOD",
        "ACCESS",
        "WINDOW (created_at, UTC)",
        "FOUND",
        "MISSING",
        "STATUS",
        "TOOK",
    ];
    listing.rows(&mut s, style, &header, &[5, 6], &rows);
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
                (Some(r), Some(t)) => format!("{}: {}", inert_line(r), inert_line(t)),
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
    let header = ["TIME (UTC)", "TYPE", "ROUND", "STATUS", "MS", "REASON"];
    listing.rows(&mut s, style, &header, &[], &rows);
    listing.next(&mut s, style, doc.next.as_ref());
    s
}
