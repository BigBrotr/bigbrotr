//! The lines of `relay show` on what the relay keeps, asks and does with an event (docs/spec/cli.md#relay), each from its
//! part of `bigbrotr.relay/1`. A value that is not there says why in the word of `missing`, never as a 0.

use bigbrotr_core::doc::{
    Asks, CheckStatus, DmWithoutAuth, KindKept, Limitation, Missing, MissingWord, RelayAccess,
    RelayDoc, RelayItem, RelayWrites, Removals, Written,
};

use crate::cli::Style;
use crate::render::checked;
use crate::render::form::{DASH, DOT, count, counted, day, minute, percent, word};
use crate::render::inert::{inert_field, inert_line};
use crate::render::screen::{WIDTH, words, wrap};

/// A label and the groups of its facts.
type Line = (&'static str, Vec<Vec<String>>);

/// The lines in their order: what was seen on it, what it keeps, what it asks, what it does, how it is set up.
pub(crate) fn lines(style: &Style, doc: &RelayDoc) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    lines.extend(collection(style, doc));
    lines.extend(removals(style, doc));
    lines.push(("keeps", keeps(style, doc)));
    lines.push(("access", access(style, doc)));
    lines.push(("writes", vec![writes(style, doc)]));
    lines.extend(declared_by(style, doc));
    lines.extend(reach(style, doc));
    lines.extend(setup(style, doc));
    lines
}

/// The word of `missing` for the field `path`; none for a field that is there or that says nothing.
fn missing(doc: &RelayDoc, path: &str) -> Option<MissingWord> {
    word_of(&doc.missing, path)
}

fn word_of(missing: &Missing, path: &str) -> Option<MissingWord> {
    let of = missing.0.iter().find(|(p, _)| p == path);
    of.map(|(_, word)| *word)
}

/// `access`, `writes`, `keeps` and `declared_by` of one relay of `relay list`, the last a number of authors.
pub(crate) fn of_item(style: &Style, item: &RelayItem) -> [String; 4] {
    let why = |path: &str| word_of(&item.missing, path).map_or(DASH, |word| word.label());
    let keeps = item.keeps.as_ref().map(|k| {
        let declared = k.declared_label().map(|d| format!(", {d}"));
        k.measured_label() + &declared.unwrap_or_default()
    });
    let access = item.access.as_ref().map(RelayAccess::label);
    let writes = item.writes.as_ref().map(RelayWrites::label);
    let authors = item.declared_by.as_ref().map(|d| count(style, d.authors));
    [
        access.unwrap_or_else(|| why("access").to_owned()),
        writes.unwrap_or_else(|| why("writes").to_owned()),
        keeps.unwrap_or_else(|| why("keeps").to_owned()),
        authors.unwrap_or_else(|| why("declared_by").to_owned()),
    ]
}

/// The lines that `relay list -v` prints under a relay, why nothing asks it first.
pub(crate) fn under_row(style: &Style, item: &RelayItem) -> Vec<String> {
    let [access, writes, keeps, _] = of_item(style, item);
    let mut facts = vec![
        format!("access {access}"),
        format!("writes {writes}"),
        format!("keeps {keeps}"),
    ];
    let authors = item.declared_by.as_ref().map(|d| d.authors);
    facts
        .extend(authors.map(|n| format!("declared by {}", counted(style, n, "author", "authors"))));
    let dm = item.dm_without_auth.as_ref();
    facts.extend(dm.map(|_| DmWithoutAuth::LABEL.to_owned()));
    let not_asked = item.not_asked.map(|word| word.says(item.network));
    let not_asked = not_asked
        .into_iter()
        .flat_map(|says| words(says, WIDTH - 2));
    not_asked.chain(wrap(&facts, DOT, WIDTH - 2)).collect()
}

fn collection(style: &Style, doc: &RelayDoc) -> Option<Line> {
    let c = doc.collection.as_ref()?;
    let mut facts = Vec::new();
    match (c.events_30d, missing(doc, "collection.events_30d")) {
        (Some(n), _) => facts.push(format!(
            "seen in 30 d {}",
            counted(style, n, "event", "events")
        )),
        (None, Some(why)) => facts.push(format!("events in 30 d {}", why.label())),
        (None, None) => {}
    }
    let mut beside = Vec::new();
    if let Some(s) = &c.seen_on_no_other {
        facts.push(format!(
            "on no other relay in {}: {}",
            inert_line(&s.month),
            percent(s.share)
        ));
        beside.extend(s.relays_covered.map(|n| {
            format!(
                "beside {} that covered it",
                counted(style, n, "relay", "relays")
            )
        }));
        beside.extend((s.low_coverage == Some(true)).then(|| "low coverage".to_owned()));
        let known = s.declared.yes + s.declared.no;
        beside.extend(
            share(s.declared.yes, known).map(|yes| format!("{yes} declared by the author")),
        );
    }
    if let Some(a) = &c.arrived_first {
        beside.push(format!(
            "{} of its live events came here from it first in {}",
            percent(a.share),
            inert_line(&a.month)
        ));
    }
    (!facts.is_empty()).then(|| ("collection", vec![facts, beside]))
}

fn removals(style: &Style, doc: &RelayDoc) -> Option<Line> {
    let collection = doc.collection.as_ref()?;
    let Some(r) = &collection.removals else {
        let why = missing(doc, "collection.removals")?;
        return Some(("removals", vec![vec![why.label().to_owned()]]));
    };
    let month = inert_line(&r.month);
    if r.audited == 0 {
        let not = MissingWord::NotAudited.label();
        return Some(("removals", vec![vec![format!("{month}: {not}")]]));
    }
    let deleted = r.deleted.map(|n| count(style, n)).unwrap_or_else(|| {
        let why = missing(doc, "collection.removals.deleted");
        why.map_or(DASH, |word| word.label()).to_owned()
    });
    let told = vec![
        format!("{month}: superseded {}", count(style, r.superseded)),
        format!("deleted {deleted}"),
        format!("expired {}", count(style, r.expired)),
        format!("retention {}", count(style, r.retention)),
    ];
    let unexplained = format!(
        "unexplained {} ({})",
        count(style, r.unexplained),
        share_of_audited(style, r)
    );
    Some((
        "removals",
        vec![
            told,
            vec![unexplained, format!("back {}", count(style, r.back))],
        ],
    ))
}

/// The unexplained share of a relay with an audit. Not the count `unexplained` over the audited ids: that one has the
/// copies too that the walks found gone where no audit was.
pub(super) fn share_of_audited(style: &Style, r: &Removals) -> String {
    let share = match r.unexplained_share {
        // no 0: these are rows that were lost
        Some(share) if share > 0.0 && share < 0.001 => "under 0.1 %".to_owned(),
        share => share.map_or(DASH.to_owned(), percent),
    };
    format!("{share} of {} audited", count(style, r.audited))
}

/// What the audits measured beside what the document states.
fn keeps(style: &Style, doc: &RelayDoc) -> Vec<Vec<String>> {
    let Some(k) = &doc.keeps else {
        let why = missing(doc, "keeps").unwrap_or(MissingWord::NotAudited);
        return vec![vec![why.label().to_owned()]];
    };
    let mut measured = vec![k.measured_label()];
    measured.extend(k.audited_ms.map(|at| format!("audited {}", day(at))));
    let nip11 = doc.latest.nip11.as_ref();
    let codes = nip11.map_or(&[][..], |n| &n.conformance_errors);
    let mut groups = vec![measured];
    // the label names one kind, and of more only their number
    if k.kinds.len() > 1 {
        groups.push(k.kinds.iter().map(KindKept::label).collect());
    }
    groups.push(vec![checked::retention(
        style,
        k.declared.as_deref(),
        codes,
    )]);
    groups
}

fn access(style: &Style, doc: &RelayDoc) -> Vec<Vec<String>> {
    let Some(a) = &doc.access else {
        let why = missing(doc, "access").unwrap_or(MissingWord::NotMeasured);
        return vec![vec![why.label().to_owned()]];
    };
    let named = |asks: &[Asks]| {
        let asks: Vec<&str> = asks
            .iter()
            .map(|a| match a {
                Asks::Auth => "a login",
                Asks::Payment => "a payment",
            })
            .collect();
        match asks.is_empty() {
            true => "nothing".to_owned(),
            false => asks.join(" and "),
        }
    };
    let mut facts = vec![format!("asks for {}", named(&a.asks))];
    // where the two sources agree the one sentence is enough
    if a.stated != a.seen {
        facts.push(match &a.stated {
            Some(stated) => format!("its document states {}", named(stated)),
            None => "no document states it".to_owned(),
        });
        facts.push(match &a.seen {
            Some(seen) => format!("its answers asked for {}", named(seen)),
            None => "no answer to read it from".to_owned(),
        });
    }
    let mut groups = vec![facts];
    groups.extend(doc.dm_without_auth.as_ref().map(|d| {
        let label = DmWithoutAuth::LABEL;
        let events = counted(style, d.events, "event", "events");
        vec![format!("{label}: {events} in {}", inert_line(&d.last))]
    }));
    groups
}

fn writes(style: &Style, doc: &RelayDoc) -> Vec<String> {
    let Some(w) = &doc.writes else {
        let why = missing(doc, "writes").unwrap_or(MissingWord::NotTested);
        return vec![why.label().to_owned()];
    };
    let mut facts = vec![w.label()];
    let why = w
        .reason
        .filter(|_| matches!(w.word, Written::Refused | Written::NoAnswer));
    facts.extend(why.map(|r| inert_field(style, &word(&r))));
    facts.push(format!("{} UTC", minute(w.at_ms)));
    facts
}

fn declared_by(style: &Style, doc: &RelayDoc) -> Option<Line> {
    let Some(d) = &doc.declared_by else {
        let why = missing(doc, "declared_by")?;
        return Some(("declared", vec![vec![why.label().to_owned()]]));
    };
    let mut facts = vec![format!(
        "by {} in their relay lists",
        counted(style, d.authors, "author", "authors")
    )];
    facts.extend(
        d.events_share
            .map(|s| format!("{} of its events are theirs", percent(s))),
    );
    Some(("declared", vec![facts]))
}

fn reach(style: &Style, doc: &RelayDoc) -> Option<Line> {
    let r = doc.reach.as_ref()?;
    let place = format!(
        "place {} of {} on {}",
        count(style, r.place),
        count(style, r.places),
        inert_line(&word(&doc.network))
    );
    let days = r.measured_s / 86_400;
    let facts = vec![
        format!(
            "reachable {} of the time measured",
            percent(r.reachable_share)
        ),
        format!("{} measured", counted(style, days, "day", "days")),
        place,
    ];
    Some(("reach", vec![facts]))
}

/// The lines of the last checks of its setup: `nip11`, `ssl`, `dns · http`, `net · geo`. No line for a check that never
/// ran.
fn setup(style: &Style, doc: &RelayDoc) -> Vec<Line> {
    let l = &doc.latest;
    let failed = |status: CheckStatus, reason: Option<&String>, text: Option<&String>| {
        let why = [reason.map(|r| checked::reason(r)), text.cloned()];
        let why: Vec<String> = why
            .into_iter()
            .flatten()
            .map(|t| inert_field(style, &t))
            .collect();
        let is = if status == CheckStatus::Fail {
            "failed"
        } else {
            "not known"
        };
        match why.is_empty() {
            true => is.to_owned(),
            false => format!("{is}: {}", why.join(": ")),
        }
    };
    let mut lines: Vec<Line> = Vec::new();
    if let Some(n) = &l.nip11 {
        let at = format!("fetched {} UTC", minute(n.at_ms));
        if n.status == CheckStatus::Ok {
            let first = vec![
                checked::software(
                    style,
                    (n.software.as_deref(), n.version.as_deref()),
                    &n.conformance_errors,
                ),
                at,
            ];
            let mut nips = vec![checked::nips(
                style,
                n.declared_nips.as_deref(),
                &n.conformance_errors,
            )];
            nips.extend(tested(&doc.tested_nips));
            let limits = checked::limits(
                style,
                n.limitation
                    .as_ref()
                    .filter(|l| **l != Limitation::default()),
            );
            let errors = checked::errors(style, &n.conformance_errors);
            lines.push((
                "nip11",
                vec![first, nips, limits, errors.into_iter().collect()],
            ));
        } else {
            let why = failed(n.status, n.reason.as_ref(), n.reason_text.as_ref());
            lines.push(("nip11", vec![vec![why, format!("{} UTC", minute(n.at_ms))]]));
        }
    }
    if let Some(c) = &l.ssl {
        let mut facts = Vec::new();
        if c.status != CheckStatus::Ok {
            facts.push(failed(c.status, c.reason.as_ref(), c.reason_text.as_ref()));
        }
        facts.extend(checked::certificate(
            style,
            (&c.verify, &c.issuer, c.not_after_ms),
            c.at_ms,
        ));
        lines.push(("ssl", vec![facts]));
    }
    let mut dns_http = Vec::new();
    if let Some(d) = &l.dns {
        dns_http.extend(match d.status {
            CheckStatus::Ok => checked::records(style, (Some(&d.a), Some(&d.aaaa))),
            _ => vec![format!(
                "dns {}",
                failed(d.status, d.reason.as_ref(), d.reason_text.as_ref())
            )],
        });
    }
    dns_http.extend(
        l.open
            .as_ref()
            .and_then(|o| o.cdn.as_ref())
            .map(|c| checked::behind(style, c)),
    );
    if let Some(h) = &l.http {
        dns_http.extend(match h.status {
            CheckStatus::Ok => checked::answered(style, h.http_status, h.server.as_ref()),
            _ => vec![format!(
                "http {}",
                failed(h.status, h.reason.as_ref(), h.reason_text.as_ref())
            )],
        });
    }
    if !dns_http.is_empty() {
        lines.push(("dns · http", vec![dns_http]));
    }
    let mut place = Vec::new();
    if let Some(n) = l.net.as_ref().filter(|n| n.status == CheckStatus::Ok) {
        let edge = n.edge == Some(true);
        place.extend(checked::network(
            style,
            (n.asn, edge),
            (n.as_org.as_ref(), None),
        ));
    }
    if let Some(g) = l.geo.as_ref().filter(|g| g.status == CheckStatus::Ok) {
        place.extend(g.country.as_ref().map(|c| inert_field(style, c)));
    }
    if !place.is_empty() {
        lines.push(("net · geo", vec![place]));
    }
    lines
}

/// `tested 11 77`: the NIPs whose behaviour this installation saw.
fn tested(nips: &[u16]) -> Option<String> {
    let nips: Vec<String> = nips.iter().map(u16::to_string).collect();
    (!nips.is_empty()).then(|| format!("tested {}", nips.join(" ")))
}

/// `part / whole` in per cent; none with no whole.
fn share(part: u64, whole: u64) -> Option<String> {
    (whole > 0).then(|| percent(crate::render::form::ratio(part, whole)))
}
