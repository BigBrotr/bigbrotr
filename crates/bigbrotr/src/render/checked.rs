//! The words for what was seen of a relay: of its document, its certificate, its addresses and its network.
//! `relay check` and `relay show` say them alike.

use bigbrotr_core::doc::{KindRange, Limitation, RetentionEntry};

use crate::cli::Style;
use crate::render::form::{count, counted, day, span};
use crate::render::inert::inert_field;

/// More NIPs, errors or addresses than this are a number.
const NAMED: usize = 16;
/// The start of the code of a field that takes too many bytes to be a fact.
const LONG: &str = "long:";
/// The start of the code of a field of another type than that of NIP-11.
const TYPE: &str = "type:";

/// The words of a reason of `checks`: those that a person cannot read as they are.
pub(crate) fn reason(token: &str) -> String {
    match token {
        "disabled" => "turned off",
        "no-database" => "no address database is set",
        "not-applicable" => "it means nothing for this relay",
        "dependency" => "a check before it gave nothing",
        "monitor" => "this side can be at fault",
        _ => return token.replace('-', " "),
    }
    .to_owned()
}

/// The address is that of a CDN: what it says of the relay is what its edge says.
pub(crate) fn behind(style: &Style, cdn: &str) -> String {
    format!("behind CDN {}", inert_field(style, cdn))
}

/// Why no value of the field `field` is shown: the document states none, `none`, or one of more bytes than a fact keeps,
/// or of a type that NIP-11 does not give it (docs/spec/census.md#nip11-rules).
fn absent(errors: &[String], field: &str, named: &str, none: &str) -> String {
    let has = |start| errors.iter().any(|e| e.strip_prefix(start) == Some(field));
    if has(LONG) {
        format!("{named} over 4,096 bytes: not kept")
    } else if has(TYPE) {
        format!("{named} not readable")
    } else {
        none.to_owned()
    }
}

/// `declares NIPs 1 11 42`.
pub(crate) fn nips(style: &Style, nips: Option<&[u16]>, errors: &[String]) -> String {
    match nips {
        None | Some([]) => absent(errors, "supported_nips", "declared NIPs", "declares no NIP"),
        Some(nips) if nips.len() > NAMED => {
            let n = nips.len().try_into().unwrap_or(u64::MAX);
            format!("declares {} NIPs", count(style, n))
        }
        Some(nips) => {
            let nips: Vec<String> = nips.iter().map(u16::to_string).collect();
            format!("declares NIPs {}", nips.join(" "))
        }
    }
}

/// What the document breaks of NIP-11, which has no limit of a field: those over one are said where the field stands.
pub(crate) fn errors(style: &Style, errors: &[String]) -> Option<String> {
    let broken = errors.iter().filter(|e| !e.starts_with(LONG));
    let shown = broken.take(NAMED).map(|e| inert_field(style, e));
    let shown: Vec<String> = shown.collect();
    (!shown.is_empty()).then(|| format!("errors of NIP-11: {}", shown.join(", ")))
}

/// `strfry 1.0.4`: the last part of a software that is a URL, without its `.git`.
pub(crate) fn software(
    style: &Style,
    (software, version): (Option<&str>, Option<&str>),
    errors: &[String],
) -> String {
    let Some(software) = software.filter(|s| !s.is_empty()) else {
        return absent(errors, "software", "software", "software not stated");
    };
    let last = software.trim_end_matches('/').rsplit('/').next();
    let name = last.unwrap_or(software).trim_end_matches(".git");
    let version = match version {
        Some(version) => format!(" {version}"),
        None => absent(errors, "version", ", version", ""),
    };
    inert_field(style, &format!("{name}{version}"))
}

/// The limits that a client meets, in words.
pub(crate) fn limits(style: &Style, limits: Option<&Limitation>) -> Vec<String> {
    let Some(l) = limits else {
        return Vec::new();
    };
    let mut facts = Vec::new();
    facts.extend(
        l.max_limit
            .map(|n| format!("at most {} an answer", counted(style, n, "event", "events"))),
    );
    facts.extend(
        l.max_message_length
            .map(|n| format!("messages up to {} B", count(style, n))),
    );
    facts.extend((l.auth_required == Some(true)).then(|| "asks for a login".to_owned()));
    facts.extend((l.payment_required == Some(true)).then(|| "asks for a payment".to_owned()));
    facts.extend((l.restricted_writes == Some(true)).then(|| "restricts writes".to_owned()));
    facts
}

/// The declared `retention`: how long the relay says that it keeps which kinds.
pub(crate) fn retention(
    style: &Style,
    retention: Option<&[RetentionEntry]>,
    errors: &[String],
) -> String {
    let entry = |e: &RetentionEntry| {
        let kinds = e
            .kinds
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|k| match k {
                KindRange::One(k) => k.to_string(),
                KindRange::Range([from, to]) => format!("{from}-{to}"),
            });
        let kinds: Vec<String> = kinds.collect();
        let mut keeps = Vec::new();
        keeps.extend(e.time.flatten().map(|s| span(s.saturating_mul(1_000))));
        keeps.extend(
            e.count
                .flatten()
                .map(|n| counted(style, n, "event", "events")),
        );
        let keeps = match (keeps.is_empty(), e.time) {
            (true, Some(None)) => "without end".to_owned(),
            (true, _) => "not said how long".to_owned(),
            (false, _) => keeps.join(" or "),
        };
        match kinds.is_empty() {
            true => keeps,
            false => format!("kinds {}: {keeps}", kinds.join(" ")),
        }
    };
    match retention {
        None | Some([]) => absent(errors, "retention", "retention", "retention not stated"),
        Some(all) if all.len() > NAMED => {
            format!(
                "retention stated in {} entries",
                count(style, all.len().try_into().unwrap_or(0))
            )
        }
        Some(all) => {
            let all: Vec<String> = all.iter().map(entry).collect();
            format!("states that it keeps {}", all.join(", "))
        }
    }
}

/// The status and the `Server` header of the answer that opened the socket.
pub(crate) fn answered(style: &Style, status: Option<u16>, server: Option<&String>) -> Vec<String> {
    let mut facts: Vec<String> = status.iter().map(|s| format!("http {s}")).collect();
    facts.extend(server.map(|s| match s.is_empty() {
        true => "no Server header".to_owned(),
        false => format!("server {}", inert_field(style, s)),
    }));
    facts
}

/// The addresses of the host name, `no AAAA` for a kind with none.
pub(crate) fn records(
    style: &Style,
    (a, aaaa): (Option<&Vec<String>>, Option<&Vec<String>>),
) -> Vec<String> {
    let of = |name: &str, of: &Vec<String>| match of.len() {
        0 => format!("no {name}"),
        1..=NAMED => {
            let of: Vec<String> = of.iter().map(|a| inert_field(style, a)).collect();
            format!("{name} {}", of.join(" "))
        }
        n => format!("{} {name}", count(style, n.try_into().unwrap_or(u64::MAX))),
    };
    let both = [("A", a), ("AAAA", aaaa)].into_iter();
    both.filter_map(|(name, records)| Some(of(name, records?)))
        .collect()
}

/// The verdict on the certificate, who gave it, and its end as seen at `at_ms`.
pub(crate) fn certificate(
    style: &Style,
    (verify, issuer, not_after_ms): (&Option<String>, &Option<String>, Option<i64>),
    at_ms: i64,
) -> Vec<String> {
    let mut facts = Vec::new();
    facts.extend(
        verify
            .as_ref()
            .map(|v| format!("verify {}", inert_field(style, v))),
    );
    facts.extend(issuer.as_ref().map(|i| inert_field(style, i)));
    facts.extend(not_after_ms.map(|end| match end < at_ms {
        true => format!("expired {}", day(end)),
        false => format!("expires {}", day(end)),
    }));
    facts
}

/// The network of an address: `AS64500`, who runs it, its prefix; the edge of a CDN says so, as it is not that of the
/// relay's host.
pub(crate) fn network(
    style: &Style,
    (asn, edge): (Option<u32>, bool),
    (org, prefix): (Option<&String>, Option<&String>),
) -> Vec<String> {
    let mut facts = Vec::new();
    let of = if edge { "edge network " } else { "" };
    facts.extend(asn.map(|n| format!("{of}AS{n}")));
    facts.extend(org.into_iter().chain(prefix).map(|t| inert_field(style, t)));
    facts
}
