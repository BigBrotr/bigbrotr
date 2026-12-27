//! The text of one check of the census (docs/spec/census.md#checks): the facts of its line, after the name of the
//! check. `relay check` prints one line of each, and `relay show` those of the last ones.

use bigbrotr_core::doc::{
    CheckItem, CheckStatus, CheckType, KindRange, Limitation, RetentionEntry,
};

use crate::cli::Style;
use crate::render::form::{count, counted, day, span, word};
use crate::render::inert::{inert_field, inert_line};
use crate::render::mark::Mark;

/// More NIPs, errors or addresses than this are a number.
const NAMED: usize = 16;
/// The start of the code of a field that takes too many bytes to be a fact.
const LONG: &str = "long:";

/// The name of the check in the first column.
pub(crate) fn name(kind: CheckType) -> String {
    word(&kind)
}

/// The facts of the check `c`: how it ended and its time, then what it found. A text of the relay is inert.
pub(crate) fn facts(style: &Style, c: &CheckItem) -> Vec<String> {
    let mark = match c.status {
        CheckStatus::Ok => Some(Mark::Done),
        CheckStatus::Fail => Some(Mark::Refused),
        CheckStatus::Unknown => Some(Mark::Attention),
        CheckStatus::Skip => None,
    };
    let mark = mark.map_or(String::new(), |m| format!("{} ", m.show(style)));
    let took = c.ms.map(|ms| match ms {
        0..1_000 => format!("{ms} ms"),
        _ => span(ms),
    });
    let mut facts = Vec::new();
    if c.status != CheckStatus::Ok {
        // the text of a check that is turned off names the key that does it
        let token = c.reason.as_deref();
        let token = token.filter(|r| *r != "disabled" || c.reason_text.is_none());
        let why = [token.map(reason), c.reason_text.clone()];
        let why = why.into_iter().flatten().map(|t| inert_field(style, &t));
        let status = match c.status {
            CheckStatus::Skip => "not run",
            CheckStatus::Unknown => "not known",
            CheckStatus::Fail | CheckStatus::Ok => "failed",
        };
        let said: Vec<String> = std::iter::once(status.to_owned()).chain(why).collect();
        facts.push(said.join(": "));
    }
    if c.status != CheckStatus::Skip {
        facts.extend(took);
        facts.extend(match c.kind {
            CheckType::Open => open(style, c),
            CheckType::Read => read(style, c),
            CheckType::Nip11 => nip11(style, c),
            CheckType::Http => http(style, c),
            CheckType::Dns => dns(style, c),
            CheckType::Ssl => ssl(style, c),
            CheckType::Net => net(style, c),
            CheckType::Geo => c.country.iter().map(|c| inert_field(style, c)).collect(),
            CheckType::Write | CheckType::Stored | CheckType::Retained => Vec::new(),
        });
    }
    if facts.is_empty() {
        facts.push("done".to_owned());
    }
    facts[0].insert_str(0, &mark);
    facts
}

/// The words of a reason of `checks`: those that a person cannot read as they are.
pub(crate) fn reason(token: &str) -> String {
    match token {
        "disabled" => "turned off",
        "no-database" => "no address database is set",
        "not-applicable" => "it means nothing for this relay",
        "dependency" => "a check before it failed",
        "monitor" => "the network of this host failed",
        _ => return token.replace('-', " "),
    }
    .to_owned()
}

/// The address is that of a CDN: what it says of the relay is what its edge says.
pub(crate) fn behind(style: &Style, cdn: &str) -> String {
    format!("behind CDN {}", inert_field(style, cdn))
}

fn open(style: &Style, c: &CheckItem) -> Vec<String> {
    let mut facts = Vec::new();
    if let Some(ip) = &c.ip {
        let family = c.family.as_ref().map_or(String::new(), |f| format!(" {f}"));
        facts.push(inert_line(&format!("{ip}{family}")));
    }
    facts.extend(c.cdn.as_ref().map(|c| behind(style, c)));
    if let Some(p) = &c.phases_ms {
        let phases = [
            ("dns", p.dns),
            ("tcp", p.tcp),
            ("tls", p.tls),
            ("upgrade", p.upgrade),
        ];
        let told = phases.iter().filter_map(|(name, ms)| Some((name, (*ms)?)));
        facts.extend(told.map(|(name, ms)| format!("{name} {ms}")));
    }
    facts
}

fn read(style: &Style, c: &CheckItem) -> Vec<String> {
    let events = |n: u32| match (n, c.status) {
        (n, CheckStatus::Ok) => format!(
            "{} before EOSE",
            counted(style, n.into(), "event", "events")
        ),
        (n, _) => counted(style, n.into(), "event", "events"),
    };
    c.events.map(events).into_iter().collect()
}

/// What the document states: declared, not measured.
fn nip11(style: &Style, c: &CheckItem) -> Vec<String> {
    if c.status != CheckStatus::Ok {
        return Vec::new();
    }
    let codes = c.conformance_errors.as_deref().unwrap_or_default();
    let stated = (c.software.as_deref(), c.version.as_deref());
    let mut facts = vec![
        software(style, stated, codes),
        nips(style, c.declared_nips.as_deref(), codes),
    ];
    facts.extend(limits(style, c.limitation.as_ref()));
    facts.push(retention(style, c.retention.as_deref(), codes));
    facts.extend(errors(style, codes));
    facts
}

/// Why no value of the field `field` is shown: the document states none, `none`, or one of more bytes than a fact keeps
/// (docs/spec/census.md#nip11-rules).
fn absent(errors: &[String], field: &str, named: &str, none: &str) -> String {
    match errors.iter().any(|e| e.strip_prefix(LONG) == Some(field)) {
        true => format!("{named} over 4,096 bytes: not kept"),
        false => none.to_owned(),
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

fn http(style: &Style, c: &CheckItem) -> Vec<String> {
    answered(style, c.http_status, c.server.as_ref())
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

fn dns(style: &Style, c: &CheckItem) -> Vec<String> {
    records(style, (c.a.as_ref(), c.aaaa.as_ref()))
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

fn ssl(style: &Style, c: &CheckItem) -> Vec<String> {
    certificate(style, (&c.verify, &c.issuer, c.not_after_ms), c.at_ms)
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

fn net(style: &Style, c: &CheckItem) -> Vec<String> {
    let edge = c.edge == Some(true);
    network(style, (c.asn, edge), (c.as_org.as_ref(), c.prefix.as_ref()))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::screens::TTY;

    // Property: a field that the document states in more bytes than a fact keeps is said where the field stands, never as
    // one that is not stated and not as an error of NIP-11, which has no such limit. Source of truth:
    // docs/spec/census.md#nip11-rules.
    #[test]
    fn a_field_over_the_bound_is_not_unstated() {
        let codes = |codes: &[&str]| codes.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
        let long = codes(&[
            "cors",
            "long:retention",
            "long:software",
            "long:supported_nips",
        ]);
        let of = |codes: &[String]| {
            [
                software(&TTY, (None, None), codes),
                nips(&TTY, None, codes),
                retention(&TTY, None, codes),
            ]
        };
        assert_eq!(
            of(&long),
            [
                "software over 4,096 bytes: not kept",
                "declared NIPs over 4,096 bytes: not kept",
                "retention over 4,096 bytes: not kept",
            ]
        );
        assert_eq!(
            errors(&TTY, &long).as_deref(),
            Some("errors of NIP-11: cors")
        );
        let version = codes(&["long:version"]);
        assert_eq!(
            software(
                &TTY,
                (Some("https://example.org/strfry.git"), None),
                &version
            ),
            "strfry, version over 4,096 bytes: not kept"
        );
        assert_eq!(errors(&TTY, &version), None);
        assert_eq!(
            of(&version)[..2],
            ["software not stated", "declares no NIP"]
        );
    }
}
