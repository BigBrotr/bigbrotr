//! What stays for days at a relay, in the words of the pages: its document, its certificate, whose network it is in and where.

use bigbrotr_core::relay_fact::FactName;
use bigbrotr_pages::relay::{Certificate, Host, NoDocument, Stated};
use bigbrotr_pages::things::RelayState;
use bigbrotr_store::lookup::{Fact, Facts};
use serde_json::{Map, Value};

use super::standing::seconds;
use super::stated::{Kept, stated};

fn text(fact: Option<&Fact>, name: &str) -> Option<String> {
    let text = fact?.value.get(name)?.as_str()?;
    (!text.is_empty()).then(|| text.to_owned())
}

/// What its document states, as the reader of `shown` may see it. An answer that is no document states nothing, and `None`:
/// none was ever read.
pub(crate) fn document(facts: Option<&Facts>, shown: impl Fn(&str) -> String) -> Option<Stated> {
    let fact = facts?.get(&FactName::Document)?;
    let doc = match Kept::of(&shown(&fact.value.to_string())) {
        Some(Kept::Whole(doc)) => doc,
        _ => Map::new(),
    };
    Some(Stated {
        seen_at: seconds(fact.seen_ms),
        ..stated(&doc)
    })
}

/// Why there is no document of a relay that stands as `now`; `None` where there is one. Its host and its name server are asked
/// with the document: what one of them gave says that it was asked.
pub(crate) fn no_document(facts: Option<&Facts>, now: RelayState) -> Option<NoDocument> {
    let was_asked = facts.is_some_and(|facts| !facts.is_empty());
    match facts.is_some_and(|facts| facts.contains_key(&FactName::Document)) {
        true => None,
        false if now == RelayState::Refuses => Some(NoDocument::Refused),
        false if was_asked => Some(NoDocument::NoneCame),
        false => Some(NoDocument::NotReadYet),
    }
}

/// The network and the country of its address. Before a relay stands a network that hides its own: then that one is named.
pub(crate) fn host(facts: Option<&Facts>) -> Option<Host> {
    let [network, country] = [FactName::Network, FactName::Country].map(|name| facts?.get(&name));
    let seen = network.into_iter().chain(country).map(|fact| fact.seen_ms);
    let seen_at = seconds(seen.min()?);
    let behind = text(network, "cdn");
    let own = network.filter(|_| behind.is_none());
    Some(Host {
        company: text(own, "company"),
        as_number: own.and_then(|fact| fact.value.get("asn")?.as_u64()),
        country: text(country, "country").filter(|_| behind.is_none()),
        behind,
        seen_at,
    })
}

pub(crate) fn certificate(facts: Option<&Facts>) -> Option<Certificate> {
    let fact = facts?.get(&FactName::Certificate)?;
    let until = fact.value.get("not_after_ms").and_then(Value::as_i64);
    Some(Certificate {
        verify: text(Some(fact), "verify")?,
        until: until.map(seconds),
        issuer: text(Some(fact), "issuer"),
        seen_at: seconds(fact.seen_ms),
    })
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::url::without_secret_paths;
    use serde_json::json;

    use super::*;

    fn of(all: &[(FactName, Value)]) -> Facts {
        let fact = |value: &Value| Fact {
            value: value.clone(),
            seen_ms: 7_000,
        };
        all.iter()
            .map(|(name, value)| (*name, fact(value)))
            .collect()
    }

    // Source of truth: NIP-11, and "no data is said, never guessed".
    #[test]
    fn a_document_that_says_nothing_is_not_one_that_was_never_read() {
        let max_limit = |value| {
            let facts = of(&[(FactName::Document, value)]);
            document(Some(&facts), str::to_owned).map(|stated| (stated.max_limit, stated.seen_at))
        };
        let states = json!({"doc": {"limitation": {"max_limit": 500}}});
        assert_eq!(max_limit(states), Some((Some(500), 7)));
        assert_eq!(max_limit(json!({"doc": null})), Some((None, 7)));
        assert!(document(Some(&Facts::new()), str::to_owned).is_none());
        assert!(document(None, str::to_owned).is_none());
    }

    // Source of truth: docs/spec/census.md#url-rules (R11).
    #[test]
    fn a_document_tells_a_stranger_no_secret_path() {
        let secret = "wss://relay.example/0123456789abcdef0123456789abcdef";
        let states =
            json!({"doc": {"name": secret, "description": format!("Ours: {secret}\nAsk us.")}});
        let facts = of(&[(FactName::Document, states)]);
        let of_stranger = document(Some(&facts), |text| without_secret_paths(text, false)).unwrap();
        assert_eq!(of_stranger.name.as_deref(), Some("wss://relay.example/…"));
        assert!(!of_stranger.description.unwrap().contains("0123456789"));
        let of_operator = document(Some(&facts), str::to_owned).unwrap();
        assert_eq!(of_operator.name.as_deref(), Some(secret));
    }

    #[test]
    fn a_document_that_is_not_there_has_a_reason() {
        let document = (FactName::Document, json!({"doc": {}}));
        let server = (FactName::Server, json!({"server": "nginx"}));
        let of_asked = of(std::slice::from_ref(&server));
        let of_read = of(&[document, server]);
        for (facts, now, why) in [
            (None, RelayState::Online, Some(NoDocument::NotReadYet)),
            (None, RelayState::Refuses, Some(NoDocument::Refused)),
            (
                Some(&of_asked),
                RelayState::Online,
                Some(NoDocument::NoneCame),
            ),
            (
                Some(&of_asked),
                RelayState::Refuses,
                Some(NoDocument::Refused),
            ),
            // what it stated before it refused us
            (Some(&of_read), RelayState::Refuses, None),
        ] {
            assert_eq!(no_document(facts, now), why, "{now:?}");
        }
    }

    #[test]
    fn nothing_is_said_of_a_host_behind_another_network() {
        let network = |cdn| json!({"asn": 64_501, "company": "Larkfield", "prefix": "192.0.2.0/24", "cdn": cdn});
        let country = (FactName::Country, json!({"country": "FI"}));
        let own = of(&[(FactName::Network, network(Value::Null)), country.clone()]);
        let own = host(Some(&own)).unwrap();
        assert_eq!(
            (
                own.company.as_deref(),
                own.as_number,
                own.country.as_deref(),
                own.behind
            ),
            (Some("Larkfield"), Some(64_501), Some("FI"), None)
        );
        let hidden = of(&[(FactName::Network, network(json!("cloudflare"))), country]);
        let hidden = host(Some(&hidden)).unwrap();
        assert_eq!(hidden.behind.as_deref(), Some("cloudflare"));
        assert!(hidden.company.is_none() && hidden.as_number.is_none() && hidden.country.is_none());
        assert!(host(Some(&Facts::new())).is_none());
    }
}
