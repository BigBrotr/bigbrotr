//! `bigbrotr status relay <relay>` (docs/spec/flow.md#status): what the sockets of one relay do now, one group of facts
//! on a line.

use super::super::form::{DASH, bytes, count, counted, instant_s, or_dash, percent, second, whole};
use super::super::inert::inert;
use super::super::mark::Mark;
use super::super::screen::Screen;
use super::collect::duration;
use crate::cli::Style;
use crate::status::{HostDoc, RelayDoc};

/// The column of the text, after an indent of two spaces.
const TEXT: usize = 12;

pub(crate) fn relay(doc: &RelayDoc, style: &Style) -> String {
    let mut s = Screen::new(style, TEXT);
    let n = |v: Option<i32>| or_dash(v, |v| count(style, u64::try_from(v).unwrap_or(0)));
    let b = |v: Option<i64>| or_dash(v, |v| bytes(u64::try_from(v).unwrap_or(0)));
    let class = doc
        .class
        .as_deref()
        .map_or_else(|| "not probed".to_owned(), inert);
    s.name(
        &inert(&doc.url),
        &[format!("relay {}", doc.relay_id), class],
    );
    let mark = match doc.socket.as_str() {
        "connected" | "revisit" => Mark::Full,
        "backoff" | "refused" => Mark::Ring,
        _ => Mark::Dotted,
    };
    let socket = [mark.show(style), inert(&doc.socket)]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut line = vec![socket];
    if doc.attempts > 0 {
        let attempts = u64::try_from(doc.attempts).unwrap_or(0);
        line.push(counted(
            style,
            attempts,
            "attempt failed",
            "attempts failed",
        ));
    }
    line.extend(
        doc.next_attempt_ms
            .map(|t| format!("next attempt {}", instant_s(t))),
    );
    row(
        &mut s,
        style,
        "socket",
        &[
            line,
            doc.last_error
                .iter()
                .map(|e| format!("last error: {}", inert(e)))
                .collect(),
        ],
    );
    if mark == Mark::Ring {
        // The number: a URL can hold what a shell reads as more than text.
        s.fix(TEXT, &[format!("bigbrotr relay show {}", doc.relay_id)]);
    }
    row(
        &mut s,
        style,
        "live",
        &[
            vec![
                format!(
                    "{} events/s",
                    or_dash(doc.live_rate, |r| count(style, whole(f64::from(r))))
                ),
                format!(
                    "bucket {}",
                    or_dash(doc.bucket, |b| count(style, whole(f64::from(b))))
                ),
                format!(
                    "read pauses today {}",
                    or_dash(doc.read_pause_ms, |p| duration(
                        u64::try_from(p).unwrap_or(0)
                    ))
                ),
            ],
            vec![format!(
                "asks {}",
                or_dash(doc.live_filter.as_deref(), asks)
            )],
        ],
    );
    row(
        &mut s,
        style,
        "history",
        &[vec![
            format!("{} of credit in flight", b(doc.credit_bytes)),
            format!("{} served today", b(doc.served_today_bytes)),
        ]],
    );
    row(&mut s, style, "host", &host(&doc.host, style));
    row(&mut s, style, "checks", &checks(doc, style));
    row(
        &mut s,
        style,
        "cold",
        &[vec![
            format!(
                "{} of {}",
                b(doc.cold_bytes),
                bytes(doc.cold_per_relay_bytes)
            ),
            format!(
                "oldest unconfirmed {}",
                doc.pinned_ms.map_or_else(|| "none".to_owned(), instant_s)
            ),
        ]],
    );
    row(
        &mut s,
        style,
        "wanted",
        &[vec![format!("{} ids", n(doc.wanted))]],
    );
    let invalid: Vec<String> = match &doc.invalid {
        None => vec![DASH.to_owned()],
        Some(v) => v
            .as_object()
            .into_iter()
            .flatten()
            .map(|(reason, n)| format!("{} {}", inert(reason), inert(&n.to_string())))
            .collect(),
    };
    row(
        &mut s,
        style,
        "invalid",
        &[if invalid.is_empty() {
            vec!["none today".to_owned()]
        } else {
            invalid
        }],
    );
    row(
        &mut s,
        style,
        "silence",
        &[vec![or_dash(doc.silence_closes, |closed| {
            counted(
                style,
                u64::try_from(closed).unwrap_or(0),
                "request closed after 30 s today",
                "requests closed after 30 s today",
            )
        })]],
    );
    row(
        &mut s,
        style,
        "no other",
        &match doc.seen_on_no_other {
            Some(share) => vec![
                vec![format!(
                    "{} of the bodies that live made new in the last 24 h",
                    percent(f64::from(share))
                )],
                vec!["came from no other relay".to_owned()],
            ],
            None => vec![vec![
                "not measured: collect does not ask this relay, or its sample holds fewer than 1,000 ids"
                    .to_owned(),
            ]],
        },
    );
    row(&mut s, style, "written", &[vec![instant_s(doc.at_ms)]]);
    s.end()
}

/// What live asks of the relay, by the word of `live_filter` (docs/spec/collect.md#live-filter).
fn asks(filter: &str) -> String {
    match filter {
        "kept" => "the kinds of the configuration".to_owned(),
        "known" => "the known kinds".to_owned(),
        "public" => "the known kinds but the private ones".to_owned(),
        "all" => "all kinds".to_owned(),
        other => inert(other),
    }
}

/// The host line: the requests of all roles and the CLI, the new connections of this hour against the budget of the
/// relay and of its host, the refusals and the pause.
fn host(h: &HostDoc, style: &Style) -> [Vec<String>; 2] {
    let n = |v: i64| count(style, u64::try_from(v).unwrap_or(0));
    [
        vec![
            format!(
                "requests today {} (at most {} a minute)",
                n(h.requests_today),
                h.requests_per_minute_max
            ),
            format!("refusals today {}", n(h.refusals_today)),
            h.paused_until_ms.map_or_else(
                || "no pause".to_owned(),
                |until| format!("paused until {}", instant_s(until)),
            ),
        ],
        vec![format!(
            "new connections this hour {} of {} (host {} of {})",
            n(h.relay_connections_hour),
            h.relay_connections_hour_max,
            n(h.host_connections_hour),
            h.host_connections_hour_max
        )],
    ]
}

/// The checks line: the spot checks of the day by result, then what the relay refuses.
fn checks(doc: &RelayDoc, style: &Style) -> [Vec<String>; 2] {
    let of = |result: &str| {
        let checks = doc.spot_checks_today.as_ref();
        checks.and_then(|c| c.get(result)).copied().unwrap_or(0)
    };
    let mut spot = vec![
        format!("spot checks today {} passed", count(style, of("passed"))),
        format!("{} failed", count(style, of("failed"))),
    ];
    let open = of("not_checkable");
    if open > 0 {
        spot.push(format!("{} not checkable", count(style, open)));
    }
    let broad = match doc.broad_filters_refused {
        None => "broad filters not probed",
        Some(false) => "broad filters served",
        Some(true) => "broad filters refused",
    };
    let depth = doc.depth_limit.map_or_else(
        || "no depth limit".to_owned(),
        // `created_at` is in seconds.
        |limit| {
            format!(
                "no history before {} UTC",
                second(limit.saturating_mul(1000))
            )
        },
    );
    [spot, vec![broad.to_owned(), depth]]
}

fn row(s: &mut Screen<'_>, style: &Style, label: &str, groups: &[Vec<String>]) {
    let label = if style.tty {
        format!("  {label}")
    } else {
        label.to_owned()
    };
    s.row(&label, groups);
}
