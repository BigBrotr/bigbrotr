//! The text of `bigbrotr meta` (docs/spec/cli.md#short-commands): `bigbrotr.meta/1`, one line for each thing that a
//! person asks of an installation.

use std::fmt::Write;

use bigbrotr_core::doc::{CollectPeriod, CollectionOf, CollectionRole, MetaDoc, Vantage};

use super::form::{DASH, DOT, counted, day, or_dash, word};
use super::inert::inert_line;
use crate::cli::Style;

pub(crate) fn meta(doc: &MetaDoc, style: &Style) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{}", doc.source);
    let mut line = |label: &str, value: String| {
        let _ = writeln!(s, "{label:<14}{value}");
    };
    let commit = doc.software.commit.as_ref();
    let commit = commit.map_or_else(String::new, |c| format!(" (commit {c})"));
    line(
        "version",
        format!("bigbrotr {}{commit}", doc.software.version),
    );
    line("access", word(&doc.access_mode));
    if let Some(contact) = &doc.identity.contact {
        line("contact", contact.clone());
    }
    if let Some(vantage) = &doc.vantage {
        line("measures from", measures_from(vantage));
    }
    line("runs", runs(doc, style));
    line("record", record(doc));
    line("surfaces", surfaces(doc));
    let mut label = "configured";
    for period in doc.collect.iter().flatten() {
        line(label, configured(period));
        label = "";
    }
    let mut label = "imports";
    for run in doc.imports.iter().flatten() {
        let name = inert_line(&run.name);
        line(label, format!("{}  {name}  {}", run.import_id, run.day));
        label = "";
    }
    if doc.record.is_none() {
        line("", "ClickHouse does not answer: the record, the configuration periods and the imports are not read".to_owned());
    }
    s
}

/// `AS 24940 · area u0 · IPv4 and IPv6`: the place of which every latency and every "does not answer" is a fact.
fn measures_from(v: &Vantage) -> String {
    let families: Vec<String> = v.families.iter().map(|f| f.replace('v', "IPv")).collect();
    let parts = [
        v.asn.map(|asn| format!("AS {asn}")),
        v.geohash.as_ref().map(|area| format!("area {area}")),
        (!families.is_empty()).then(|| families.join(" and ")),
    ];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    inert_line(&parts.join(DOT))
}

/// `collect, census · every relay of the registry`.
fn runs(doc: &MetaDoc, style: &Style) -> String {
    let c = &doc.collection;
    let roles: Vec<String> = c.roles.iter().map(word).collect();
    let roles = match roles.as_slice() {
        [] => "no role that asks relays".to_owned(),
        _ => roles.join(", "),
    };
    let scope = match (c.scope, c.relays) {
        (CollectionOf::List, Some(n)) => counted(style, n, "listed relay", "listed relays"),
        _ => "every relay of the registry".to_owned(),
    };
    let kinds = if c.roles.contains(&CollectionRole::Collect) {
        ""
    } else {
        " · collects no event"
    };
    format!("{roles}{DOT}{scope}{kinds}")
}

fn record(doc: &MetaDoc) -> String {
    let Some(record) = &doc.record else {
        return DASH.to_owned();
    };
    let days = match (&record.first_insert_day, &record.complete_to) {
        (Some(first), Some(last)) => format!("insert days {first} to {last}"),
        _ => "no complete insert day yet".to_owned(),
    };
    let months = record.covered_months.as_ref();
    let months = or_dash(months, |[a, b]| format!("{a} to {b}"));
    format!("{days}{DOT}months covered {months}")
}

fn surfaces(doc: &MetaDoc) -> String {
    let on = |name: &str, on: bool| format!("{name} {}", if on { "on" } else { "off" });
    let s = &doc.surfaces;
    [
        on("api", s.api),
        on("web", s.web),
        format!("census {}", word(&s.census)),
        on("geo", s.geo),
        on("NIP-66", s.nip66),
    ]
    .join(DOT)
}

/// `2026-01-02 to now  e67d23e7820c  provenance all  since all  clearnet  default full, encrypted lean`.
fn configured(p: &CollectPeriod) -> String {
    let to = p.to_ms.map_or_else(|| "now".to_owned(), day);
    let networks: Vec<String> = p.networks.iter().map(word).collect();
    let levels: Vec<String> = p.levels.iter().map(|(k, l)| format!("{k} {l}")).collect();
    format!(
        "{} to {to}  {}  provenance {}  since {}  {}  {}",
        day(p.from_ms),
        p.config_hash,
        word(&p.provenance),
        p.since,
        networks.join(", "),
        levels.join(", ")
    )
}
