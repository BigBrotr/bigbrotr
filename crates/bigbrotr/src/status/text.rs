//! The text of each variant of `status`, rendered from one `View` (or the `RelayDoc` of `status relay`) and nothing
//! more (docs/spec/cli.md#status, docs/spec/flow.md#status). No value here depends on the time of the reading, so a
//! saved view renders the same text.

use std::fmt::Write;

use bigbrotr_core::doc::{MemoryUse, RoleState};

use super::stages::{
    CHAIN_CALM, CHAIN_HOT, Collect, DEDUPE_FALLBACK, MERGES_CALM, MERGES_HOT, PARTS_CALM,
    PARTS_HOT, PARTS_STOP, WANTED_HOT,
};
use super::{RelayDoc, Variant, View, float, whole};
use crate::cli::Style;
use crate::date::Date;
use crate::render::{size, thousands};

pub(crate) fn status(view: &View, variant: Variant, style: &Style) -> String {
    if style.quiet {
        return verdict(view, style);
    }
    match variant {
        Variant::Lines => lines(view, style),
        Variant::Stages => stages(view, style),
        Variant::Credit => credit(view, style),
        Variant::Disk => disk(view, style),
    }
}

/// Text from outside the binary (relay errors, collect's keys) with control and bidirectional characters as visible
/// escapes (docs/spec/security.md#output).
pub(crate) fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let bidi = matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        if c.is_control() || bidi {
            let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// A line with its label: aligned on a terminal, tab-separated in a pipe.
fn row(s: &mut String, style: &Style, label: &str, text: &str) {
    let _ = if style.tty {
        writeln!(s, "{label:<10}{text}")
    } else {
        writeln!(s, "{label}\t{text}")
    };
}

/// A line under the role line, indented by one column on a terminal.
fn sub(s: &mut String, style: &Style, label: &str, text: &str) {
    let _ = if style.tty {
        writeln!(s, "{:<10}{label:<10}{text}", "")
    } else {
        writeln!(s, "{label}\t{text}")
    };
}

/// A count: separators on a terminal, bare digits in a pipe.
fn n(style: &Style, v: u64) -> String {
    if style.tty {
        thousands(v)
    } else {
        v.to_string()
    }
}

/// A value that `status` did not read, in a line of the default text (docs/spec/api.md#res-status).
const DASH: &str = "—";
/// The same, in a line of `--why`.
const NOT_READ: &str = "not read";

/// `v` by `f`, or `—` when it was not read.
fn or_dash<T>(v: Option<T>, f: impl FnOnce(T) -> String) -> String {
    v.map_or_else(|| DASH.to_owned(), f)
}

/// A ratio as a percent with one decimal.
fn pct(r: f64) -> String {
    format!("{:.1} %", r * 100.0)
}

fn ratio(a: u64, b: u64) -> f64 {
    if b == 0 { 0.0 } else { float(a) / float(b) }
}

/// Bytes for people: MB below 1 GB, with one decimal below 10 MB; else GB or TB.
fn bytes(b: u64) -> String {
    if b < 10_000_000 {
        format!("{:.1} MB", float(b) / 1e6)
    } else if b < 1_000_000_000 {
        format!("{} MB", thousands((b + 500_000) / 1_000_000))
    } else {
        size(b)
    }
}

/// A time of the rows: `YYYY-MM-DD HH:MM:SSZ`, UTC.
fn time(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (day, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    format!(
        "{} {:02}:{:02}:{:02}Z",
        Date::from_days(day),
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// An age or a wait: ms below 1 s, s below 1 min, then min.
fn dur(ms: u64) -> String {
    match ms {
        0..1_000 => format!("{ms} ms"),
        1_000..60_000 => format!("{:.1} s", float(ms) / 1000.0),
        _ => format!("{} m", ms / 60_000),
    }
}

/// Ten cells, one per tenth of `r`.
fn meter(style: &Style, r: f64) -> String {
    let full = usize::try_from(whole(r.clamp(0.0, 1.0) * 10.0)).unwrap_or(10);
    let (on, off) = if style.tty {
        ('▮', '▯')
    } else {
        ('#', '-')
    };
    let cells: String = std::iter::repeat_n(on, full)
        .chain(std::iter::repeat_n(off, 10 - full))
        .collect();
    format!("{cells} {}%", (r * 100.0).round())
}

/// `!` for an input past its threshold, `✓` else.
fn mark(style: &Style, past: bool) -> String {
    if past { style.attention() } else { style.ok() }
}

/// The verdict line, the whole output of `status -q`.
fn verdict(view: &View, style: &Style) -> String {
    let v = &view.doc.verdict;
    let mut text = format!("{:?}", v.state).to_lowercase();
    if let Some(reason) = &v.reason {
        let _ = write!(text, " · {reason}");
    }
    if !v.fix.is_empty() {
        let _ = write!(text, " · fix: {}", v.fix.join("; "));
    }
    let mut s = String::new();
    row(&mut s, style, "verdict", &text);
    s
}

/// The collect lines of v0.2 and the memory line (docs/spec/cli.md#status).
fn lines(view: &View, style: &Style) -> String {
    let mut s = String::new();
    let (Some(role), Some(c)) = (&view.doc.roles.collect, &view.collect) else {
        row(
            &mut s,
            style,
            "collect",
            "no state: no collect has given the governor its tick",
        );
        return s;
    };
    let r = &role.relays;
    let state = match role.state {
        RoleState::Stale => "stale",
        _ => "running",
    };
    let first = format!(
        "{} relays live · {} beyond the live budget · {} connecting",
        n(style, r.live.into()),
        n(style, r.beyond_live_budget.into()),
        n(style, r.connecting.into())
    );
    let second = format!(
        "{} backoff · {} paused (rate limit) · {} refuse this installation",
        n(style, r.backoff.into()),
        n(style, r.paused.into()),
        n(style, r.refusing.into())
    );
    if style.tty {
        let _ = writeln!(s, "{:<10}{state:<10}{first}", "collect");
        let _ = writeln!(s, "{:<20}{second}", "");
    } else {
        let _ = writeln!(s, "collect\t{state}\t{first}\t{second}");
    }
    if role.state == RoleState::Stale {
        sub(
            &mut s,
            style,
            "stale",
            &format!(
                "last tick {}: the lines below are its last state",
                time(c.at_ms)
            ),
        );
    }
    let i = &role.ingest;
    sub(
        &mut s,
        style,
        "ingest",
        &format!(
            "{:.1} events/s new · {:.0} copies/s · copies resolved in RAM {} · repeated bodies {:.2} %",
            i.events_per_s,
            i.copies_per_s,
            pct(i.dedupe_hit_ratio),
            i.repeated_bodies_ratio * 100.0
        ),
    );
    let lag = &view.doc.lag;
    let share = lag
        .chain_s
        .zip(lag.epoch_s)
        .map(|(c, e)| ratio_f(c, e) * 100.0);
    sub(
        &mut s,
        style,
        "lag",
        &format!(
            "live p95 {} · chain {} of the {} epoch ({})",
            or_dash(lag.live_p95_s, |v| format!("{v:.1} s")),
            or_dash(lag.chain_s, |v| format!("{v:.2} s")),
            or_dash(lag.epoch_s, |v| format!("{v} s")),
            or_dash(share, |v| format!("{v:.0} %"))
        ),
    );
    let windows = match (&c.history.open_from, &c.history.open_to) {
        (Some(from), Some(to)) => format!("open windows {} → {}", visible(from), visible(to)),
        _ => "no open window".to_owned(),
    };
    sub(
        &mut s,
        style,
        "history",
        &format!(
            "since {} · {} of {} relays done · {windows}",
            visible(&c.history.since),
            n(style, r.history_done.into()),
            n(style, r.history.into())
        ),
    );
    let g = &role.governor;
    sub(
        &mut s,
        style,
        "governor",
        &format!(
            "credit {} · parts max {} · merges {} · wanted {}",
            or_dash(g.credit_ratio, |r| format!("{:.0} %", r * 100.0)),
            or_dash(g.parts_max, |p| n(style, p.into())),
            or_dash(g.merge_pool_ratio, |m| format!("{m:.2}")),
            n(style, g.wanted)
        ),
    );
    let m = &view.doc.memory;
    let used = |u: &MemoryUse| {
        format!(
            "{} / {}",
            or_dash(u.used_bytes, bytes),
            bytes(u.limit_bytes)
        )
    };
    row(
        &mut s,
        style,
        "memory",
        &format!(
            "collect {} · clickhouse {} · postgres {}",
            used(&m.collect),
            used(&m.clickhouse),
            used(&m.postgres)
        ),
    );
    s
}

fn ratio_f(a: f64, b: f64) -> f64 {
    if b > 0.0 { a / b } else { 0.0 }
}

/// One row of the stage table.
fn cells(s: &mut String, style: &Style, c: [&str; 5]) {
    let _ = if style.tty {
        writeln!(s, "{:<12}{:<17}{:<9}{:<16}{}", c[0], c[1], c[2], c[3], c[4])
    } else {
        writeln!(s, "{}", c.join("\t"))
    };
}

/// `status --stages`: each stage of the flow and the bottleneck (docs/spec/flow.md#status).
fn stages(view: &View, style: &Style) -> String {
    let mut s = String::new();
    let g = &view.governor;
    let head = match &view.collect {
        Some(c) => {
            let up = u64::try_from(c.at_ms.saturating_sub(c.since_ms)).unwrap_or(0) / 1000;
            format!(
                "collect · up {} d {:02} h · epoch {:.1} s · governor tick {}",
                up / 86_400,
                up % 86_400 / 3600,
                float(g.epoch_ms) / 1000.0,
                time(g.at_ms)
            )
        }
        None => format!(
            "collect · no state · epoch {:.1} s · governor tick {}",
            float(g.epoch_ms) / 1000.0,
            time(g.at_ms)
        ),
    };
    let _ = writeln!(s, "{head}");
    if style.tty {
        cells(
            &mut s,
            style,
            ["STAGE", "IN FLIGHT", "OLDEST", "RATE", "USE"],
        );
    }
    let dash = DASH;
    let l = &view.limits;
    if let Some(c) = &view.collect {
        collect_rows(&mut s, style, view, c);
    }
    let epoch_s = float(g.epoch_ms) / 1000.0;
    let chain_s = view.doc.lag.chain_s;
    cells(
        &mut s,
        style,
        [
            "chain",
            &view
                .epoch
                .map_or_else(|| "no epoch".to_owned(), |e| format!("epoch {e}")),
            dash,
            &or_dash(chain_s, |c| format!("{c:.2} s")),
            &format!(
                "of {epoch_s:.1} s  {}",
                or_dash(chain_s, |c| meter(style, ratio_f(c, epoch_s)))
            ),
        ],
    );
    cells(
        &mut s,
        style,
        [
            "engine",
            &format!("parts {}", or_dash(g.parts, |p| format!("{p:.0}"))),
            dash,
            dash,
            &format!(
                "{PARTS_CALM:.0} / {PARTS_HOT:.0} / {PARTS_STOP:.0}  merges {} · delayed inserts {}",
                or_dash(g.merges, |m| format!("{:.0}%", m * 100.0)),
                or_dash(g.delayed, |d| d.to_string())
            ),
        ],
    );
    let wanted = view.collect.as_ref().map(|c| c.stages.wanted);
    cells(
        &mut s,
        style,
        [
            "wanted",
            &format!("{} ids", n(style, g.wanted)),
            &wanted.map_or_else(|| dash.to_owned(), |w| dur(w.oldest_ms)),
            &wanted.map_or_else(
                || dash.to_owned(),
                |w| format!("{:.0} /s fetch", w.fetch_per_s),
            ),
            &format!(
                "of {}  {}",
                n(style, WANTED_HOT),
                meter(style, ratio(g.wanted, WANTED_HOT))
            ),
        ],
    );
    let derived = view.collect.as_ref().map(|c| &c.stages.derived);
    let tables = derived.map_or_else(
        || dash.to_owned(),
        |d| {
            if d.tables.is_empty() {
                "none".to_owned()
            } else {
                visible(&d.tables.join(", "))
            }
        },
    );
    cells(
        &mut s,
        style,
        [
            "derived",
            &tables,
            &derived.map_or_else(|| dash.to_owned(), |d| dur(d.oldest_ms)),
            dash,
            &format!("marked days {}", view.marked_days),
        ],
    );
    let line = match view
        .doc
        .roles
        .collect
        .as_ref()
        .map(|r| r.bottleneck.as_str())
    {
        None => "bottleneck now: not known: no state of collect.".to_owned(),
        Some("sockets") if view.by_bandwidth => format!(
            "bottleneck now: history bandwidth ({}/s).",
            l.bandwidth.map_or_else(|| "no limit".to_owned(), bytes)
        ),
        Some(stage) => format!("bottleneck now: {stage}."),
    };
    let _ = writeln!(s, "{line}");
    s
}

/// The rows of the stages that collect measures.
fn collect_rows(s: &mut String, style: &Style, view: &View, c: &Collect) {
    let dash = "—";
    let (st, l, g) = (&c.stages, &view.limits, &view.governor);
    let rate = |b: f64| format!("{:.1} MB/s in", b.max(0.0) / 1e6);
    cells(
        s,
        style,
        [
            "sockets",
            &format!("{} live", n(style, st.sockets.live.into())),
            dash,
            &rate(st.sockets.live_bytes_per_s),
            &format!(
                "read pauses {:.0} s (10 min) · out of live {}",
                st.sockets.read_pause_s,
                n(style, st.sockets.out_of_live.into())
            ),
        ],
    );
    let bandwidth = match l.bandwidth {
        Some(b) => format!(
            "bandwidth {}/s  {}",
            bytes(b),
            meter(style, st.sockets.history_bytes_per_s / float(b))
        ),
        None => "bandwidth no limit".to_owned(),
    };
    cells(
        s,
        style,
        [
            "",
            &format!("{} requests", n(style, st.sockets.history_requests.into())),
            dash,
            &rate(st.sockets.history_bytes_per_s),
            &bandwidth,
        ],
    );
    cells(
        s,
        style,
        [
            "hosts",
            &format!("paused {}", n(style, st.hosts.paused.into())),
            dash,
            dash,
            &format!(
                "refusals 24 h: {} hosts of {} ({}) · holding a due request {}",
                n(style, st.hosts.refusing_24h.into()),
                n(style, st.hosts.hosts.into()),
                pct(ratio(st.hosts.refusing_24h.into(), st.hosts.hosts.into())),
                n(style, st.hosts.holding.into())
            ),
        ],
    );
    cells(
        s,
        style,
        [
            "permits",
            &format!("live {}", bytes(st.permits.live_bytes)),
            dash,
            dash,
            &format!(
                "{}  {}",
                bytes(l.live_pool),
                meter(style, ratio(st.permits.live_bytes, l.live_pool))
            ),
        ],
    );
    let history = if g.credit == 0 {
        format!("credit 0  {}", meter(style, 1.0))
    } else {
        format!(
            "credit {}  {}",
            bytes(g.credit),
            meter(style, ratio(st.permits.history_bytes, g.credit))
        )
    };
    cells(
        s,
        style,
        [
            "",
            &format!("history {}", bytes(st.permits.history_bytes)),
            dash,
            dash,
            &history,
        ],
    );
    cells(
        s,
        style,
        [
            "admission",
            &bytes(st.admission.queue_bytes),
            &dur(st.admission.oldest_ms),
            &format!("{} cps", n(style, whole(st.admission.copies_per_s))),
            &format!(
                "new {} · verify busy {}",
                pct(st.admission.new_ratio),
                pct(st.admission.verify_busy_ratio)
            ),
        ],
    );
    cells(
        s,
        style,
        [
            "dedupe",
            &format!("fallback {}", n(style, st.dedupe.fallback.into())),
            &dur(st.dedupe.oldest_ms),
            dash,
            &format!(
                "of {}  {}",
                n(style, DEDUPE_FALLBACK),
                meter(style, ratio(st.dedupe.fallback.into(), DEDUPE_FALLBACK))
            ),
        ],
    );
    cells(
        s,
        style,
        [
            "writer",
            &format!(
                "hot {} month{}",
                st.writer.hot_months,
                if st.writer.hot_months == 1 { "" } else { "s" }
            ),
            &dur(st.writer.oldest_ms),
            dash,
            &format!(
                "cold {} of {}  {}",
                bytes(st.writer.cold_bytes),
                bytes(l.cold_quota),
                meter(style, ratio(st.writer.cold_bytes, l.cold_quota))
            ),
        ],
    );
}

/// `status --why credit`: each governor input against its threshold, and the one that holds the credit
/// (docs/spec/cli.md#status, docs/spec/flow.md#cold-quota).
fn credit(view: &View, style: &Style) -> String {
    let mut s = String::new();
    let g = &view.governor;
    let l = &view.limits;
    let _ = writeln!(
        s,
        "governor  credit {} · last change: {}",
        g.credit_ratio()
            .map_or_else(|| NOT_READ.to_owned(), |r| format!("{:.0} %", r * 100.0)),
        visible(&g.reason)
    );
    let mut held = Vec::new();
    let mut input = |s: &mut String, name: &'static str, text: String, past: bool| {
        if past {
            held.push(name);
        }
        let _ = if style.tty {
            writeln!(s, "  {name:<12}{text} {}", mark(style, past))
        } else {
            writeln!(s, "{name}\t{text}\t{}", mark(style, past))
        };
    };
    input(
        &mut s,
        "parts max",
        format!(
            "{} (halves above {PARTS_HOT:.0}, zero above {PARTS_STOP:.0})",
            g.parts
                .map_or_else(|| NOT_READ.to_owned(), |p| format!("{p:.0}"))
        ),
        g.parts.is_some_and(|p| p > PARTS_HOT),
    );
    input(
        &mut s,
        "merges",
        format!(
            "pool {} (halves above {MERGES_HOT})",
            g.merges
                .map_or_else(|| NOT_READ.to_owned(), |m| format!("{m:.2}"))
        ),
        g.merges.is_some_and(|m| m > MERGES_HOT),
    );
    let epoch_s = float(g.epoch_ms) / 1000.0;
    input(
        &mut s,
        "chain",
        match g.chain {
            Some(chain) => format!(
                "{:.2} s of {epoch_s} s ({:.0} %, halves above {:.0} %)",
                chain * epoch_s,
                chain * 100.0,
                CHAIN_HOT * 100.0
            ),
            None => format!(
                "{NOT_READ} of {epoch_s} s (halves above {:.0} %)",
                CHAIN_HOT * 100.0
            ),
        },
        g.chain.is_some_and(|c| c > CHAIN_HOT),
    );
    input(
        &mut s,
        "delayed",
        format!(
            "{} inserts in the last tick (halves above 0)",
            g.delayed
                .map_or_else(|| NOT_READ.to_owned(), |d| d.to_string())
        ),
        g.delayed.is_some_and(|d| d > 0),
    );
    input(
        &mut s,
        "wanted",
        format!("{} (halves above 5 M)", n(style, g.wanted)),
        g.wanted > WANTED_HOT,
    );
    input(
        &mut s,
        "disk",
        format!(
            "{} free (history stops below {})",
            bytes(g.disk_free),
            bytes(l.history_stop)
        ),
        g.guard != "none",
    );
    let cold = view.collect.as_ref().map(|c| c.stages.writer.cold_bytes);
    let cold_full = view.inputs().is_some_and(|i| i.cold_full());
    input(
        &mut s,
        "cold total",
        match cold {
            Some(b) => format!(
                "{} of the quota {} (history waits at the quota)",
                bytes(b),
                bytes(l.cold_quota)
            ),
            None => format!("not known of the quota {}", bytes(l.cold_quota)),
        },
        cold_full,
    );
    let arrow = if style.tty { "→" } else { "->" };
    let names: Vec<&str> = held
        .iter()
        .copied()
        .filter(|n| *n != "cold total")
        .collect();
    if cold_full {
        let _ = writeln!(
            s,
            "{arrow} the total cold quota holds history: the effective credit is 0 until the cold total is below \
             {} (3/4 of the quota). The governor's credit keeps its value.",
            bytes(l.cold_quota / 4 * 3)
        );
    }
    if !names.is_empty() {
        let _ = writeln!(
            s,
            "{arrow} {} {} the credit. Credit comes back when parts < {PARTS_CALM:.0}, merges < {MERGES_CALM} and \
             the chain < {:.0} % of the epoch, 5 % of the cap per calm tick.",
            names.join(", "),
            if names.len() == 1 { "holds" } else { "hold" },
            CHAIN_CALM * 100.0
        );
    } else if !cold_full && g.credit < g.cap {
        let _ = writeln!(
            s,
            "{arrow} no input is past its threshold now: the credit climbs 5 % of the cap per calm tick (below \
             {PARTS_CALM:.0} parts, {MERGES_CALM} of merges and {:.0} % of the epoch).",
            CHAIN_CALM * 100.0
        );
    } else if !cold_full {
        let _ = writeln!(s, "{arrow} no input holds the credit.");
    }
    s
}

/// `status --why disk`: the free space against the four thresholds, and the ways forward
/// (docs/spec/flow.md#disk).
fn disk(view: &View, style: &Style) -> String {
    let mut s = String::new();
    let g = &view.governor;
    let l = &view.limits;
    let _ = writeln!(
        s,
        "disk      {} free on the record volume of {} · record {} · guard {}",
        bytes(g.disk_free),
        bytes(g.volume_bytes),
        bytes(g.record_bytes),
        visible(&g.guard)
    );
    let thresholds = [
        ("alert", l.alert, "DiskLow warns"),
        (
            "history",
            l.history_stop,
            "credit 0: history, audit, rebuilds and compaction stop",
        ),
        (
            "collection",
            l.collection_stop,
            "every live subscription closes",
        ),
        ("refuse", l.refuse, "the engine refuses inserts"),
    ];
    for (name, at, what) in thresholds {
        let past = g.disk_free < at;
        let _ = if style.tty {
            writeln!(
                s,
                "  {name:<12}below {} free: {what} {}",
                bytes(at),
                mark(style, past)
            )
        } else {
            writeln!(s, "{name}\t{at}\t{what}\t{}", mark(style, past))
        };
    }
    let _ = if style.tty {
        writeln!(
            s,
            "  {:<12}not known: the growth of the last 7 days comes with v0.3",
            "growth"
        )
    } else {
        writeln!(s, "growth\tnot known")
    };
    let arrow = if style.tty { "→" } else { "->" };
    let _ = writeln!(
        s,
        "{arrow} ways forward: more disk; bigbrotr prune --before YYYY-MM drops whole months at once, under every \
         guard; fewer kinds (bigbrotr config check --kind N)."
    );
    s
}

/// `status relay <url>`: the v0.2 lines of one relay (docs/spec/flow.md#status).
pub(crate) fn relay(doc: &RelayDoc, style: &Style) -> String {
    let mut s = String::new();
    let none = || "—".to_owned();
    let _ = writeln!(
        s,
        "{} · relay {} · {}",
        visible(&doc.url),
        doc.relay,
        doc.class
            .as_deref()
            .map_or_else(|| "not probed".to_owned(), visible)
    );
    let mut line = |label: &str, text: String| {
        let _ = if style.tty {
            writeln!(s, "  {label:<9}{text}")
        } else {
            writeln!(s, "{label}\t{text}")
        };
    };
    line(
        "sockets",
        format!(
            "{} · attempts {} · next attempt {} · last error {}",
            visible(&doc.socket),
            doc.attempts,
            doc.next_attempt_ms.map_or_else(none, time),
            doc.last_error
                .as_deref()
                .map_or_else(|| "none".to_owned(), visible)
        ),
    );
    line(
        "live",
        format!(
            "{} events/s · bucket {} · read pauses today {}",
            doc.live_rate.map_or_else(none, |r| format!("{r:.0}")),
            doc.bucket.map_or_else(none, |b| format!("{b:.0}")),
            doc.read_pause_ms
                .map_or_else(none, |p| dur(u64::try_from(p).unwrap_or(0)))
        ),
    );
    let b = |v: Option<i64>| v.map_or_else(none, |v| bytes(u64::try_from(v).unwrap_or(0)));
    line(
        "history",
        format!(
            "{} of credit in flight · {} served today",
            b(doc.credit_bytes),
            b(doc.served_today_bytes)
        ),
    );
    line(
        "cold",
        format!(
            "{} of {} · oldest unconfirmed {}",
            b(doc.cold_bytes),
            bytes(doc.cold_per_relay_bytes),
            doc.pinned_ms.map_or_else(|| "none".to_owned(), time)
        ),
    );
    line(
        "wanted",
        doc.wanted
            .map_or_else(none, |w| n(style, u64::try_from(w).unwrap_or(0))),
    );
    let invalid = match doc.invalid.as_ref().and_then(|v| v.as_object()) {
        Some(m) if !m.is_empty() => m
            .iter()
            .map(|(k, v)| format!("{} {}", visible(k), visible(&v.to_string())))
            .collect::<Vec<_>>()
            .join(" · "),
        _ => "none today".to_owned(),
    };
    line("invalid", invalid);
    line(
        "silence",
        format!(
            "{} requests closed after 30 s today",
            doc.silence_closes.map_or_else(none, |c| c.to_string())
        ),
    );
    line(
        "sole",
        format!(
            "{} of today's new bodies came only from this relay",
            doc.sole_source_ratio
                .map_or_else(none, |r| pct(f64::from(r)))
        ),
    );
    line("row", format!("written {}", time(doc.at_ms)));
    s
}
