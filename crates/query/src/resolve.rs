//! The one box for any input (docs/spec/web.md#home): what a text names, and whether this installation has it. The
//! surface turns the target into its page or its answer.

use bigbrotr_core::doc::{
    ProblemField, ResolveDoc, ResolveFormat, Resolved, ResolvedType, SelfLink, Sought,
};
use bigbrotr_core::nip19::{self, Coordinate, Input};
use bigbrotr_core::url::{RelayUrl, UrlError, canonical, escape, relay_path};
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::pg::rows::marked_day::Locator;

use crate::doors::{Rest, USE_SQL, refused};
use crate::filter::invalid;
use crate::{Budget, Query, ReadError};

/// What an input names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Event(EventId),
    /// The current version of the coordinate.
    Address(Coordinate),
    Author(PubKey),
    /// 64 hex characters that are the id of a stored event and the key of a stored author.
    EventOrAuthor(EventId, PubKey),
    /// 64 hex characters that are neither.
    NoEventNorAuthor,
    /// A relay of the registry, by its canonical URL.
    Relay(RelayUrl),
    /// A URL that the registry does not hold, as the URL rules write it.
    UnknownRelay(RelayUrl),
    /// A URL that no relay has: the rule that refuses it.
    NoRelay(UrlError),
    Kind(u16),
    /// The events with this `t` tag, in lower case as NIP-24 writes it.
    Hashtag(String),
    /// A NIP-05 name. It is never resolved, as that would be a request to a host that a stranger chose.
    Nip05,
    /// None of the forms.
    Text,
}

/// What the resolver asks of the record.
pub(crate) trait Known {
    async fn event(&self, id: &EventId) -> Result<bool, ReadError>;
    async fn author(&self, key: &PubKey) -> Result<bool, ReadError>;
    async fn relay(&self, url: &RelayUrl) -> Result<bool, ReadError>;
}

impl Query {
    /// The target of `input`, any text. A text with a secret key is `400 invalid-filter` before any read, and the error
    /// does not hold it.
    pub async fn resolve(&self, input: &str, budget: Budget) -> Result<Target, ReadError> {
        let record = Record {
            q: self,
            rest: Rest::of(budget),
        };
        resolve(input, &record).await
    }

    /// `bigbrotr.resolve/1` (docs/spec/api.md#res-index): what `input` names of what is stored here, with the path of
    /// each document. An input that names nothing stored is `404 not-found`; one of another form (a kind, a tag, a
    /// text) `400 invalid-filter`.
    pub async fn identify(&self, input: &str, budget: Budget) -> Result<ResolveDoc, ReadError> {
        let record = Record {
            q: self,
            rest: Rest::of(budget),
        };
        let named = |reason: String| invalid(vec![ProblemField::new("q", reason)]);
        let none = |what| ReadError::NotFound { what };
        let (first, also) = match resolve(input, &record).await? {
            Target::Event(id) if record.event(&id).await? => (an_event(&id), None),
            Target::Event(_) | Target::NoEventNorAuthor => return Err(none(Sought::Event)),
            Target::Author(key) if record.author(&key).await? => (an_author(&key), None),
            Target::Author(_) => return Err(none(Sought::Author)),
            Target::EventOrAuthor(id, key) => (an_event(&id), Some(an_author(&key))),
            Target::Address(coordinate) => (record.coordinate(coordinate).await?, None),
            Target::Relay(url) => {
                let path = format!("/v1/relays/{}", relay_path(url.as_str()));
                let id = url.as_str().to_owned();
                (stored(ResolvedType::Relay, id, path), None)
            }
            Target::UnknownRelay(url) => return Err(ReadError::NoRelay { url }),
            Target::NoRelay(e) => return Err(named(format!("not a relay URL: {e}"))),
            Target::Kind(_) | Target::Hashtag(_) | Target::Nip05 | Target::Text => {
                let forms = "not an event, a coordinate, an author or a relay";
                return Err(named(forms.to_owned()));
            }
        };
        Ok(ResolveDoc {
            format: ResolveFormat::V1,
            input: input.trim().to_owned(),
            kind: first.kind,
            id: first.id,
            links: first.links,
            also: also.into_iter().collect(),
        })
    }
}

fn stored(kind: ResolvedType, id: String, path: String) -> Resolved {
    Resolved {
        kind,
        id,
        links: SelfLink { self_: path },
    }
}

fn an_event(id: &EventId) -> Resolved {
    let id = hex::encode(id.0);
    let path = format!("/v1/events/{id}");
    stored(ResolvedType::Event, id, path)
}

fn an_author(key: &PubKey) -> Resolved {
    let id = hex::encode(key.0);
    let path = format!("/v1/authors/{id}");
    stored(ResolvedType::Author, id, path)
}

pub(crate) async fn resolve(input: &str, known: &impl Known) -> Result<Target, ReadError> {
    let input = input.trim();
    if is_secret(input) {
        let reason = "this looks like a secret key: never paste it anywhere";
        return Err(invalid(vec![ProblemField::new("q", reason.to_owned())]));
    }
    if let Some(tag) = input.strip_prefix('#') {
        let is_tag = !tag.is_empty() && !tag.contains(char::is_whitespace);
        return Ok(if is_tag {
            Target::Hashtag(tag.to_lowercase())
        } else {
            Target::Text
        });
    }
    if let Some(kind) = kind(input) {
        return Ok(Target::Kind(kind));
    }
    // `decode` takes an id as every document writes it, in lower case
    let is_hex = input.len() == 64 && input.bytes().all(|b| b.is_ascii_hexdigit());
    let decoded = if is_hex {
        nip19::decode(&input.to_ascii_lowercase())
    } else {
        nip19::decode(input)
    };
    match decoded {
        Ok(Input::Event(id)) => return Ok(Target::Event(id)),
        Ok(Input::Author(key)) => return Ok(Target::Author(key)),
        Ok(Input::Address(coordinate)) => return Ok(Target::Address(coordinate)),
        Ok(Input::Hex(id)) => return event_or_author(id, known).await,
        Err(_) => {}
    }
    relay(input, known).await
}

/// Whether `input` holds what looks like a secret key: `nsec1` in any case, wherever it stands (`nostr:nsec1…`, a URL, a
/// sentence), or 64 hex characters after `nsec`.
fn is_secret(input: &str) -> bool {
    let input = input.to_ascii_lowercase();
    input.contains("nsec1")
        || input.split_once("nsec").is_some_and(|(_, after)| {
            after
                .split(|c: char| !c.is_ascii_hexdigit())
                .any(|run| run.len() >= 64)
        })
}

/// The kind of `kind 1`, `kind:1` or `1`.
fn kind(input: &str) -> Option<u16> {
    let number = match input.split_at_checked(4) {
        Some((word, rest)) if word.eq_ignore_ascii_case("kind") => {
            rest.strip_prefix([' ', ':'])?.trim_start()
        }
        _ => input,
    };
    // 5 digits at most: 64 zeros are an id
    let is_whole = number.len() <= 5 && number.bytes().all(|b| b.is_ascii_digit());
    is_whole.then(|| number.parse().ok()).flatten()
}

async fn event_or_author(id: EventId, known: &impl Known) -> Result<Target, ReadError> {
    let key = PubKey(id.0);
    match (known.event(&id).await, known.author(&key).await) {
        (Ok(true), Ok(true)) => Ok(Target::EventOrAuthor(id, key)),
        // One that is found is an answer, also while the locator of the other can lack rows.
        (Ok(true), Ok(false) | Err(ReadError::IndexIncomplete { .. })) => Ok(Target::Event(id)),
        (Ok(false) | Err(ReadError::IndexIncomplete { .. }), Ok(true)) => Ok(Target::Author(key)),
        (Ok(false), Ok(false)) => Ok(Target::NoEventNorAuthor),
        (Err(e), _) | (_, Err(e)) => Err(e),
    }
}

/// A relay by its URL or by its bare host name, else a NIP-05 name or a text.
async fn relay(input: &str, known: &impl Known) -> Result<Target, ReadError> {
    let has_scheme = input
        .split_once("://")
        .is_some_and(|(scheme, _)| ["ws", "wss"].iter().any(|s| scheme.eq_ignore_ascii_case(s)));
    let url = if has_scheme {
        canonical(input)
    } else if input.contains(char::is_whitespace) || input.contains("://") {
        return Ok(Target::Text);
    } else if let Some((name, host)) = input.split_once('@') {
        let is_name = !name.is_empty() && host.contains('.') && !host.contains('@');
        return Ok(if is_name { Target::Nip05 } else { Target::Text });
    // `3.14` is a number, though the URL rules read an IPv4 address from it
    } else if input.contains('.') && input.parse::<f64>().is_err() {
        canonical(&format!("wss://{input}"))
    } else {
        return Ok(Target::Text);
    };
    match url {
        Ok(url) if known.relay(&url).await? => Ok(Target::Relay(url)),
        Ok(url) => Ok(Target::UnknownRelay(url)),
        // `a..b`: a dot does not make a host name
        Err(UrlError::Host(_)) if !has_scheme => Ok(Target::Text),
        Err(e) => Ok(Target::NoRelay(e)),
    }
}

/// The record inside one request.
struct Record<'a> {
    q: &'a Query,
    rest: Rest,
}

impl Record<'_> {
    /// The coordinate, when an event of it is stored.
    async fn coordinate(&self, coordinate: Coordinate) -> Result<Resolved, ReadError> {
        self.q.current(&coordinate, self.rest).await?;
        let id = nip19::encode(&Input::Address(coordinate));
        let path = format!("/v1/events/{}", escape(&id));
        Ok(stored(ResolvedType::Coordinate, id, path))
    }

    fn refused(&self, e: LookupError, what: Sought) -> ReadError {
        refused(e, what, Some(self.rest.budget), vec![USE_SQL.to_owned()])
    }
}

impl Known for Record<'_> {
    async fn event(&self, id: &EventId) -> Result<bool, ReadError> {
        let sql = format!(
            "SELECT kind FROM bb.event_by_id(id = '{}') LIMIT 1",
            hex::encode(id.0)
        );
        let before = self.q.look(Locator::IdIndex).await?;
        let found = self.q.read::<u16>(&sql, "event of the input", self.rest);
        let found = self.rest.within(found).await;
        let is_found = !found
            .map_err(|e| self.refused(e, Sought::Event))?
            .is_empty();
        if !is_found {
            self.q.unless_hidden(id, self.rest).await?;
            self.q.missed(&before).await?;
        }
        Ok(is_found)
    }

    async fn author(&self, key: &PubKey) -> Result<bool, ReadError> {
        self.q.has_author(key, self.rest).await
    }

    async fn relay(&self, url: &RelayUrl) -> Result<bool, ReadError> {
        let found = self.q.canonical(url, self.rest);
        match self.rest.within(found).await {
            Ok(_) => Ok(true),
            Err(LookupError::NoRelay) => Ok(false),
            Err(e) => Err(self.refused(e, Sought::Relay)),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use bigbrotr_core::Kind;
    use bigbrotr_core::nip19::encode;

    use super::*;

    const EVENT: [u8; 32] = [0x11; 32];
    const AUTHOR: [u8; 32] = [0x22; 32];
    const BOTH: [u8; 32] = [0x33; 32];
    /// An id that is not found while the locators can lack rows.
    const UNSURE: [u8; 32] = [0x44; 32];

    /// A record of the ids above and of one relay.
    struct Table;

    impl Table {
        fn has(id: &[u8; 32], own: [u8; 32], locator: Locator) -> Result<bool, ReadError> {
            match *id {
                UNSURE => Err(ReadError::IndexIncomplete {
                    locator: locator.as_str(),
                    days: vec![],
                }),
                id => Ok(id == own || id == BOTH),
            }
        }
    }

    impl Known for Table {
        async fn event(&self, id: &EventId) -> Result<bool, ReadError> {
            Table::has(&id.0, EVENT, Locator::IdIndex)
        }
        async fn author(&self, key: &PubKey) -> Result<bool, ReadError> {
            Table::has(&key.0, AUTHOR, Locator::ByAuthor)
        }
        async fn relay(&self, url: &RelayUrl) -> Result<bool, ReadError> {
            Ok(url.as_str() == "wss://relay.example.com")
        }
    }

    /// A record that no input may reach.
    struct Closed;

    impl Known for Closed {
        async fn event(&self, _: &EventId) -> Result<bool, ReadError> {
            panic!("a read of an event")
        }
        async fn author(&self, _: &PubKey) -> Result<bool, ReadError> {
            panic!("a read of an author")
        }
        async fn relay(&self, _: &RelayUrl) -> Result<bool, ReadError> {
            panic!("a read of a relay")
        }
    }

    // Property: each form of an input has its target, with spaces around it and in the cases that people type; a dot, a
    // number or a `#` alone does not make a form of a text. Source of truth: the table of docs/spec/web.md#home.
    #[tokio::test]
    async fn forms() {
        let (event, author) = (EventId(EVENT), PubKey(AUTHOR));
        let coordinate = Coordinate {
            kind: Kind(30_023),
            pubkey: author,
            d: "a: b".to_owned(),
        };
        let relay = |url: &str| canonical(url).unwrap();
        // NIP-19 names the parts of its forms: the ones with a TLV are written out here
        let [hex_event, hex_author, hex_both] = [EVENT, AUTHOR, BOTH].map(hex::encode);
        let rows = [
            (hex_event.clone(), Target::Event(event)),
            (hex_author.to_uppercase(), Target::Author(author)),
            (hex_both, Target::EventOrAuthor(EventId(BOTH), PubKey(BOTH))),
            ("0".repeat(64), Target::NoEventNorAuthor),
            (encode(&Input::Event(event)), Target::Event(event)),
            (
                format!("  {}\n", encode(&Input::Author(author))),
                Target::Author(author),
            ),
            (
                encode(&Input::Address(coordinate.clone())),
                Target::Address(coordinate),
            ),
            (
                "wss://relay.example.com".to_owned(),
                Target::Relay(relay("wss://relay.example.com")),
            ),
            (
                "WSS://Relay.Example.com:443/".to_owned(),
                Target::Relay(relay("wss://relay.example.com")),
            ),
            (
                "relay.example.com".to_owned(),
                Target::Relay(relay("wss://relay.example.com")),
            ),
            (
                "ws://relay.example.com".to_owned(),
                Target::UnknownRelay(relay("ws://relay.example.com")),
            ),
            (
                "other.example.com/inbox".to_owned(),
                Target::UnknownRelay(relay("wss://other.example.com/inbox")),
            ),
            (
                "ws://localhost".to_owned(),
                Target::NoRelay(canonical("ws://localhost").unwrap_err()),
            ),
            (
                "192.168.1.1".to_owned(),
                Target::NoRelay(canonical("wss://192.168.1.1").unwrap_err()),
            ),
            (
                "wss://a..b".to_owned(),
                Target::NoRelay(canonical("wss://a..b").unwrap_err()),
            ),
            ("kind 1".to_owned(), Target::Kind(1)),
            ("Kind:30023".to_owned(), Target::Kind(30_023)),
            ("0".to_owned(), Target::Kind(0)),
            ("65535".to_owned(), Target::Kind(65_535)),
            ("#nostr".to_owned(), Target::Hashtag("nostr".to_owned())),
            ("#Größe".to_owned(), Target::Hashtag("größe".to_owned())),
            ("name@example.org".to_owned(), Target::Nip05),
            ("_@example.org".to_owned(), Target::Nip05),
        ];
        for (input, target) in rows {
            assert_eq!(resolve(&input, &Table).await.unwrap(), target, "{input}");
        }
        let cut = encode(&Input::Event(event));
        for text in [
            "",
            " ",
            "nostr",
            "kind",
            "kind:",
            "kind one",
            "kind -1",
            "65536",
            "-1",
            "+1",
            "1.5",
            "a..b",
            "#",
            "# a b",
            "hello.world and more",
            "https://example.com",
            "@example.org",
            "a@b",
            "a@b@example.org",
            "nsec",
            "how to keep an nsec safe",
            &cut[..60],
            &hex_event[1..],
            "1:22:d",
            "\u{0}",
            "日本語",
        ] {
            assert_eq!(
                resolve(text, &Closed).await.unwrap(),
                Target::Text,
                "{text:?}"
            );
        }

        // one locator that can lack rows hides neither what the other finds nor the doubt
        let e = resolve(&hex::encode(UNSURE), &Table).await.unwrap_err();
        assert_eq!(e.problem().status, 503);
    }

    // Property (the hostile input): a secret key is refused in every form that a paste gives it, before any read, and
    // the error holds no part of it. Source of truth: the row `nsec1…` of docs/spec/web.md#home.
    #[tokio::test]
    async fn secret_key() {
        let hex_key = "7f".repeat(32);
        let nsec = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
        for input in [
            nsec.to_owned(),
            nsec.to_uppercase(),
            format!(" {nsec}\t"),
            format!("nostr:{nsec}"),
            format!("NOSTR:{}", nsec.to_uppercase()),
            format!("my key is {nsec}, is it safe?"),
            format!("#{nsec}"),
            format!("wss://relay.example.com/{nsec}"),
            format!("{nsec}@example.org"),
            format!("kind:{nsec}"),
            // cut, or with a wrong checksum
            nsec[..20].to_owned(),
            format!("{nsec}x"),
            "nsec1".to_owned(),
            format!("nsec {hex_key}"),
            format!("nsec:{hex_key}"),
            format!("NSEC = 0x{}", hex_key.to_uppercase()),
            format!("nsec{hex_key}"),
        ] {
            let e = resolve(&input, &Closed).await.unwrap_err();
            let problem = e.problem();
            assert_eq!(problem.status, 400, "a form was not refused");
            let shown = format!("{e:?} {}", serde_json::to_string(&problem).unwrap());
            assert!(shown.contains("this looks like a secret key: never paste it anywhere"));
            for part in [
                "nsec1v",
                "NSEC1V",
                "vl029",
                &hex_key[..8],
                &hex_key.to_uppercase()[..8],
            ] {
                assert!(!shown.contains(part), "the error holds a part of the key");
            }
        }
    }
}
