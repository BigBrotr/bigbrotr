//! `[identity]` (docs/spec/config.md#identity): who runs the installation, as relays and readers see it.

use std::net::IpAddr;
use std::path::Path;

use bigbrotr_core::doc::Source;
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_net::dial::Guard;
use toml::de::DeValue;

use super::{File, Finding, Item, NO_FILE};
use crate::key::Needs;

/// The most characters of `name`: it stands in every line that cites a number (start value).
const NAME_MAX: usize = 64;
/// The most characters of `contact`: it goes in the header of every connection (start value).
const CONTACT_MAX: usize = 200;
/// The identifiers of the SPDX licence list, one a line below the line of its version.
const LICENCES: &str = include_str!("licences.txt");

/// The variable of the public part of the identity key, in the marked block of `.env`.
pub(crate) const IDENTITY_NPUB: &str = "BIGBROTR_IDENTITY_NPUB";

/// An empty text is a key that is not set, as in the file of `init`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Identity {
    pub(crate) name: Option<String>,
    /// A URI that the `User-Agent` can carry.
    pub(crate) contact: Option<String>,
    pub(crate) nip05: Option<String>,
    /// An SPDX identifier: what an export folder says about the observations of this installation.
    pub(crate) licence: Option<String>,
}

impl Identity {
    /// The `User-Agent` that relays see.
    pub(crate) fn user_agent(&self) -> String {
        let agent = bigbrotr_net::user_agent(self.contact.as_deref());
        match agent.as_ref().map(|agent| agent.to_str()) {
            Ok(Ok(agent)) => agent.to_owned(),
            // The parser took only a contact that the header can carry.
            _ => bigbrotr_net::USER_AGENT.to_owned(),
        }
    }

    /// The same in the words of `config check`.
    pub(crate) fn relays_see(&self) -> String {
        match self.contact {
            Some(_) => self.user_agent(),
            None => format!("{}, no operator contact", self.user_agent()),
        }
    }
}

impl Identity {
    /// The dial guard of every role and command of the installation: it refuses the addresses `engines` of the
    /// engines (docs/spec/census.md#dial-guard, step 8) and names the contact to every relay.
    pub(crate) fn guard(&self, engines: Vec<IpAddr>) -> Guard {
        let guard = Guard::default().with_engines(engines);
        match &self.contact {
            // The parser took only a contact that the header can carry.
            Some(contact) => guard.clone().with_contact(contact).unwrap_or(guard),
            None => guard,
        }
    }
}

/// The file at `path`, for a command that needs a few of its keys and nothing of the machine; the defaults with no file.
/// `Err`: the errors of the file.
pub(crate) fn alone(path: &Path) -> Result<super::Config, Vec<Finding>> {
    let mut file = File::read(path, crate::date::today(), None);
    match file.config() {
        Some(config) if file.errors.is_empty() => Ok(config),
        _ if file.errors.iter().all(|f| f.rule == NO_FILE) => Ok(super::Config::default()),
        _ => Err(file.errors),
    }
}

/// The installation as an answer names it (docs/spec/api.md#cut, "The cut names its source"): `[identity] name`, and the
/// npub that `config env` wrote into `.env`. The name of the install folder, `BIGBROTR_INSTANCE`, stays on the machine.
pub(crate) fn source(identity: &Identity, env: impl Fn(&str) -> Option<String>) -> Source {
    Source {
        name: identity.name.clone(),
        npub: env(IDENTITY_NPUB).and_then(|line| npub(&line)),
    }
}

/// The key of a line that a person can edit: what is no npub, a secret key by mistake too, stands in no answer.
fn npub(line: &str) -> Option<String> {
    let npub = line.trim();
    let is_one = npub.starts_with("npub1") && matches!(decode(npub), Ok(Input::Author(_)));
    is_one.then(|| npub.to_owned())
}

/// The keys that the file at `path` needs, for the key commands; none with no file. `Err`: the errors of the file.
pub(crate) fn needs(path: &Path) -> Result<Needs, Vec<Finding>> {
    let mut file = File::read(path, crate::date::today(), None);
    match file.config() {
        Some(config) if file.errors.is_empty() => {
            file.outward(&config);
            file.ranking(&config);
            Ok(file.needs)
        }
        _ if file.errors.iter().all(|f| f.rule == NO_FILE) => Ok(Needs::default()),
        _ => Err(file.errors),
    }
}

/// `https://<host>…`, `mailto:<address>` or `nostr:npub1…`, which the header of a connection can carry.
fn is_contact(text: &str) -> bool {
    let known = if let Some(rest) = text.strip_prefix("https://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        !host.is_empty() && !host.contains('@')
    } else if let Some(address) = text.strip_prefix("mailto:") {
        is_address(address)
    } else if let Some(key) = text.strip_prefix("nostr:") {
        key.starts_with("npub1") && matches!(decode(key), Ok(Input::Author(_)))
    } else {
        false
    };
    known && text.len() <= CONTACT_MAX && bigbrotr_net::user_agent(Some(text)).is_ok()
}

/// One `@` between two parts.
fn is_address(text: &str) -> bool {
    matches!(text.split_once('@'), Some((user, host))
        if !user.is_empty() && !host.is_empty() && !host.contains('@'))
}

/// `<local-part>@<domain>` of NIP-05: the local part of `a-z0-9-_.`, a domain with a dot.
fn is_nip05(text: &str) -> bool {
    let word = |s: &str, more: &[u8]| {
        let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || more.contains(&b);
        !s.is_empty() && s.bytes().all(allowed)
    };
    matches!(text.split_once('@'), Some((name, domain))
        if word(name, b"-_.") && domain.contains('.') && domain.split('.').all(|label| word(label, b"-")))
}

impl File {
    pub(super) fn contact(&mut self, item: &Item<'_>) -> Option<String> {
        let fix = "https://…, mailto:… or nostr:npub1…";
        let contact = self.text_value("identity.contact", item, fix)?;
        if is_contact(&contact) {
            return Some(contact);
        }
        let message = format!(
            "contact = {}: write {fix}, at most {CONTACT_MAX} characters with no space, \"(\", \")\" or \"\\\"; it goes \
             in the User-Agent that every relay sees",
            self.written(item)
        );
        self.error_at("identity.contact", item.span().start, "contact", message);
        None
    }

    pub(super) fn nip05(&mut self, item: &Item<'_>) -> Option<String> {
        let fix = "a NIP-05 identifier, as \"_@example.org\"";
        let nip05 = self.text_value("identity.nip05", item, fix)?;
        if is_nip05(&nip05) {
            return Some(nip05);
        }
        let message = format!("nip05 = {}: write {fix}, in lower case", self.written(item));
        self.error_at("identity.nip05", item.span().start, "nip05", message);
        None
    }

    pub(super) fn identity_name(&mut self, item: &Item<'_>) -> Option<String> {
        let at = item.span().start;
        let DeValue::String(name) = item.get_ref() else {
            let message = format!(
                "name = {}: wrong type; write the name in quotes",
                self.written(item)
            );
            self.error_at("identity.name", at, "type", message);
            return None;
        };
        let length = name.chars().count();
        if length > NAME_MAX {
            let message = format!(
                "name has {length} characters; the most is {NAME_MAX}, as it stands in every line that cites a \
                 number; write a shorter one"
            );
            self.error_at("identity.name", at, "identity-name", message);
        } else if name.chars().any(char::is_control) {
            let message = "name holds a line break or another control character; it stands in every line that cites a \
                           number; write one line of text"
                .to_owned();
            self.error_at("identity.name", at, "identity-name", message);
        }
        Some(name.trim().to_owned()).filter(|n| !n.is_empty())
    }

    pub(super) fn licence(&mut self, item: &Item<'_>) -> Option<String> {
        let written = self.written(item);
        let at = item.span().start;
        let DeValue::String(id) = item.get_ref() else {
            let message =
                format!("licence = {written}: wrong type; write an SPDX identifier in quotes");
            self.error_at("identity.licence", at, "type", message);
            return None;
        };
        if id.is_empty() {
            return None;
        }
        let mut list = LICENCES.lines().skip(1);
        match list.find(|known| known.eq_ignore_ascii_case(id)) {
            Some(known) if known == id.as_ref() => Some(known.to_owned()),
            Some(known) => {
                let message = format!("licence = {written}: did you mean \"{known}\"?");
                self.error_at("identity.licence", at, "licence", message);
                None
            }
            None => {
                let message = format!(
                    "licence = {written} is no SPDX identifier (https://spdx.org/licenses/); write one, for example \
                     \"CC0-1.0\" or \"CC-BY-4.0\", or remove the line"
                );
                self.error_at("identity.licence", at, "licence", message);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the source of an answer is `[identity] name` and the npub of `.env`; the name of the install folder is
    // in neither, and a line that is no npub gives none. Source of truth: docs/spec/api.md#cut, "The cut names its source".
    #[test]
    fn source_of_the_installation() {
        let env = |npub: Option<&'static str>| {
            move |name: &str| match name {
                "BIGBROTR_IDENTITY_NPUB" => npub.map(str::to_owned),
                "BIGBROTR_INSTANCE" => Some("folder".to_owned()),
                _ => None,
            }
        };
        let named = Identity {
            name: Some("observatory".to_owned()),
            ..Identity::default()
        };
        let of = |name: Option<&str>, npub: Option<&str>| Source {
            name: name.map(str::to_owned),
            npub: npub.map(str::to_owned),
        };
        let npub = "npub12tezvedxpsfd9zgctk2sa6ypxcy3vmmtzy730rtvplfeq8lj8xssnchqsj";
        assert_eq!(
            source(&named, env(Some(npub))),
            of(Some("observatory"), Some(npub))
        );
        let none = Identity::default();
        for no_npub in ["", "npub1x", "nsec1notapublickey"] {
            assert_eq!(source(&none, env(Some(no_npub))), of(None, None));
        }
        assert_eq!(source(&none, env(None)), of(None, None));
    }
}
