//! What the words of a search name, before any read: one thing, by an id, an address, a number or a tag, or nothing but
//! words.

use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::url::{RelayUrl, names_relay, reference};
use bigbrotr_core::{EventId, Kind, PubKey, kinds};

/// What a text names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Named {
    Nothing,
    /// It holds what looks like a secret key. It is not kept in this value.
    Secret,
    Event(Input),
    Pubkey(PubKey),
    /// 64 hex characters: an event or a pubkey.
    Id(EventId),
    /// The first one of these that is known: the address as it was written, then without its path.
    Relay(Vec<RelayUrl>),
    Kind(Kind),
    Hashtag(String),
    Words,
}

impl Named {
    pub(crate) fn of(text: &str) -> Named {
        let text = text.trim();
        if text.is_empty() {
            return Named::Nothing;
        }
        if is_secret(text) {
            return Named::Secret;
        }
        if let Some(tag) = text.strip_prefix('#') {
            let is_tag = !tag.is_empty() && !tag.contains(char::is_whitespace);
            // NIP-24 writes them in lower case
            return match is_tag {
                true => Named::Hashtag(tag.to_lowercase()),
                false => Named::Words,
            };
        }
        if let Some(kind) = number(text) {
            return Named::Kind(Kind(kind));
        }
        // `decode` takes an id as every document writes it, in lower case
        let is_hex = text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit());
        let decoded = match is_hex {
            true => nip19::decode(&text.to_ascii_lowercase()),
            false => nip19::decode(text),
        };
        match decoded.ok().or_else(|| pasted(text)) {
            Some(Input::Hex(id)) => return Named::Id(id),
            Some(Input::Author(key)) => return Named::Pubkey(key),
            Some(event) => return Named::Event(event),
            None => {}
        }
        let relays = relays(text);
        match relays.is_empty() {
            true => Named::Words,
            false => Named::Relay(relays),
        }
    }
}

/// The relay that `text` names: by its URL, by its host, or by the address of its page for people, `https://nos.lol`.
fn relays(text: &str) -> Vec<RelayUrl> {
    if text.contains(char::is_whitespace) {
        return Vec::new();
    }
    if names_relay(text) {
        return reference(text).into_iter().collect();
    }
    let address = match text.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => format!("wss://{rest}"),
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => format!("ws://{rest}"),
        Some(_) => return Vec::new(),
        // `3.14` is a number, though the URL rules read an IPv4 address from it, and `marta@quill.example` is a name
        None if text.contains('.') && !text.contains('@') && text.parse::<f64>().is_err() => {
            format!("wss://{text}")
        }
        None => return Vec::new(),
    };
    let host = address
        .split(['/', '\\', '?', '#'])
        .nth(2)
        .unwrap_or_default();
    let scheme = address.split(':').next().unwrap_or_default();
    let host = format!("{scheme}://{host}");
    let mut found: Vec<RelayUrl> = [address.as_str(), &host]
        .into_iter()
        .filter_map(|url| reference(url).ok())
        .collect();
    found.dedup();
    found
}

/// The kinds whose name has the words of `text`.
pub(crate) fn kinds_with(text: &str) -> Vec<u16> {
    let text = text.trim().to_lowercase();
    let lines = kinds::LINES.iter().filter(|line| line.first == line.last);
    let named = lines.filter(|line| line.name.to_lowercase().contains(&text));
    named.map(|line| line.first.0).collect()
}

/// The words that begin a public form of NIP-19.
pub(crate) const FORMS: [&str; 5] = ["note1", "nevent1", "naddr1", "npub1", "nprofile1"];

/// The first public form of NIP-19 that stands in `input`: after `nostr:`, in the address of a page of another site, or
/// between other words.
pub(crate) fn pasted(input: &str) -> Option<Input> {
    let lower = input.to_ascii_lowercase();
    let mut starts: Vec<usize> = FORMS
        .iter()
        .flat_map(|form| lower.match_indices(form).map(|(at, _)| at))
        .collect();
    starts.sort_unstable();
    // the forms have letters and digits alone, and no `1` after the first, so the start of one is in no other
    starts.into_iter().find_map(|at| {
        let rest = input.get(at..)?;
        let end = rest.find(|c: char| !c.is_ascii_alphanumeric());
        nip19::decode(rest.get(..end.unwrap_or(rest.len()))?).ok()
    })
}

/// Whether `input` holds what looks like a secret key: `nsec1` in any case, wherever it stands (`nostr:nsec1…`, a URL, a
/// sentence), also with spaces inside it, 64 hex characters after a word for such a key, the encrypted form of NIP-49, or
/// the `secret=` of the address of a remote signer or a wallet (NIP-46, NIP-47).
pub(crate) fn is_secret(input: &str) -> bool {
    const NAMES: [&str; 5] = ["nsec", "private", "secret", "seckey", "privkey"];
    // the letters of a key that is pasted in groups, far more than a sentence has without a `b`, an `i` and an `o`
    const LETTERS: usize = 40;
    let input = input.to_ascii_lowercase();
    let joined: String = input.split_whitespace().collect();
    let has_hex = |text: &str| {
        text.split(|c: char| !c.is_ascii_hexdigit())
            .any(|run| run.len() >= 64)
    };
    let is_letter = |c: char| c.is_ascii_alphanumeric() && !"1bio".contains(c);
    ["nsec1", "ncryptsec1", "secret="]
        .iter()
        .any(|start| input.contains(start))
        || (joined.split("nsec1").skip(1))
            .any(|after| after.chars().take_while(|c| is_letter(*c)).count() >= LETTERS)
        || (NAMES.iter()).any(|name| {
            input
                .split_once(name)
                .is_some_and(|(_, after)| has_hex(after))
        })
}

/// `kind 1`, `kind:1` or `1`.
pub(crate) fn number(input: &str) -> Option<u16> {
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

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    #[test]
    fn a_text_names_one_thing_or_is_words() {
        let id = EventId([0x11; 32]);
        let npub = nip19::encode(&Input::Author(PubKey(id.0)));
        let note = nip19::encode(&Input::Event(id));
        let relay = |urls: &[&str]| {
            let urls = urls.iter().map(|url| reference(url).expect("a relay URL"));
            Named::Relay(urls.collect())
        };
        for (text, named) in [
            ("  ", Named::Nothing),
            (ID, Named::Id(id)),
            (&ID.replace('1', "A"), Named::Id(EventId([0xaa; 32]))),
            (&npub, Named::Pubkey(PubKey(id.0))),
            (&format!("nostr:{note}"), Named::Event(Input::Event(id))),
            (
                &format!("https://site.example/e/{note}?a=1"),
                Named::Event(Input::Event(id)),
            ),
            ("kind 1", Named::Kind(Kind(1))),
            ("30023", Named::Kind(Kind(30_023))),
            ("70000", Named::Words),
            ("#Ferry", Named::Hashtag("ferry".to_owned())),
            ("# ferry", Named::Words),
            ("wss://nos.lol/in", relay(&["wss://nos.lol/in"])),
            ("nos.lol", relay(&["wss://nos.lol"])),
            (
                "https://nos.lol/about",
                relay(&["wss://nos.lol/about", "wss://nos.lol"]),
            ),
            ("ftp://nos.lol", Named::Words),
            ("marta@quill.example", Named::Words),
            ("3.14", Named::Words),
            ("the last ferry", Named::Words),
            (&format!("my nsec {ID}"), Named::Secret),
            ("nostr:NSEC1abc", Named::Secret),
        ] {
            assert_eq!(Named::of(text), named, "{text}");
        }
        assert!(kinds_with("Follow List").contains(&3));
    }
}
