//! `bigbrotr doctor` (docs/spec/cli.md#doctor): whether the record is whole, then each finding with its ways forward,
//! then one line for each group of checks, with the mark of the group first. In a pipe each check is a record of its
//! own: the word of its mark, the group, the check and its value.

use bigbrotr_core::service::way;
use bigbrotr_store::disk_sync::EpochSync;
use bigbrotr_store::ops::doctor::{
    CensusRounds, ConfigState, Data, DoctorDoc, Finding, HostProbe, InvariantsPart, NotChecked,
    ROLES_STOPPED, Severity,
};

use super::form::{count, counted, disk_size, gb1, minute, second, span, thousands};
use super::inert::inert;
use super::mark::Mark;
use super::screen::Screen;
use super::status::{Next, answer as answered, not_proven, setup_facts, sightings};
use crate::cli::Style;

/// The column of the values, after the mark and the name of the group.
const AT: usize = 14;
/// The column of what a way forward does.
const EFFECT: usize = 22;
/// The two invariants of the write chain: a prune between its steps raises them, so while one is `running` they are
/// shown with their note and no mark (docs/spec/data.md#prune-restart).
const WRITE_CHAIN: [&str; 2] = ["sightings_without_event", "events_without_sighting"];

/// `-q`: the answer and the findings.
pub(crate) fn doctor(doc: &DoctorDoc, style: &Style) -> String {
    let mut s = Screen::new(style, AT);
    let next = match doc.findings.is_empty() {
        true => Next::Nothing,
        false => Next::Said,
    };
    let own = "bigbrotr doctor";
    answered(&mut s, doc.verdict.as_ref(), own, &answer(doc), next);
    for finding in &doc.findings {
        found(&mut s, finding, style);
    }
    s.answered();
    for group in groups(doc, style) {
        draw(&mut s, &group, doc, style);
    }
    // A gap is a choice of the user: no warning, and in no count.
    let gaps = setup_facts(
        doc.setup.as_deref().unwrap_or_default(),
        env!("CARGO_PKG_VERSION"),
    );
    if !gaps.is_empty() {
        s.checked(None, "setup", &[gaps]);
    }
    if style.tty && !style.detail {
        s.checked(None, "more", &[vec![format!("{own} -v")]]);
    }
    s.end()
}

/// What the checks say together.
fn answer(doc: &DoctorDoc) -> String {
    let of = &doc.summary;
    let checks = of.ok + of.fail;
    // The record can be whole while no role runs.
    let stopped = doc.findings.iter().find(|f| f.key == ROLES_STOPPED);
    let stopped = stopped.map(|f| format!(" These do not run: {}.", inert(&f.detail)));
    let warn = of.warn - u32::from(stopped.is_some());
    let warnings = match warn {
        1 => "1 warning".to_owned(),
        n => format!("{n} warnings"),
    };
    let record = match (of.fail, warn) {
        // A sample proves nothing of the events that it does not read, and no check has read a day that waits for its own.
        (0, 0) if doc.invariants_part.is_some() || doc.invariants_not_checked.is_some() => {
            let sample = match doc.invariants_part {
                Some(_) => ", and the open days by a sample",
                None => "",
            };
            let waits = doc
                .invariants_not_checked
                .as_ref()
                .map_or_else(String::new, |days| {
                    format!(" Not checked yet: {}.", insert_days(days))
                });
            format!("No check found a problem: {checks} passed{sample}.{waits}")
        }
        (0, 0) => format!("The record is whole: {checks} checks passed."),
        (0, _) => format!("No check found a problem: {checks} passed, with {warnings}."),
        (1, 0) => format!("1 of {checks} checks found a problem."),
        (n, 0) => format!("{n} of {checks} checks found a problem."),
        (n, _) => format!("{n} of {checks} checks found a problem, with {warnings}."),
    };
    record + stopped.as_deref().unwrap_or_default()
}

/// `insert day 2027-05-17`, or `insert days 2027-05-15 to 2027-05-17`.
fn insert_days(days: &NotChecked) -> String {
    let (from, to) = (inert(&days.from), inert(&days.to));
    if from == to {
        format!("insert day {from}")
    } else {
        format!("insert days {from} to {to}")
    }
}

/// `invariants.cursors_beyond_acknowledged` as `cursors beyond acknowledged`.
fn name(key: &str) -> String {
    key.trim_start_matches("invariants.")
        .replace(['.', '_'], " ")
}

/// A finding: what it is, then its ways forward, each a whole command with what it does, or a sentence.
fn found(s: &mut Screen<'_>, f: &Finding, style: &Style) {
    let mark = match f.severity {
        Severity::Problem => Mark::Refused,
        Severity::Warning => Mark::Attention,
    };
    let mark = mark.show(style);
    let detail = inert(&f.detail);
    if !style.tty {
        s.line(&format!("{mark}\t{}\t{detail}", inert(&f.key)));
        for fix in &f.fix {
            s.line(&format!("{}\t{}\t{}", way(fix), inert(&f.key), inert(fix)));
        }
        return;
    }
    s.gap();
    s.text(
        &format!("{mark} "),
        &format!("{}: {detail}", name(&inert(&f.key))),
    );
    s.line(match f.severity {
        Severity::Problem => "  ways forward, none deletes anything:",
        Severity::Warning => "  ways forward:",
    });
    for fix in &f.fix {
        let fix = inert(fix);
        match fix.split_once(": ") {
            Some((command, effect)) if of_a_shell(command) => {
                s.line(&format!("    {command}"));
                s.text(&" ".repeat(EFFECT), effect);
            }
            _ => s.text("    ", &fix),
        }
    }
}

fn of_a_shell(text: &str) -> bool {
    ["bigbrotr ", "docker "].iter().any(|c| text.starts_with(c))
}

/// One line of the screen: its name, the first parts of the keys of its findings, and its checks or facts.
struct Group {
    name: &'static str,
    keys: &'static [&'static str],
    lines: Vec<Vec<Item>>,
}

/// One check or fact.
struct Item {
    key: &'static str,
    /// On a terminal.
    text: String,
    /// The fields of the record in a pipe, after the key.
    bare: String,
    /// `None` for a fact.
    good: Option<bool>,
    /// It says only that nothing was found: a terminal has it with `-v`, and else in the mark of its group.
    is_none: bool,
}

impl Item {
    fn check(key: &'static str, text: String, bare: String, good: bool) -> Item {
        Item {
            key,
            text,
            bare,
            good: Some(good),
            is_none: false,
        }
    }

    /// A check that counts what is wrong.
    fn count(key: &'static str, what: &str, n: u64) -> Item {
        let text = format!("{what} {}", thousands(n));
        Item {
            is_none: n == 0,
            ..Item::check(key, text, n.to_string(), n == 0)
        }
    }

    fn fact(key: &'static str, text: String, bare: String) -> Item {
        Item {
            key,
            text,
            bare,
            good: None,
            is_none: false,
        }
    }
}

fn draw(s: &mut Screen<'_>, group: &Group, doc: &DoctorDoc, style: &Style) {
    let show = |good| if good { Mark::Done } else { Mark::Refused }.show(style);
    if !style.tty {
        for item in group.lines.iter().flatten() {
            let mark = item.good.map_or_else(String::new, |good| show(good) + "\t");
            s.line(&format!(
                "{mark}{}\t{}\t{}",
                group.name, item.key, item.bare
            ));
        }
        return;
    }
    let of_group = |f: &&Finding| {
        let first = f.key.split('.').next().unwrap_or_default();
        group.keys.contains(&first)
    };
    let findings = || doc.findings.iter().filter(of_group);
    let bad = |item: &Item| item.good == Some(false);
    let mut items = group.lines.iter().flatten();
    let mark = if findings().any(|f| f.severity == Severity::Problem) || items.clone().any(bad) {
        Some(show(false))
    } else if findings().next().is_some() {
        Some(Mark::Attention.show(style))
    } else {
        items.any(|item| item.good.is_some()).then(|| show(true))
    };
    let shown = |item: &&Item| style.detail || !item.is_none;
    let lines = group.lines.iter().map(|line| {
        let shown = line.iter().filter(shown);
        shown.map(|item| item.text.clone()).collect()
    });
    let lines: Vec<Vec<String>> = lines
        .filter(|line: &Vec<String>| !line.is_empty())
        .collect();
    if !lines.is_empty() {
        s.checked(mark.as_deref(), group.name, &lines);
    }
}

fn groups(doc: &DoctorDoc, style: &Style) -> Vec<Group> {
    let mut groups = vec![engines(doc), schema(doc)];
    groups.extend(doc.config.as_ref().map(|c| config(doc, c)));
    groups.extend(doc.census.map(census));
    groups.extend(doc.data.as_ref().map(data));
    groups.extend(invariants(doc));
    groups.extend(doc.invariants_part.map(|part| open_day(part, style)));
    groups.extend(doc.detached_parts.map(|n| Group {
        name: "detached",
        keys: &["detached_parts"],
        lines: vec![vec![Item::count(
            "detached_parts",
            "broken or unexpected parts of record tables",
            n,
        )]],
    }));
    groups.extend(doc.parts.as_ref().map(|p| Group {
        name: "parts",
        keys: &["parts"],
        lines: vec![vec![
            Item::fact(
                "snapshot",
                format!("snapshot of {} UTC", minute(p.snapshot_ms)),
                p.snapshot_ms.to_string(),
            ),
            Item::count("uncovered", "block ranges in no part", p.uncovered),
        ]],
    }));
    groups.push(disk(doc));
    groups.extend(doc.probe.as_ref().map(|probe| host(doc, probe, style)));
    groups.extend(backup(doc, style));
    groups
}

fn engines(doc: &DoctorDoc) -> Group {
    let e = &doc.engines;
    let item = |key, of: &bigbrotr_store::ops::doctor::EngineState| {
        let version = inert(&of.version);
        let text = match of.reachable {
            true => format!("{key} {version}"),
            false => format!("{key} {version} does not answer"),
        };
        Item::check(key, text, version, of.reachable)
    };
    Group {
        name: "engines",
        keys: &["engines"],
        lines: vec![vec![
            item("clickhouse", &e.clickhouse),
            item("postgres", &e.postgres),
        ]],
    }
}

/// A version of the schema is `0014` for people and `14` in a pipe.
fn schema(doc: &DoctorDoc) -> Group {
    let (ch, pg, views) = (doc.schema.clickhouse, doc.schema.postgres, doc.schema.views);
    let item = |key, of: bigbrotr_store::ops::doctor::SchemaState| {
        let good = of.applied == of.expected;
        let text = match good {
            true => format!("{key} {:04}", of.applied),
            false => format!(
                "{key} {:04}, and this release has {:04}",
                of.applied, of.expected
            ),
        };
        Item::check(key, text, format!("{}\t{}", of.applied, of.expected), good)
    };
    let of = |engine, matches| match matches {
        true => None,
        false => Some(engine),
    };
    let differ: Vec<&str> = [
        of("clickhouse", ch.hashes_match),
        of("postgres", pg.hashes_match),
    ]
    .into_iter()
    .flatten()
    .collect();
    let hashes = match differ.is_empty() {
        true => "hashes match".to_owned(),
        false => format!("hashes differ in {}", differ.join(" and ")),
    };
    Group {
        name: "schema",
        keys: &["schema"],
        lines: vec![vec![
            item("clickhouse", ch),
            item("postgres", pg),
            Item::check(
                "hashes_match",
                hashes,
                match differ.is_empty() {
                    true => "true".to_owned(),
                    false => format!("false\t{}", differ.join(" ")),
                },
                differ.is_empty(),
            ),
            Item::check(
                "views",
                match views {
                    true => "views match",
                    false => "views differ",
                }
                .to_owned(),
                views.to_string(),
                views,
            ),
        ]],
    }
}

/// The file and whether the roles run it (docs/spec/config.md#reload). What is not so is a warning, whose finding has its
/// mark and names the roles; with one that waits, the generated files stand under it, so that four roles fit 80 columns.
fn config(doc: &DoctorDoc, c: &ConfigState) -> Group {
    let item = |key, good, text: &str| match good {
        true => Item::check(key, text.to_owned(), "true".to_owned(), true),
        false => Item::fact(key, inert(text), format!("false\t{}", inert(text))),
    };
    let finding = doc.findings.iter().find(|f| f.key == "config");
    let named = finding.and_then(|f| f.detail.split(" · ").find(|d| d.starts_with("not applied")));
    let valid = if c.valid { "valid" } else { "not valid" };
    let mut first = vec![item("valid", c.valid, valid)];
    first.extend(c.config_applied.map(|applied| {
        let text = if applied {
            "applied to every role"
        } else {
            named.unwrap_or("not applied")
        };
        item("applied", applied, text)
    }));
    let files = c.generated_current.map(|current| {
        let text = if current {
            "generated files current"
        } else {
            "generated files stale"
        };
        item("generated", current, text)
    });
    let mut lines = vec![first];
    match c.config_applied {
        Some(false) => lines.extend(files.map(|item| vec![item])),
        _ => lines[0].extend(files),
    }
    Group {
        name: "config",
        keys: &["config"],
        lines,
    }
}

fn census(c: CensusRounds) -> Group {
    let (text, bare) = match c.last_round_ms {
        Some(ms) => (
            format!("last round ended {} UTC", minute(ms)),
            ms.to_string(),
        ),
        None => ("no round has ended yet".to_owned(), String::new()),
    };
    Group {
        name: "census",
        keys: &["census"],
        lines: vec![vec![Item::fact("last_round", text, bare)]],
    }
}

fn data(d: &Data) -> Group {
    // Over the bound of a look (docs/spec/cli.md#doctor-bound), the rows of the parts.
    let (about, parts) = match d.exact {
        true => ("", ""),
        false => ("about ", "\tthe rows of the parts, not an exact count"),
    };
    let events = Item::fact(
        "events",
        format!("{about}{} events", thousands(d.events)),
        format!("{}{parts}", d.events),
    );
    let bare = sightings(&d.sightings, |n| n.to_string());
    let sightings = Item::fact("sightings", sightings(&d.sightings, thousands), bare);
    let mut lines = vec![vec![events, sightings]];
    let of = &d.sightings;
    let mut arrivals: Vec<Item> = Vec::new();
    // With no number the line of the sightings has said why.
    let (what, word) = match of.count_at_most {
        Some(_) => ("their count, relays and times", of.no_count()),
        None => {
            let word = of.count.and_then(|_| of.no_relays());
            ("their relays and times", word)
        }
    };
    arrivals.extend(word.map(|word| {
        let why = format!("{what} {}", word.label());
        Item::fact("relays_with_sightings", why.clone(), why)
    }));
    arrivals.extend(of.relays.map(|n| {
        let noun = if n == 1 { "relay" } else { "relays" };
        Item::fact(
            "relays_with_sightings",
            format!("on {} {noun}", thousands(n)),
            n.to_string(),
        )
    }));
    if let (Some(first), Some(last), Some(span_s)) = (of.first_seen_ms, of.last_seen_ms, of.span_s)
    {
        let long = span(span_s.saturating_mul(1000));
        arrivals.push(Item::fact(
            "first_seen",
            format!(
                "received {} → {} UTC, in {long}",
                minute(first),
                minute(last)
            ),
            format!("{} UTC\t{} UTC\t{span_s}", second(first), second(last)),
        ));
    }
    if !arrivals.is_empty() {
        lines.push(arrivals);
    }
    Group {
        name: "data",
        keys: &["data"],
        lines,
    }
}

fn invariants(doc: &DoctorDoc) -> Option<Group> {
    let inv = doc.invariants.as_ref()?;
    let to = doc.invariants_checked_to.as_deref().map(inert);
    let mut items = vec![match &to {
        Some(day) => Item::fact(
            "checked_to",
            format!("checked to insert day {day}, and the open days now"),
            day.clone(),
        ),
        None => Item::fact(
            "checked_to",
            match doc.invariants_not_checked {
                Some(_) => "the open insert days checked now".to_owned(),
                None => "every insert day checked now".to_owned(),
            },
            "now".to_owned(),
        ),
    }];
    items.extend(doc.invariants_not_checked.as_ref().map(|days| {
        Item::fact(
            "not_checked",
            format!("not checked {}", insert_days(days)),
            format!("{}\t{}", inert(&days.from), inert(&days.to)),
        )
    }));
    items.extend(inv.list().into_iter().map(|(key, n)| {
        if doc.prune.is_some() && WRITE_CHAIN.contains(&key) {
            let note = "prune in progress";
            let text = format!("{} {} ({note})", name(key), thousands(n));
            Item::fact(key, text, format!("{n}\t{note}"))
        } else {
            Item::count(key, &name(key), n)
        }
    }));
    items.extend(doc.events_kept_by_prune.map(|n| {
        let note = "with no sighting, not counted";
        Item::fact(
            "events_kept_by_prune",
            format!("events kept by prune {} ({note})", thousands(n)),
            format!("{n}\t{note}"),
        )
    }));
    // The first two and the last two stand alone; the others are short.
    let mut lines: Vec<Vec<Item>> = Vec::new();
    for item in items {
        match lines.last_mut() {
            Some(line) if item.key == "cursors_beyond_acknowledged" => line.push(item),
            _ => lines.push(vec![item]),
        }
    }
    Some(Group {
        name: "invariants",
        keys: &[
            "invariants",
            "invariants_checked_to",
            "invariants_not_checked",
        ],
        lines,
    })
}

/// The sample that stands for a check of every event of the open days (docs/spec/cli.md#doctor-bound).
fn open_day(part: InvariantsPart, style: &Style) -> Group {
    let all = "bigbrotr doctor --full";
    Group {
        name: "open day",
        keys: &["invariants_part"],
        lines: vec![
            vec![
                Item::fact(
                    "events_checked",
                    format!(
                        "a sample: {} events checked",
                        thousands(part.events_checked)
                    ),
                    part.events_checked.to_string(),
                ),
                Item::fact(
                    "epochs_checked",
                    format!(
                        "from {} of {}",
                        count(style, part.epochs_checked),
                        counted(style, part.epochs, "write", "writes")
                    ),
                    format!("{}\t{}", part.epochs_checked, part.epochs),
                ),
            ],
            vec![Item::fact(
                "all",
                format!("{all} checks all"),
                all.to_owned(),
            )],
        ],
    }
}

/// The probe of this host. A part that does not carry the relays is a warning, whose finding has its mark. With `-v`
/// also what decided the state of the disk, one core, and the memory that is free.
fn host(doc: &DoctorDoc, probe: &HostProbe, style: &Style) -> Group {
    let item = |key: &'static str, text: String, bare: String| {
        let of_part = |f: &Finding| f.key.strip_prefix("probe.") == Some(key);
        match doc.findings.iter().any(of_part) {
            true => Item::fact(key, text, bare),
            false => Item::check(key, text, bare, true),
        }
    };
    let or_none = |n: Option<u64>| n.map_or_else(String::new, |n| n.to_string());
    let more = |key, n: u64, of: &str| {
        let text = format!("{} {of}", thousands(n));
        Item::fact(key, text, n.to_string())
    };
    let mut lines = Vec::new();
    if let Some(d) = &probe.disk {
        let bare = format!("{}\t{}", d.synced_writes_per_s, d.needed_per_s);
        let mut line = vec![item("disk", super::host::disk(d), bare)];
        if style.detail {
            line.push(more("best", d.best_per_s, "in the best half second"));
            let others = |n| more("others", n, "operations a second for other programs");
            line.extend(d.others_per_s.map(others));
        }
        lines.push(line);
    }
    let p = &probe.processor;
    let core = p.signatures_per_core_per_s;
    let bare = format!(
        "{}\t{}",
        p.collect_per_s.unwrap_or(core),
        or_none(p.needed_per_s)
    );
    let mut line = vec![item("processor", super::host::processor(p), bare)];
    if style.detail {
        line.push(more("core", core, "for each core"));
    }
    lines.push(line);
    if let Some(m) = &probe.memory {
        let bare = format!("{}\t{}", m.total_bytes, or_none(m.needed_bytes));
        let mut line = vec![item("memory", super::host::memory(m), bare)];
        if style.detail {
            let text = format!("{} GB available", gb1(m.available_bytes));
            let bare = m.available_bytes.to_string();
            line.push(Item::fact("available", text, bare));
        }
        lines.push(line);
    }
    lines.extend(probe.not_measured.iter().map(|what| {
        let what = inert(what);
        let text = format!("not measured: {what}");
        vec![Item::fact("not_measured", text, what)]
    }));
    Group {
        name: "host",
        keys: &["probe"],
        lines,
    }
}

/// The free space, then what stops at which free space.
fn disk(doc: &DoctorDoc) -> Group {
    let d = &doc.disk;
    let percent = format!("{:.1}", d.free_ratio * 100.0);
    let mut lines = vec![vec![
        Item::fact(
            "free_bytes",
            format!("{} free", disk_size(d.free_bytes)),
            d.free_bytes.to_string(),
        ),
        Item::fact(
            "free_ratio",
            format!("{percent} % of the volume"),
            d.free_ratio.to_string(),
        ),
    ]];
    let guard = |key, what: &str, bytes: Option<u64>| {
        bytes.map(|b| {
            let text = format!("{what} at {}", disk_size(b));
            Item::fact(key, text, b.to_string())
        })
    };
    let guards: Vec<Item> = [
        guard(
            "history_guard_bytes",
            "history stops",
            d.history_guard_bytes,
        ),
        guard(
            "collection_guard_bytes",
            "live stops",
            d.collection_guard_bytes,
        ),
        guard("refuse_bytes", "inserts refused", d.refuse_bytes),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !guards.is_empty() {
        lines.push(guards);
    }
    lines.extend(d.epoch_sync.map(|form| {
        let text = match form {
            EpochSync::Once => "one sync for all inserts",
            EpochSync::EachInsert => {
                "a sync of each insert; one for all needs the data folder on ext4 or XFS"
            }
        };
        let value = form.as_str().to_owned();
        vec![Item::fact("insert_sync", text.to_owned(), value)]
    }));
    Group {
        name: "disk",
        keys: &["disk"],
        lines,
    }
}

fn backup(doc: &DoctorDoc, style: &Style) -> Option<Group> {
    let b = doc.backup.as_ref()?;
    let v = &b.verify;
    let failed = doc.findings.iter().any(|f| f.key.starts_with("backup"));
    let last = b.last_ok_ms.map_or_else(
        || "none is complete".to_owned(),
        |ms| format!("last {} UTC", minute(ms)),
    );
    let mut items = vec![
        Item::check("target", inert(&b.target), inert(&b.target), !failed),
        Item::fact(
            "last_ok",
            last,
            b.last_ok_ms
                .map_or_else(|| "none".to_owned(), |ms| ms.to_string()),
        ),
    ];
    // While a partition has no passed proof there is no last proven backup.
    items.extend(match not_proven(style, v.unproven, v.cycle_total) {
        Some(text) => Some(Item::fact(
            "not_proven",
            text,
            format!("{}\t{}", v.unproven, v.cycle_total),
        )),
        None => v.last_proven_ms.map(|ms| {
            Item::fact(
                "last_proven",
                format!("last proven {} UTC", minute(ms)),
                ms.to_string(),
            )
        }),
    });
    items.extend(v.last_failure_ms.map(|ms| {
        Item::fact(
            "last_failure",
            format!("last failed proof {} UTC", minute(ms)),
            ms.to_string(),
        )
    }));
    Some(Group {
        name: "backup",
        keys: &["backup"],
        lines: vec![items],
    })
}
