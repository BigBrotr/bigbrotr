//! `bigbrotr status collect` (docs/spec/flow.md#status): whether collect keeps up and what sets the speed of history;
//! with `-v` each stage of the flow and the bottleneck, then what the engine feels of it.

use bigbrotr_core::doc::{CollectStatus, MemoryLimit, MemoryUse, RoleState};
use bigbrotr_core::service::Service;
use bigbrotr_store::ops::APPLY;

use super::super::form::{
    DASH, age, age_between, bytes, clock, count, float, gb, or_dash, percent, percent_whole, ratio,
    whole, word,
};
use super::super::inert::{inert, inert_line};
use super::super::mark::Mark;
use super::super::screen::{Screen, WIDTH, pad, words};
use super::super::stats::sentence;
use super::history::{asks_nobody, way_on, why_no_faster};
use super::{
    LABEL, NO_COLLECT, Next, fires, last_tick, memory_high, memory_use, reads_nothing, relay_facts,
    runs, state_mark, told,
};
use crate::alerts::ROLE_DOWN;
use crate::cli::Style;
use crate::config::size;
use crate::status::parts::CollectDoc;
use crate::status::stages::{
    DEDUPE_WAITING, LIVE_LAG_S, Late, PARTS_HOT, PARTS_STOP, Sizes, Stages, above,
};

/// The columns of the table: the stage, what is in flight, the oldest item, the rate; the use takes the rest.
const COLUMNS: [usize; 4] = [10, 18, 8, 18];
/// The command of the screen.
const OWN: &str = "bigbrotr status collect";
/// The columns of the last cell.
const USE: usize = WIDTH - 54;
/// The cells of a bar.
const BAR: u64 = 10;

/// The cells of a stage: each is its facts, a fact on a line of its own on a terminal. Only the last cell has more than
/// one, so in a pipe the first four fields of a row are its first four columns.
type Row = (&'static str, [Vec<String>; 4]);

pub(crate) fn collect(doc: &CollectDoc, style: &Style) -> String {
    let mut s = Screen::new(style, LABEL);
    if !doc.collects {
        super::answer(&mut s, Some(&doc.verdict), OWN, NO_COLLECT, Next::Nothing);
        return s.end();
    }
    let (sentence, next) = answer(doc, style);
    let alerts = doc.alerts.as_deref().unwrap_or_default();
    let sentence = told(alerts) + &sentence;
    super::answer(&mut s, Some(&doc.verdict), OWN, &sentence, next);
    fires(&mut s, style, &doc.verdict, alerts, OWN);
    head(&mut s, doc);
    if !style.detail {
        plain(&mut s, doc, style);
        return s.end();
    }
    if style.tty {
        table_row(
            &mut s,
            "STAGE",
            &["IN FLIGHT", "OLDEST", "RATE", "USE"].map(one),
        );
    }
    let mut last = "";
    for (stage, cells) in rows(doc, style) {
        if style.tty {
            // The second line of a stage stands under its name.
            table_row(&mut s, if stage == last { "" } else { stage }, &cells);
            last = stage;
        } else {
            s.row(stage, &cells);
        }
    }
    s.gap();
    details(&mut s, doc, style);
    s.line(&format!("{}.", bottleneck(doc)));
    s.end()
}

/// Whether collect keeps up, and what sets the speed of history.
fn answer(doc: &CollectDoc, style: &Style) -> (String, Next) {
    let start = || Next::Run(vec![Service::Collect.start()]);
    let Some(c) = &doc.collect else {
        let why = "Collect has not started yet: nothing is stored.";
        return (why.to_owned(), start());
    };
    if !runs(c.state) {
        let why = "Collect does not run: no new event is stored.";
        return (why.to_owned(), start());
    }
    let nothing = reads_nothing(c.state, c.heartbeat_age_s, c.held_by.as_deref());
    if let Some(waits) = nothing.or_else(|| of_network(doc)) {
        return waits;
    }
    if c.relays.live == 0 && c.relays.collected() > 0 {
        let why = "No relay is read live now, so no new event comes in.";
        return (
            why.to_owned(),
            Next::Run(vec!["bigbrotr status relays".to_owned()]),
        );
    }
    // with `held_by` the ids that wait for a body are history to fetch, also with no relay to ask
    let nobody = asks_nobody(c, doc.asks).filter(|_| c.history.held_by.is_none());
    let speed = nobody.map_or_else(
        || {
            why_no_faster(
                c,
                doc.limits.bandwidth_bytes_per_s,
                doc.history_chain_share,
                doc.stages
                    .as_ref()
                    .zip(doc.sizes)
                    .map(|(stages, sizes)| (stages.sockets.history, sizes.history_connections)),
                None,
                style,
            )
        },
        str::to_owned,
    );
    let Some(lag) = doc.lag.live_p95_s else {
        let why = if c.is_measured(doc.as_of_ms) {
            "Collect waits for new events: none came in the last minute."
        } else {
            "Collect began less than a minute ago: how fast it stores a new event is not measured yet."
        };
        return (format!("{why} {speed}"), way_on(c));
    };
    let after = duration(whole((lag * 1000.0).round()));
    let after = format!("a new event is stored {after} after it arrives");
    if lag > LIVE_LAG_S {
        let (cause, next) = why_late(c, doc.lag.chain_s);
        return (format!("Collect is behind: {after}. {cause}"), next);
    }
    // a collect that starts again and again does not keep up, however short the lag of its last start is
    let mut alerts = doc.alerts.iter().flatten();
    let start = match alerts.any(|a| a.name == ROLE_DOWN) {
        true => "Between two starts",
        false => "Collect keeps up:",
    };
    (format!("{start} {after}. {speed}"), way_on(c))
}

/// What the network of this host does not carry now.
fn of_network(doc: &CollectDoc) -> Option<(String, Next)> {
    let n = doc.network.as_ref()?;
    if let Some(holds) = n.holds {
        let why = format!(
            "The network of this host holds about {holds} connections, fewer than collect needs: the other relays \
             are not read."
        );
        return Some((why, Next::Said));
    }
    let over = super::over(n.broken?);
    let why = format!(
        "The network of this host takes no new connection{over} now. What is open goes on, and collect opens \
         the rest as soon as it can."
    );
    Some((why, Next::Nothing))
}

/// A write of live that takes longer, seconds (start value), can be one that the database refuses: no transaction of an
/// epoch may take longer (docs/spec/flow.md#commit-limit).
const STANDS_S: f64 = 60.0;

/// Why live is late, by the word of the bottleneck rule, and what a person does about it. A limit of history is no reason:
/// a new event waits for nothing of it. `write_s`: the time of the writes of live now.
fn why_late(c: &CollectStatus, write_s: Option<f64>) -> (String, Next) {
    let Some(late) = Late::of(&c.bottleneck) else {
        let unknown = "Nothing here is at its limit, so the cause is not known. If it lasts: doctor looks at the rest.";
        return (
            unknown.to_owned(),
            Next::Run(vec!["bigbrotr doctor".to_owned()]),
        );
    };
    let why = sentence(late.as_str());
    if late == Late::Database
        && let Some(stands) = write_s.filter(|s| *s > STANDS_S)
    {
        let stands = age(whole(stands * 1_000.0));
        let more = format!(
            "One takes {stands}. When the database refuses it, collect sends it again by itself and its log has the \
             error. With no error there the disk is slow."
        );
        return (
            format!("{why} {more}"),
            Next::Run(vec![Service::Collect.log()]),
        );
    }
    let (more, fix) = match late {
        Late::Database => (
            "Mostly the disk is slow, and history slows down by itself. If it lasts: the data needs a faster disk, an \
             SSD. The probe measures this one.",
            "bigbrotr doctor --probe",
        ),
        Late::Processor => (
            "If it lasts: fewer relays or kinds in bigbrotr.toml, once the file is applied.",
            APPLY,
        ),
        Late::Memory => (
            "If it lasts: a higher memory under [resources] or collect under [resources.memory_parts] in \
             bigbrotr.toml, once the file is applied.",
            APPLY,
        ),
    };
    (format!("{why} {more}"), Next::Run(vec![fix.to_owned()]))
}

/// The state of collect; that of one that gives no tick has the age of its numbers.
fn head(s: &mut Screen<'_>, doc: &CollectDoc) {
    let Some(c) = &doc.collect else {
        return;
    };
    let tick = last_tick(c.heartbeat_age_s);
    let facts = if down(doc) || c.state == RoleState::Late {
        vec![tick, "the numbers below are of that tick".to_owned()]
    } else {
        let up = format!("up {}", age_between(c.since_ms, doc.as_of_ms));
        let clock = c.auth_clock_off_s.map(super::unsigned);
        [up, tick].into_iter().chain(clock).collect()
    };
    s.state("collect", state_mark(c.state), &word(&c.state), &[facts]);
}

/// The numbers that need no word of the builder, and the command of the others.
fn plain(s: &mut Screen<'_>, doc: &CollectDoc, style: &Style) {
    if let Some(c) = &doc.collect {
        s.row("relays", &[relay_facts(style, &c.relays)]);
        if let Some((stages, sizes)) = doc.stages.as_ref().zip(doc.sizes) {
            let of = |open: u32, most: u32| {
                format!(
                    "{} of {}",
                    count(style, open.into()),
                    count(style, most.into())
                )
            };
            let sockets = &stages.sockets;
            s.row(
                "open",
                &[vec![
                    format!(
                        "{} connections for live",
                        of(sockets.live, sizes.live_connections)
                    ),
                    format!(
                        "{} for history",
                        of(sockets.history, sizes.history_connections)
                    ),
                ]],
            );
        }
        super::network(s, style, doc.network.as_ref(), doc.as_of_ms);
        s.row(
            "events",
            &[vec![
                format!("{:.1} stored/s", c.ingest.events_per_s),
                format!("{:.1} received/s", c.ingest.received_per_s),
            ]],
        );
    }
    if let Some(stages) = &doc.stages {
        let rate = |b: f64| format!("{:.1} MB/s", b.max(0.0) / 1e6);
        s.row(
            "traffic",
            &[vec![
                format!("live {}", rate(stages.sockets.live_bytes_per_s)),
                format!("history {}", rate(stages.sockets.history_bytes_per_s)),
            ]],
        );
    }
    memory(s, doc, style);
    s.more("bigbrotr status collect -v");
}

/// The memory of collect beside its limit, with `-v` the limits of the engines too: no role reads the memory of one.
fn memory(s: &mut Screen<'_>, doc: &CollectDoc, style: &Style) {
    let of = |name: &str, m: &MemoryUse| {
        let high = if memory_high(m) {
            format!(" {}", style.attention())
        } else {
            String::new()
        };
        vec![format!("{name} {}{high}", memory_use(m))]
    };
    let limit =
        |name: &str, m: MemoryLimit| vec![format!("{name} at most {} GB", gb(m.limit_bytes))];
    let m = &doc.memory;
    let mut lines = vec![of("collect", &m.collect)];
    if style.detail {
        lines.push(limit("clickhouse", m.clickhouse));
        lines.push(limit("postgres", m.postgres));
    }
    s.row("memory", &lines);
}

fn down(doc: &CollectDoc) -> bool {
    doc.collect.as_ref().is_some_and(|c| !runs(c.state))
}

fn one(text: &str) -> Vec<String> {
    vec![text.to_owned()]
}

/// The lines of one stage: each cell breaks between its words in its own column, with one space at least before the
/// next one.
fn table_row(s: &mut Screen<'_>, stage: &str, cells: &[Vec<String>; 4]) {
    let [stage_column, columns @ ..] = COLUMNS;
    let widths = [columns[0] - 1, columns[1] - 1, columns[2] - 1, USE];
    let broken: Vec<Vec<String>> = cells
        .iter()
        .zip(widths)
        .map(|(facts, width)| facts.iter().flat_map(|f| words(f, width)).collect())
        .collect();
    let lines = broken.iter().map(Vec::len).max().unwrap_or(0);
    for i in 0..lines {
        let mut line = pad(if i == 0 { stage } else { "" }, stage_column);
        for (cell, width) in broken.iter().zip(widths) {
            let text = cell.get(i).map_or("", String::as_str);
            line.push_str(&pad(text, width + 1));
        }
        s.line(&line);
    }
}

/// `█████████▁ 96 % of 640 MB`: a cell for each tenth that has begun, the last one only at the limit. In a pipe the
/// percent alone.
fn meter(style: &Style, share: f64, of: &str) -> Vec<String> {
    let share = share.max(0.0);
    let full = if share >= 1.0 {
        BAR
    } else {
        whole((share * float(BAR)).ceil()).min(BAR - 1)
    };
    let bar: String = (0..BAR)
        .map(|i| if i < full { Mark::Filled } else { Mark::Empty })
        .map(|cell| cell.show(style))
        .collect();
    let mut percent = whole((share * 100.0).round());
    if share < 1.0 {
        percent = percent.min(99);
    }
    let number = [bar, format!("{percent} %")]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let of = format!("of {of}");
    if number.chars().count() + 1 + of.chars().count() <= USE {
        vec![format!("{number} {of}")]
    } else {
        vec![number, of]
    }
}

/// The rows of the table, in the order of the flow.
fn rows(doc: &CollectDoc, style: &Style) -> Vec<Row> {
    let mut rows = doc
        .stages
        .as_ref()
        .map(|stages| measured(doc, stages, style))
        .unwrap_or_default();
    let n = |v: u64| count(style, v);
    let none = || one(DASH);
    let g = doc.collect.as_ref().map(|c| &c.governor);
    let (chain, epoch) = (doc.lag.chain_s, doc.lag.epoch_s);
    rows.push((
        "chain",
        [
            vec![doc.epoch.map_or_else(
                || "no epoch yet".to_owned(),
                |e| format!("epoch {}Z", clock(e)),
            )],
            none(),
            one(&or_dash(chain, |c| format!("{c:.2} s (p95)"))),
            match chain.zip(epoch.filter(|e| *e > 0.0)) {
                Some((chain, epoch)) => meter(style, chain / epoch, &format!("{epoch} s")),
                None => none(),
            },
        ],
    ));
    rows.push((
        "chain",
        [
            one("history"),
            none(),
            none(),
            doc.history_chain_share.map_or_else(none, |share| {
                meter(style, share, &format!("{} s", doc.history_epoch_s))
            }),
        ],
    ));
    if let Some(g) = g {
        rows.push((
            "engine",
            [
                vec![format!("parts {}", or_dash(g.parts_max, |p| n(p.into())))],
                none(),
                none(),
                vec![
                    format!("slow above {PARTS_HOT:.0} parts,"),
                    format!("history stops above {PARTS_STOP:.0}"),
                    format!("merges {}", or_dash(g.merge_pool_share, percent_whole)),
                    format!("delayed inserts {}", or_dash(g.delayed_inserts, n)),
                ],
            ],
        ));
        let wanted = doc.stages.as_ref().map(|s| s.wanted);
        rows.push((
            "wanted",
            [
                vec![format!("{} ids", n(g.wanted))],
                one(&or_dash(wanted, |w| duration(w.oldest_ms))),
                one(&or_dash(wanted, |w| {
                    format!("{} ids/s", n(whole(w.fetch_per_s)))
                })),
                meter(
                    style,
                    ratio(g.wanted, doc.limits.wanted_max),
                    &n(doc.limits.wanted_max),
                ),
            ],
        ));
    }
    if let Some(d) = doc.stages.as_ref().map(|s| &s.derived) {
        let tables = if d.tables.is_empty() {
            "none".to_owned()
        } else {
            inert(&d.tables.join(", "))
        };
        rows.push((
            "derived",
            [
                vec![tables],
                one(&duration(d.oldest_ms)),
                none(),
                vec![format!("marked days {}", n(doc.marked_days))],
            ],
        ));
    }
    rows
}

/// The rows of the stages that collect measures.
fn measured(doc: &CollectDoc, st: &Stages, style: &Style) -> Vec<Row> {
    let n = |v: u32| count(style, v.into());
    let none = || one(DASH);
    let (l, sizes) = (&doc.limits, doc.sizes);
    let most = |of: fn(&Sizes) -> u32| format!("at most {}", or_dash(sizes, |s| n(of(&s))));
    let held = |used: u64, of: fn(&Sizes) -> u64| {
        let of = sizes.map_or(0, |s| of(&s));
        meter(style, ratio(used, of), &bytes(of))
    };
    let pace = doc.network.map(|n| n.connections_per_s.into());
    let rate = |b: f64| format!("{:.1} MB/s", b.max(0.0) / 1e6);
    let (sockets, hosts) = (&st.sockets, &st.hosts);
    vec![
        (
            "sockets",
            [
                vec![format!("{} live", n(sockets.live))],
                none(),
                vec![rate(sockets.live_bytes_per_s)],
                vec![
                    most(|s| s.live_connections),
                    format!("read pauses {:.0} s in 10 min", sockets.read_pause_s),
                    format!("{} relays out of live", n(sockets.out_of_live)),
                ],
            ],
        ),
        (
            "sockets",
            [
                vec![format!("{} history", n(sockets.history))],
                none(),
                vec![rate(sockets.history_bytes_per_s)],
                [
                    most(|s| s.history_connections),
                    format!("{} requests", n(sockets.history_requests)),
                ]
                .into_iter()
                .chain(match l.bandwidth_bytes_per_s {
                    Some(b) => meter(
                        style,
                        sockets.history_bytes_per_s / float(b),
                        &format!("{}/s", size::text(b)),
                    ),
                    None => vec!["no bandwidth limit".to_owned()],
                })
                .collect(),
            ],
        ),
        (
            "hosts",
            [
                vec![format!("{} paused", n(hosts.paused))],
                none(),
                none(),
                vec![
                    format!("{} of {} hosts", n(hosts.refusing_24h), n(hosts.hosts)),
                    "refused in 24 h".to_owned(),
                    format!("{} hold a due request", n(hosts.holding)),
                    format!(
                        "at most {} connections/s",
                        count(style, pace.unwrap_or(l.new_connections_per_s))
                    ),
                ],
            ],
        ),
        (
            "permits",
            [
                vec![format!("live {}", bytes(st.permits.live_bytes))],
                none(),
                none(),
                held(st.permits.live_bytes, |s| s.live_pool_bytes),
            ],
        ),
        (
            "permits",
            [
                vec![format!("history {}", bytes(st.permits.history_bytes))],
                none(),
                none(),
                if doc.credit_bytes == 0 && down(doc) {
                    // The tick of a job writes credit 0 into the row of a collect that does not run.
                    none()
                } else if doc.credit_bytes == 0 {
                    vec!["credit 0: history waits".to_owned()]
                } else {
                    meter(
                        style,
                        ratio(st.permits.history_bytes, doc.credit_bytes),
                        &bytes(doc.credit_bytes),
                    )
                },
            ],
        ),
        (
            "admission",
            [
                vec![bytes(st.admission.queue_bytes)],
                vec![duration(st.admission.oldest_ms)],
                vec![format!(
                    "{} events received/s",
                    count(style, whole(st.admission.received_per_s))
                )],
                vec![
                    format!("new {}", percent(st.admission.new_share)),
                    format!(
                        "verify busy {}",
                        or_dash(st.admission.verify_busy_share, percent_whole)
                    ),
                ],
            ],
        ),
        (
            "dedupe",
            [
                vec![format!("waiting {}", n(st.dedupe.waiting))],
                vec![duration(st.dedupe.oldest_ms)],
                none(),
                meter(
                    style,
                    ratio(st.dedupe.waiting.into(), DEDUPE_WAITING),
                    &count(style, DEDUPE_WAITING),
                )
                .into_iter()
                .chain([format!(
                    "map {}",
                    or_dash(st.dedupe.entries, |ids| format!(
                        "{} ids",
                        count(style, ids)
                    ))
                )])
                .collect(),
            ],
        ),
        (
            "writer",
            [
                none(),
                vec![duration(st.writer.oldest_ms)],
                none(),
                std::iter::once(format!(
                    "cold {}{}",
                    bytes(st.writer.cold_bytes),
                    if st.writer.cold_holds {
                        ", history waits"
                    } else {
                        ""
                    }
                ))
                .chain(held(st.writer.cold_bytes, |s| s.cold_quota_bytes))
                .chain(
                    doc.sizes
                        .map(|s| format!("a relay at most {}", bytes(s.cold_per_relay_bytes))),
                )
                .collect(),
            ],
        ),
    ]
}

/// An age under 10 s has the digits that a stage needs: `41 ms`, `1.2 s`; then as every age.
pub(crate) fn duration(ms: u64) -> String {
    match ms {
        0..1_000 => format!("{ms} ms"),
        1_000..9_950 => format!("{:.1} s", float(ms) / 1000.0),
        _ => age(ms),
    }
}

/// What the engine feels of the flow: the governor, the write chain, the lags, the dedupe map and the memory.
fn details(s: &mut Screen<'_>, doc: &CollectDoc, style: &Style) {
    if let Some(c) = &doc.collect {
        let g = &c.governor;
        s.row(
            "governor",
            &[vec![
                format!("credit {}", or_dash(g.credit_share, percent_whole)),
                format!("parts {}", or_dash(g.parts_max, |p| count(style, p.into()))),
                format!("merges {}", or_dash(g.merge_pool_share, percent_whole)),
                format!("wanted {}", count(style, g.wanted)),
            ]],
        );
    }
    let lag = &doc.lag;
    let share = lag
        .chain_s
        .zip(lag.epoch_s.filter(|e| *e > 0.0))
        .map(|(chain, epoch)| chain / epoch);
    s.row(
        "chain",
        &[vec![format!(
            "live {} of its {} epoch ({})",
            or_dash(lag.chain_s, |v| format!("{v:.2} s")),
            or_dash(lag.epoch_s, |v| format!("{v} s")),
            or_dash(share, percent_whole)
        )]],
    );
    s.row(
        "lag",
        &[vec![
            format!(
                "admission {}",
                or_dash(lag.admit_s, |v| format!("{v:.2} s (p95)"))
            ),
            format!(
                "locators {}",
                or_dash(lag.derived_s, |v| format!("{v:.1} s (p95)"))
            ),
            format!(
                "live {} behind",
                or_dash(lag.live_p95_s, |v| format!("{v:.1} s"))
            ),
        ]],
    );
    if let Some(c) = &doc.collect {
        let i = &c.ingest;
        s.row(
            "dedupe",
            &[
                vec![format!(
                    "answered by the dedupe map {}",
                    percent(i.dedupe_hit_share)
                )],
                vec![format!(
                    "repeated bodies {:.2} %",
                    i.repeated_bodies_share * 100.0
                )],
            ],
        );
    }
    memory(s, doc, style);
}

/// The stage that limits now. History at `bandwidth` is a limit that the person set: it has its own words, but while live
/// is late, which no limit of history explains. `sockets`,
/// `hosts` and `none` are no stage at its limit (docs/spec/flow.md#status, steps 3 and 4). What holds history then can
/// still be of this host, so the first sentence alone says it.
fn bottleneck(doc: &CollectDoc) -> String {
    let Some(c) = doc.collect.as_ref().filter(|c| runs(c.state)) else {
        return "bottleneck now: not known, collect does not run".to_owned();
    };
    let late = above(doc.lag.live_p95_s, LIVE_LAG_S);
    let ours = c.bottleneck == "bandwidth" || c.history.held_by.as_deref() == Some("bandwidth");
    let bandwidth = doc.limits.bandwidth_bytes_per_s.filter(|_| ours && !late);
    if let Some(b) = bandwidth {
        return format!("bottleneck now: history bandwidth ({}/s)", size::text(b));
    }
    match c.bottleneck.as_str() {
        "none" | "sockets" | "hosts" => "no bottleneck now: no stage is at its limit".to_owned(),
        stage => format!("bottleneck now: {}", inert_line(stage)),
    }
}
