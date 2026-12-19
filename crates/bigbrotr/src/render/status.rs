//! `bigbrotr status` (docs/spec/cli.md#status): the verdict, the setup gaps, then what each role does, disk, memory,
//! backup, alerts and where they go, every value a field of `bigbrotr.status/1`. Ages are counted to `as_of_ms`, so
//! the text depends on the document alone.

use std::fmt::Write;

use bigbrotr_core::doc::{
    Alert, CensusStatus, CollectStatus, Delivery, MaintainStatus, MemoryUse, RoleState, StatusDoc,
};

use super::form::{DASH, DOT, between, count, labelled, minute, or_dash, percent, span, word};
use super::inert::inert_line;
use crate::cli::Style;

/// The column of the line labels, and of the role states after them.
const LABEL: usize = 10;

/// The text of `status`; `-q`: the verdict line alone.
#[cfg_attr(not(test), expect(dead_code, reason = "status (#637) prints it"))]
pub(crate) fn status(doc: &StatusDoc, style: &Style) -> String {
    let mut s = String::new();
    let sep = if style.tty { DOT } else { "\t" };
    let row = |s: &mut String, label: &str, parts: &[String]| {
        labelled(s, style, LABEL, label, &parts.join(sep));
    };
    row(&mut s, "verdict", &verdict(doc));
    if style.quiet {
        return s;
    }
    match &doc.setup {
        Some(gaps) if gaps.is_empty() => {}
        Some(gaps) => {
            let words: Vec<String> = gaps
                .iter()
                .map(|g| format!("{} {}", word(&g.id), word(&g.state)))
                .collect();
            row(&mut s, "setup", &words);
        }
        None => row(&mut s, "setup", &[DASH.to_owned()]),
    }
    let _ = writeln!(s, "{}", version(doc).join(sep));
    if let Some(c) = &doc.roles.collect {
        collect(&mut s, style, doc, c);
    }
    if let Some(c) = &doc.roles.census {
        role(&mut s, style, "census", c.state, &census(style, doc, c));
    }
    if let Some(m) = &doc.roles.maintain {
        role(&mut s, style, "maintain", m.state, &maintain(doc, m));
    }
    row(&mut s, "disk", &disk(doc));
    let m = &doc.memory;
    row(
        &mut s,
        "memory",
        &[
            format!("collect {}", memory(&m.collect)),
            format!("clickhouse {}", memory(&m.clickhouse)),
            format!("postgres {}", memory(&m.postgres)),
        ],
    );
    row(&mut s, "backup", &backup(style, doc));
    alerts(&mut s, style, "alerts", doc.alerts.as_deref());
    if let Some(w) = doc.warnings.as_deref().filter(|w| !w.is_empty()) {
        alerts(&mut s, style, "warnings", Some(w));
    }
    row(&mut s, "notify", &notify(style, doc));
    s
}

/// `warn · BackupLate: last backup 31 h ago · fix: bigbrotr backup run`: the state, the reason with the value of
/// the alert or warning of that name, and its fix.
fn verdict(doc: &StatusDoc) -> Vec<String> {
    let v = &doc.verdict;
    let mut parts = vec![word(&v.state)];
    if let Some(reason) = &v.reason {
        let value = doc
            .alerts
            .iter()
            .chain(doc.warnings.iter())
            .flatten()
            .find(|a| &a.name == reason)
            .map(|a| a.value.as_str())
            .filter(|v| !v.is_empty());
        parts.push(match value {
            Some(value) => format!("{}: {}", inert_line(reason), inert_line(value)),
            None => inert_line(reason),
        });
    }
    if !v.fix.is_empty() {
        parts.push(format!("fix: {}", inert_line(&v.fix.join("; "))));
    }
    parts
}

/// `bigbrotr 0.5.0 · config 5e1d07c2 applied · generated files current · up 6 d 3 h · schema ch 0014 pg 0009`.
fn version(doc: &StatusDoc) -> Vec<String> {
    let applied = match doc.config_applied {
        Some(true) => " applied",
        Some(false) => " not applied",
        None => "",
    };
    let mut parts = vec![
        format!("bigbrotr {}", inert_line(&doc.bigbrotr)),
        format!(
            "config {}{applied}",
            doc.config_hash
                .as_deref()
                .map_or_else(|| DASH.to_owned(), inert_line)
        ),
        format!(
            "generated files {}",
            match doc.generated_current {
                Some(true) => "current",
                Some(false) => "stale",
                None => DASH,
            }
        ),
    ];
    let r = &doc.roles;
    let started = [
        r.collect.as_ref().map(|c| c.since_ms),
        r.census.as_ref().map(|c| c.since_ms),
        r.maintain.as_ref().map(|m| m.since_ms),
        r.serve.as_ref().map(|s| s.since_ms),
    ]
    .into_iter()
    .flatten()
    .min();
    if let Some(since) = started {
        parts.push(format!("up {}", between(since, doc.as_of_ms)));
    }
    let v = |n: Option<u32>| or_dash(n, |n| format!("{n:04}"));
    parts.push(format!(
        "schema ch {} pg {}",
        v(doc.schema.clickhouse),
        v(doc.schema.postgres)
    ));
    parts
}

/// A role line: its label, its state in a column of its own, then its numbers.
fn role(s: &mut String, style: &Style, label: &str, state: RoleState, parts: &[String]) {
    let state = word(&state);
    if style.tty {
        let _ = writeln!(s, "{label:<LABEL$}{state:<LABEL$}{}", parts.join(DOT));
    } else {
        let _ = writeln!(s, "{label}\t{state}\t{}", parts.join("\t"));
    }
}

/// A line under a role, indented by one column on a terminal.
fn sub(s: &mut String, style: &Style, label: &str, parts: &[String]) {
    if style.tty {
        let _ = writeln!(s, "{:<LABEL$}{label:<LABEL$}{}", "", parts.join(DOT));
    } else {
        let _ = writeln!(s, "{label}\t{}", parts.join("\t"));
    }
}

/// The collect lines: relays, ingest, lag, history and the governor (docs/spec/cli.md#status).
fn collect(s: &mut String, style: &Style, doc: &StatusDoc, c: &CollectStatus) {
    let r = &c.relays;
    let n = |v: u32| count(style, v.into());
    let first = [
        format!("{} relays live", n(r.live)),
        format!("{} beyond the live budget", n(r.beyond_live_budget)),
        format!("{} connecting", n(r.connecting)),
    ];
    let second = [
        format!("{} backoff", n(r.backoff)),
        format!("{} paused (rate limit)", n(r.paused)),
        format!("{} refuse this installation", n(r.refusing)),
    ];
    if style.tty {
        role(s, style, "collect", c.state, &first);
        let _ = writeln!(s, "{:<w$}{}", "", second.join(DOT), w = 2 * LABEL);
    } else {
        let all: Vec<String> = first.into_iter().chain(second).collect();
        role(s, style, "collect", c.state, &all);
    }
    if c.state == RoleState::Stale {
        sub(
            s,
            style,
            "stale",
            &[format!(
                "last heartbeat {} ago: the lines below are its last state",
                span(c.heartbeat_age_s.saturating_mul(1000))
            )],
        );
    }
    let i = &c.ingest;
    sub(
        s,
        style,
        "ingest",
        &[
            format!("{:.1} events/s new", i.events_per_s),
            format!("{:.0} copies/s", i.copies_per_s),
            format!("copies resolved in RAM {}", percent(i.dedupe_hit_ratio)),
            format!("repeated bodies {:.2} %", i.repeated_bodies_ratio * 100.0),
        ],
    );
    let lag = &doc.lag;
    let share = lag
        .chain_s
        .zip(lag.epoch_s.filter(|e| *e > 0.0))
        .map(|(c, e)| c / e * 100.0);
    sub(
        s,
        style,
        "lag",
        &[
            format!(
                "live p95 {}",
                or_dash(lag.live_p95_s, |v| format!("{v:.1} s"))
            ),
            format!(
                "chain {} of the {} epoch ({})",
                or_dash(lag.chain_s, |v| format!("{v:.2} s")),
                or_dash(lag.epoch_s, |v| format!("{v} s")),
                or_dash(share, |v| format!("{v:.0} %"))
            ),
        ],
    );
    sub(
        s,
        style,
        "history",
        &[format!(
            "{} of {} relays done",
            n(r.history_done),
            n(r.history)
        )],
    );
    let g = &c.governor;
    sub(
        s,
        style,
        "governor",
        &[
            format!(
                "credit {}",
                or_dash(g.credit_ratio, |r| format!("{:.0} %", r * 100.0))
            ),
            format!("parts max {}", or_dash(g.parts_max, n)),
            format!(
                "merges {}",
                or_dash(g.merge_pool_ratio, |m| format!("{m:.2}"))
            ),
            format!("wanted {}", count(style, g.wanted)),
        ],
    );
}

/// `last check 12 min ago · 1,812 active on 1,240 addresses and 61 CDN addresses: up 1,641 · flaky 41 · …`: the
/// active relays are the health words and the refusing ones (docs/spec/census.md#refusals).
fn census(style: &Style, doc: &StatusDoc, c: &CensusStatus) -> Vec<String> {
    let r = &c.relays;
    let n = |v: u32| count(style, v.into());
    let active = [r.up, r.flaky, r.down, r.unknown, r.refusing]
        .iter()
        .map(|v| u64::from(*v))
        .sum::<u64>();
    let mut parts = vec![
        c.last_check_ms.map_or_else(
            || "no check yet".to_owned(),
            |t| format!("last check {} ago", between(t, doc.as_of_ms)),
        ),
        format!(
            "{} active on {} addresses and {} CDN addresses: up {}",
            count(style, active),
            n(r.addresses),
            n(r.addresses_cdn),
            n(r.up)
        ),
        format!("flaky {}", n(r.flaky)),
        format!("down {}", n(r.down)),
    ];
    if r.unknown > 0 {
        parts.push(format!("unknown {}", n(r.unknown)));
    }
    parts.push(format!("refuse {}", n(r.refusing)));
    parts
}

/// `next: backup in 2 h 10 min · verify step in 2 h 40 min`.
fn maintain(doc: &StatusDoc, m: &MaintainStatus) -> Vec<String> {
    if m.next.is_empty() {
        return vec!["next: nothing planned".to_owned()];
    }
    m.next
        .iter()
        .enumerate()
        .map(|(i, job)| {
            let name = match job.job.as_str() {
                "backup_verify" => "verify step".to_owned(),
                other => inert_line(&other.replace('_', " ")),
            };
            let when = if job.at_ms <= doc.as_of_ms {
                "due now".to_owned()
            } else {
                format!("in {}", between(doc.as_of_ms, job.at_ms))
            };
            let head = if i == 0 { "next: " } else { "" };
            format!("{head}{name} {when}")
        })
        .collect()
}

/// TB with two decimals from 1 TB, whole GB from 10 GB, GB with one decimal from 1 GB, else whole MB: `3.19 TB`,
/// `412 GB`, `2.4 GB`, `41 MB`.
fn disk_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000_000 {
        let hundredths = (bytes + 5_000_000_000) / 10_000_000_000;
        format!("{}.{:02} TB", hundredths / 100, hundredths % 100)
    } else if bytes >= 10_000_000_000 {
        format!("{} GB", (bytes + 500_000_000) / 1_000_000_000)
    } else if bytes >= 1_000_000_000 {
        format!("{} GB", gb(bytes, 1))
    } else {
        format!("{} MB", (bytes + 500_000) / 1_000_000)
    }
}

/// GB with one or two decimals.
fn gb(bytes: u64, decimals: u32) -> String {
    let unit = 10u64.pow(9 - decimals);
    let n = (bytes + unit / 2) / unit;
    let scale = 10u64.pow(decimals);
    if decimals == 1 {
        format!("{}.{}", n / scale, n % scale)
    } else {
        format!("{}.{:02}", n / scale, n % scale)
    }
}

/// `clickhouse 412 GB · 3.19 TB free · history guard at 52 GB free: about 6 years at +1.4 GB/day`; the growth is
/// the free space above the guard over the days left.
fn disk(doc: &StatusDoc) -> Vec<String> {
    let d = &doc.disk;
    let guard = format!("history guard at {} free", disk_size(d.history_stop_bytes));
    let left = match d.days_to_history_stop {
        None => format!("{guard}: growth of the last 7 days not known yet"),
        Some(0) => format!("{guard}: reached"),
        Some(days) => {
            let growth = d.free_bytes.saturating_sub(d.history_stop_bytes) / u64::from(days);
            format!(
                "{guard}: about {} at +{} GB/day",
                days_words(days),
                gb(growth, 1)
            )
        }
    };
    vec![
        format!("clickhouse {}", disk_size(d.used_bytes)),
        format!("{} free", disk_size(d.free_bytes)),
        left,
    ]
}

/// Days left in the largest unit that keeps a whole number: `40 days`, `5 months`, `6 years`.
fn days_words(days: u32) -> String {
    let d = u64::from(days);
    let (n, unit) = if d < 90 {
        (d, "day")
    } else if d < 730 {
        ((d * 100 + 1522) / 3044, "month")
    } else {
        ((d * 100 + 18262) / 36525, "year")
    };
    if n == 1 {
        format!("1 {unit}")
    } else {
        format!("{n} {unit}s")
    }
}

/// `2.1 / 2.48 GB`: the reading with one decimal, the limit with two.
fn memory(m: &MemoryUse) -> String {
    format!(
        "{} / {} GB",
        or_dash(m.used_bytes, |u| gb(u, 1)),
        gb(m.limit_bytes, 2)
    )
}

/// `s3 · last ok 31 h ago ! · verified 41 of 112 partitions this cycle · last failure none`; `!` while `BackupLate`
/// fires.
fn backup(style: &Style, doc: &StatusDoc) -> Vec<String> {
    let Some(b) = &doc.backup else {
        return vec![DASH.to_owned()];
    };
    let Some(target) = &b.target else {
        return vec!["no target".to_owned()];
    };
    let late = doc.alerts.iter().flatten().any(|a| a.name == "BackupLate");
    let last = b.last_ok_ms.map_or_else(
        || "last ok never".to_owned(),
        |t| format!("last ok {} ago", between(t, doc.as_of_ms)),
    );
    let v = &b.verify;
    vec![
        inert_line(target),
        if late {
            format!("{last} {}", style.attention())
        } else {
            last
        },
        format!(
            "verified {} of {} partitions this cycle",
            count(style, v.cycle_done.into()),
            count(style, v.cycle_total.into())
        ),
        format!(
            "last failure {}",
            v.last_failure_ms
                .map_or_else(|| "none".to_owned(), |t| format!("{} UTC", minute(t)))
        ),
    ]
}

/// One line per firing alert: `BackupLate since 2027-05-11 09:52 UTC · fix: … · bigbrotr.com/docs/…`.
fn alerts(s: &mut String, style: &Style, label: &str, list: Option<&[Alert]>) {
    let sep = if style.tty { DOT } else { "\t" };
    let Some(list) = list else {
        labelled(s, style, LABEL, label, DASH);
        return;
    };
    if list.is_empty() {
        labelled(s, style, LABEL, label, "none");
    }
    for (i, a) in list.iter().enumerate() {
        let mut parts = vec![format!(
            "{} since {} UTC",
            inert_line(&a.name),
            minute(a.since_ms)
        )];
        if !a.fix.is_empty() {
            parts.push(format!("fix: {}", inert_line(&a.fix.join("; "))));
        }
        parts.push(inert_line(a.doc.strip_prefix("https://").unwrap_or(&a.doc)));
        let head = if i == 0 || !style.tty { label } else { "" };
        labelled(s, style, LABEL, head, &parts.join(sep));
    }
}

/// `on · last alert sent 2027-05-11 09:52 UTC ✓ · heartbeat off`: never a URL (docs/spec/deploy.md#monitoring).
fn notify(style: &Style, doc: &StatusDoc) -> Vec<String> {
    let mut parts = Vec::new();
    let mut target = |name: &str, what: &str, d: Option<&Delivery>| {
        let state = match d {
            None => DASH,
            Some(d) if d.on => "on",
            Some(_) => "off",
        };
        parts.push(format!("{name}{state}"));
        let Some(d) = d.filter(|d| d.on) else {
            return;
        };
        parts.push(match (d.last_sent_ms, &d.last_error) {
            (_, Some(e)) => format!("{what} failed {}: {}", style.fail(), inert_line(e)),
            (Some(t), None) => format!("{what} sent {} UTC {}", minute(t), style.ok()),
            (None, None) => "nothing sent yet".to_owned(),
        });
    };
    target("", "last alert", doc.notify.as_ref());
    target("heartbeat ", "last heartbeat", doc.heartbeat.as_ref());
    parts
}
