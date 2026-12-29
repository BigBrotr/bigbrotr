//! What is known of one relay, fact by fact, in the six groups of its fact sheet (docs/spec/web.md#relay). The page of
//! the relay and the comparison write the same facts, so a relay has one form in both.

use bigbrotr_core::doc::{
    Asks, Limitation, MissingWord, Nip11Check, RelayAccess, RelayDoc, StatsRelayDoc,
};
use bigbrotr_core::relay_lines;
use bigbrotr_core::relay_state::{BEING_CHECKED, Words, waits_for_its_check};

use super::fmt;
use super::html::Html;
use super::relay_cells::{self as cells, joined};
use super::state;

/// One row: its group, its name, and its value in each of the documents of one relay. Every relay has the same rows in
/// the same order; a row without a value is not drawn on the page of the relay.
pub(super) struct Fact {
    pub group: &'static str,
    pub name: String,
    pub value: Option<Html>,
    /// A time of the network, which compares only inside one network.
    pub is_latency: bool,
}

/// The provider of the CDN whose edge answers for the relay.
pub(super) fn cdn(doc: &RelayDoc) -> Option<&str> {
    let open = doc
        .latest
        .open
        .as_ref()
        .and_then(|open| open.cdn.as_deref());
    open.or_else(|| doc.latest.geo.as_ref()?.cdn.as_deref())
}

/// Whether this installation measures the relay: a census round checks it.
pub(super) fn is_measured(doc: &RelayDoc) -> bool {
    state::word("health", &doc.missing) != Some(MissingWord::NotMeasured)
}

/// Whether a user unblocked the relay and nothing has checked it since.
fn is_unblocked(doc: &RelayDoc) -> bool {
    waits_for_its_check(doc.state, &doc.state_reason, doc.health, doc.down_since_ms)
}

/// The health word of a relay, and in its place the line of its refusal from the seventh day of a run on
/// (docs/spec/census.md#refusals), that it was unblocked and waits for its check, or why nothing asks it; `None` when it
/// is not measured.
pub(super) fn health(doc: &RelayDoc) -> Option<Html> {
    if let Some(not_asked) = doc.not_asked {
        return Some(state::unknown(not_asked.says(doc.network)));
    }
    if doc.refused.words.is_none() && is_unblocked(doc) {
        return Some(state::unknown(BEING_CHECKED));
    }
    let refuses = doc.refused.words.is_some_and(Words::refuses);
    let line = relay_lines::refused(&doc.refused, &cells::lines()).filter(|_| refuses);
    match line {
        Some(line) => Some(state::unknown(&line)),
        None => doc.health.map(|health| cells::health(health, doc.failing)),
    }
}

/// The pause of a relay that refuses since less than 7 days, which stands beside its health word.
pub(super) fn waits(doc: &RelayDoc) -> Option<Html> {
    let is_paused = doc.refused.words == Some(Words::Paused);
    let line = relay_lines::refused(&doc.refused, &cells::lines()).filter(|_| is_paused);
    line.map(|line| state::unknown(&line))
}

/// The facts of a relay. `month` is the month of the shares over a month, which stands in the name of their rows.
pub(super) fn facts(
    doc: &RelayDoc,
    stats: Option<&StatsRelayDoc>,
    month: Option<&str>,
) -> Vec<Fact> {
    let mut all = Vec::new();
    let mut fact = |group, name: String, value, is_latency| {
        all.push(Fact {
            group,
            name,
            value,
            is_latency,
        });
    };
    let of_month = |name: &str| match month {
        Some(month) => format!("{name}, {month}"),
        None => name.to_owned(),
    };
    let path = cells::path_of(doc.network, cdn(doc));
    let latency = |ms: Option<u64>| {
        let ms = cells::latency(ms?);
        Some(match path {
            Some(path) => cells::based(ms, Html::text(path), None),
            None => ms,
        })
    };
    let reach = stats.and_then(|stats| stats.reach.as_ref());
    fact(
        "Reach",
        "Reachable, 30 d".to_owned(),
        reach.and_then(cells::measured),
        false,
    );
    let rounds = cells::rounds(&doc.open_success);
    let rounds = rounds.map(|rounds| match cells::left_out(&doc.open_success) {
        Some(left_out) => {
            let left_out = fmt::said(&format!("left out: {left_out}"));
            cells::based(rounds, left_out, None)
        }
        None => rounds,
    });
    fact("Reach", "Answered, 7 d".to_owned(), rounds, false);
    let medians = [
        ("Open, median 24 h", doc.latency.open_p50_ms),
        ("Read, median 24 h", doc.latency.read_p50_ms),
    ];
    for (name, ms) in medians {
        fact("Reach", name.to_owned(), latency(ms), true);
    }
    let by_share = doc.reach.as_ref().map(|reach| {
        let of = format!("of {{}} {} relays with a share", doc.network.as_str());
        cells::based(
            fmt::number(reach.place),
            cells::with(&of, fmt::number(reach.places)),
            None,
        )
    });
    fact("Reach", "Place by that share".to_owned(), by_share, false);

    let or_why = |shown: Option<Html>, path: &str| {
        let word = state::word(path, &doc.missing);
        shown.or_else(|| word.map(|word| state::unknown(word.label())))
    };
    let nip11 = doc.latest.nip11.as_ref();
    let limitation = nip11.and_then(|nip11| nip11.limitation.as_ref());
    let reads = doc.access.as_ref().map(reads);
    let reads = or_why(reads, "access").filter(|_| is_measured(doc));
    fact("Access", "Reads".to_owned(), reads, false);
    let writes = doc.writes.as_ref().map(|w| fmt::said(&w.label()));
    let writes = or_why(writes, "writes").filter(|_| is_measured(doc));
    fact("Access", "Writes".to_owned(), writes, false);
    fact(
        "Access",
        "Declared limits".to_owned(),
        limitation.and_then(limits),
        false,
    );

    let keeps = doc.keeps.as_ref().filter(|k| k.audited_ms.is_some());
    let keeps = or_why(keeps.map(cells::measured_horizon), "keeps.audited_ms");
    fact("Keeps", "Goes back".to_owned(), keeps, false);
    let retention = nip11.and_then(|nip11| cells::retention(nip11.retention.as_deref()?));
    fact(
        "Keeps",
        "Declares".to_owned(),
        retention.map(|said| fmt::said(&said)),
        false,
    );
    let collection = doc.collection.as_ref();
    let removals = collection.and_then(|c| c.removals.as_ref());
    let gone = collection.map(|_| cells::gone(removals));
    fact(
        "Keeps",
        of_month("Gone with no cause"),
        or_why(gone, "collection.removals"),
        false,
    );

    let events = collection.and_then(|c| c.events_30d);
    fact(
        "Holds",
        "Events seen, 30 d".to_owned(),
        or_why(events.map(fmt::number), "collection.events_30d"),
        false,
    );
    let no_other = collection.and_then(|c| c.seen_on_no_other.as_ref());
    let no_other = no_other.map(cells::no_other);
    fact(
        "Holds",
        of_month("On no other relay"),
        or_why(no_other, "collection.seen_on_no_other"),
        false,
    );
    let history = collection.map(|c| cells::history(c.history.as_ref()));
    let history = or_why(history, "collection.history");
    fact("Holds", "History".to_owned(), history, false);
    let first = collection.and_then(|c| c.arrived_first.as_ref());
    let first = first.map(|first| {
        let of = format!("of {{}} live events of {}", first.month);
        cells::based(
            fmt::share(first.share),
            cells::with(&of, fmt::number(first.events)),
            Some("The first live arrival at this host, which is no measure of the speed of the relay".to_owned()),
        )
    });
    fact("Holds", "Came from it first".to_owned(), first, false);

    let declared = doc.declared_by.as_ref();
    let authors = declared.map(|d| {
        let names = if d.authors == 1 {
            "author names it"
        } else {
            "authors name it"
        };
        cells::based(fmt::number(d.authors), Html::text(names), None)
    });
    fact(
        "Who writes there",
        "Declared by".to_owned(),
        or_why(authors, "declared_by"),
        false,
    );
    let theirs = declared.and_then(|d| d.events_share).map(fmt::share);
    fact(
        "Who writes there",
        "Events from them".to_owned(),
        theirs,
        false,
    );

    let software = nip11.and_then(software);
    fact("Software", "Software".to_owned(), software, false);
    let declared = nip11.and_then(|nip11| nip11.declared_nips.as_deref());
    let nips = cells::nips(declared, &doc.tested_nips);
    fact(
        "Software",
        "NIPs, strong: seen to work here".to_owned(),
        nips,
        false,
    );
    fact("Software", "Place".to_owned(), place(doc), false);
    let net = doc.latest.net.as_ref();
    let net = net.and_then(|net| {
        let org = net
            .as_org
            .as_deref()
            .map(|org| cells::cut(&fmt::visible(org), 48));
        let of = format!("AS {} {}", net.asn?, org.unwrap_or_default());
        let edge = if net.edge == Some(true) {
            " (edge network)"
        } else {
            ""
        };
        Some(Html::text(&format!("{}{edge}", of.trim_end())))
    });
    fact("Software", "Network of the address".to_owned(), net, false);
    all
}

/// The software and the version that the relay declares.
pub(super) fn software(nip11: &Nip11Check) -> Option<Html> {
    cells::software(nip11.software.as_deref(), nip11.version.as_deref())
}

/// What a reader needs, each thing as the relay asked for it here before as its document states it.
fn reads(access: &RelayAccess) -> Html {
    let seen = |asks: &Asks| access.seen.as_ref().is_some_and(|s| s.contains(asks));
    let asks: Vec<String> = access
        .asks
        .iter()
        .map(|asks| {
            let what = match asks {
                Asks::Auth => "a login (NIP-42)",
                Asks::Payment => "a payment",
            };
            let from = if seen(asks) {
                "as it asked here"
            } else {
                "as declared"
            };
            format!("{what}, {from}")
        })
        .collect();
    fmt::said(&match asks.is_empty() {
        true => "open, as the last check saw".to_owned(),
        false => asks.join("; "),
    })
}

/// Each limit that the relay declares, `max_limit 500`, but the two that say what a reader needs.
fn limits(limitation: &Limitation) -> Option<Html> {
    let limits = declared(limitation).into_iter();
    let limits = limits.filter(|(name, _)| name != "auth_required" && name != "payment_required");
    let limits: Vec<Html> = limits
        .enumerate()
        .map(|(i, (name, value))| {
            let between = if i == 0 { "" } else { " · " };
            joined(&[
                Html::text(between),
                code(&name),
                fmt::said(&format!(" {value}")),
            ])
        })
        .collect();
    (!limits.is_empty()).then(|| joined(&limits))
}

/// The fields of `limitation` that the relay states, each with its value in words.
pub(super) fn declared(limitation: &Limitation) -> Vec<(String, String)> {
    let Ok(serde_json::Value::Object(fields)) = serde_json::to_value(limitation) else {
        return Vec::new();
    };
    let said = |value: serde_json::Value| match value.as_u64() {
        Some(n) => fmt::count(n),
        None => value.to_string(),
    };
    fields
        .into_iter()
        .map(|(name, value)| (name, said(value)))
        .collect()
}

pub(super) fn code(text: &str) -> Html {
    #[derive(askama::Template)]
    #[template(source = "<code>{{ text }}</code>", ext = "html")]
    struct Code<'a> {
        text: &'a str,
    }
    Html::of(&Code { text })
}

/// The country of the address that answered; the edge of a CDN has none of the relay.
fn place(doc: &RelayDoc) -> Option<Html> {
    if let Some(cdn) = cdn(doc) {
        return Some(fmt::said(&format!("behind the CDN {}", fmt::visible(cdn))));
    }
    let country = doc.latest.geo.as_ref()?.country.as_deref()?;
    let under = "of the address that answered";
    Some(cells::based(
        Html::text(&fmt::visible(country)),
        Html::text(under),
        None,
    ))
}
