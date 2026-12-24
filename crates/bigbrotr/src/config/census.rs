//! `[census]` and `[census.publish]` (docs/spec/config.md#census): what the census measures beside `open` and `read`,
//! and what it publishes; then the checks across the keys that say what leaves this installation.

use bigbrotr_census::discover::{self, JsonPath};
use bigbrotr_census::places;
use bigbrotr_core::url::{Network, RelayUrl};
use bigbrotr_net::fetch::HttpUrl;
use bigbrotr_serve::settings::Surface;
use serde_json::{Value, json};
use toml::de::DeValue;

use super::{Config, File, Item, Relays};
use crate::key::{KeyFile, Need};

/// The digits of a geohash: base 32 without `a`, `i`, `l` and `o`.
const GEOHASH: &str = "0123456789bcdefghjkmnpqrstuvwxyz";
/// The longest `name` of a directory: it is the `discovered_source` of every relay that comes from it.
const NAME_MAX: usize = 32;

#[derive(Clone, Debug)]
pub(crate) struct Census {
    /// Empty: the pool of the census (docs/spec/census.md#canary).
    pub(crate) canary: Vec<RelayUrl>,
    pub(crate) directories: Vec<Directory>,
    pub(crate) write_probe: bool,
    /// `None`: no country check.
    pub(crate) geo_database: Option<String>,
    /// `None`: no network check.
    pub(crate) asn_database: Option<String>,
    /// The digits of the `g` tag of a 30166; 0: no tag.
    pub(crate) geohash_precision: u8,
}

/// An external list of relays (docs/spec/census.md#sources).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Directory {
    pub(crate) name: String,
    pub(crate) url: String,
    /// The JSON path to the list of URLs in the answer.
    pub(crate) path: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Publish {
    pub(crate) enabled: bool,
    pub(crate) relays: Vec<RelayUrl>,
    /// `None`: the identity key.
    pub(crate) key_file: Option<String>,
    pub(crate) extended: bool,
    pub(crate) vantage: Vantage,
}

/// Where this installation measures from, as the monitor's own 10166 says it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Vantage {
    /// The place of the egress address in `geo_database`.
    #[default]
    Auto,
    /// A geohash of 2 digits.
    Cell(String),
    /// `""`: it is not said.
    Unsaid,
}

impl Vantage {
    /// As the census reads it.
    pub(crate) fn of_rounds(&self) -> places::Vantage {
        match self {
            Vantage::Auto => places::Vantage::Auto,
            Vantage::Cell(cell) => places::Vantage::Cell(cell.clone()),
            Vantage::Unsaid => places::Vantage::Off,
        }
    }

    /// As the file writes it.
    pub(crate) fn text(&self) -> &str {
        match self {
            Vantage::Auto => "auto",
            Vantage::Cell(cell) => cell,
            Vantage::Unsaid => "",
        }
    }
}

impl Default for Census {
    fn default() -> Census {
        Census {
            canary: Vec::new(),
            directories: Vec::new(),
            write_probe: false,
            geo_database: None,
            asn_database: None,
            geohash_precision: 4,
        }
    }
}

impl Directory {
    /// As the census reads it; `None` with a URL or a path that it cannot read, which `config check` refuses.
    pub(crate) fn source(&self) -> Option<discover::Directory> {
        Some(discover::Directory {
            name: self.name.clone(),
            url: HttpUrl::parse(&self.url).ok()?,
            path: JsonPath::parse(&self.path)?,
        })
    }

    /// The host of the URL, for a line that people read: a path or a query can hold a token.
    pub(super) fn shown(&self) -> String {
        let (scheme, rest) = self.url.split_once("://").unwrap_or(("", &self.url));
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        format!("{} ({scheme}://{host})", self.name)
    }
}

impl File {
    /// `true` or `false`.
    pub(super) fn flag(&mut self, key: &str, item: &Item<'_>) -> Option<bool> {
        if let DeValue::Boolean(flag) = item.get_ref() {
            return Some(*flag);
        }
        self.wrong_type(key, item, "true or false, with no quotes");
        None
    }

    /// A text in quotes; an empty one is a key that is not set.
    pub(super) fn text_value(&mut self, key: &str, item: &Item<'_>, what: &str) -> Option<String> {
        if let DeValue::String(text) = item.get_ref() {
            return Some(text.trim().to_owned()).filter(|t| !t.is_empty());
        }
        self.wrong_type(key, item, &format!("{what} in quotes"));
        None
    }

    fn wrong_type(&mut self, key: &str, item: &Item<'_>, fix: &str) {
        let short = key.rsplit('.').next().unwrap_or(key);
        let message = format!("{short} = {}: wrong type; write {fix}", self.written(item));
        self.error_at(key, item.span().start, "type", message);
    }

    /// `auth = "on"` or `"off"`.
    pub(super) fn auth(&mut self, item: &Item<'_>) -> Option<bool> {
        match item.get_ref() {
            DeValue::String(s) if s == "on" => Some(true),
            DeValue::String(s) if s == "off" => Some(false),
            _ => {
                let fix =
                    "\"on\" (answer a relay that asks for AUTH with the identity key) or \"off\"";
                self.wrong_type("collect.auth", item, fix);
                None
            }
        }
    }

    /// The path of a database of MaxMind; `None` for `""`.
    pub(super) fn database(&mut self, key: &str, item: &Item<'_>) -> Option<String> {
        let path = self.text_value(key, item, "the path of a .mmdb file")?;
        if path.ends_with(".mmdb") {
            return Some(path);
        }
        self.wrong_type(key, item, "the path of a .mmdb file, unpacked");
        None
    }

    /// `None` for `""`. A key in place of its file is refused and not shown.
    pub(super) fn key_file(&mut self, item: &Item<'_>) -> Option<String> {
        let key = "census.publish.key_file";
        let path = self.text_value(key, item, "the path of a key file")?;
        if path.len() == 64 && path.bytes().all(|b| b.is_ascii_hexdigit()) {
            self.secret_key(key, item);
            return None;
        }
        Some(path)
    }

    pub(super) fn geohash_precision(&mut self, item: &Item<'_>) -> Option<u8> {
        let key = "census.geohash_precision";
        let digits = match item.get_ref() {
            DeValue::Integer(n) => n.as_str().parse().ok().filter(|n| *n <= 9),
            _ => None,
        };
        if digits.is_none() {
            self.wrong_type(key, item, "a whole number from 0 (no g tag) to 9");
        }
        digits
    }

    pub(super) fn vantage(&mut self, item: &Item<'_>) -> Option<Vantage> {
        let key = "census.publish.vantage";
        let fix = "\"auto\", a geohash of 2 characters as \"u0\", or \"\" for none";
        let DeValue::String(text) = item.get_ref() else {
            self.wrong_type(key, item, fix);
            return None;
        };
        match text.as_ref() {
            "auto" => Some(Vantage::Auto),
            "" => Some(Vantage::Unsaid),
            cell if cell.len() == 2 && cell.chars().all(|c| GEOHASH.contains(c)) => {
                Some(Vantage::Cell(cell.to_owned()))
            }
            _ => {
                let message = format!(
                    "vantage = {}: no geohash of 2 characters; write {fix}",
                    self.written(item)
                );
                self.error_at(key, item.span().start, "geohash", message);
                None
            }
        }
    }

    /// `directories = [{ name = "…", url = "https://…", path = "…" }]`.
    pub(super) fn directories(&mut self, item: &Item<'_>) -> Option<Vec<Directory>> {
        const KEY: &str = "census.directories";
        const FIX: &str =
            "a list, directories = [{ name = \"…\", url = \"https://…\", path = \"…\" }]";
        // No message shows a value: the query of a URL can hold a token.
        let DeValue::Array(list) = item.get_ref() else {
            let message = format!("directories: wrong type; write {FIX}");
            self.error_at(KEY, item.span().start, "type", message);
            return None;
        };
        let mut out: Vec<Directory> = Vec::new();
        for (i, entry) in list.iter().enumerate() {
            let key = format!("{KEY}[{i}]");
            let DeValue::Table(table) = entry.get_ref() else {
                let message = format!(
                    "directories[{i}]: wrong type; write {{ name = \"…\", url = \"https://…\", path = \"…\" }}"
                );
                self.error_at(&key, entry.span().start, "type", message);
                continue;
            };
            let mut found = [None, None, None];
            let names = ["name", "url", "path"];
            let mut whole = true;
            for (name, value) in table.iter() {
                let Some(at) = names.iter().position(|n| *n == name.get_ref().as_ref()) else {
                    let place = format!("directories[{i}]");
                    self.unknown(name.get_ref(), &place, &names, name.span().start);
                    whole = false;
                    continue;
                };
                let text = match value.get_ref() {
                    DeValue::String(text) => Some(text.trim().to_owned()).filter(|t| !t.is_empty()),
                    _ => None,
                };
                let wrong = match (names[at], &text) {
                    (_, None) => Some("a text in quotes, not empty"),
                    ("name", Some(name)) if !is_name(name) => {
                        Some("1 to 32 lower-case letters, digits, \".\", \"-\" or \"_\"")
                    }
                    ("name", Some(name)) if out.iter().any(|d| d.name == *name) => {
                        Some("a name that no other directory has")
                    }
                    ("url", Some(url)) if HttpUrl::parse(url).is_err() => Some(
                        "an https:// or http:// URL of a public host, with no user and no password",
                    ),
                    ("path", Some(path)) if JsonPath::parse(path).is_none() => {
                        Some("the place of the URLs in the answer, as $.relays[*].url")
                    }
                    _ => None,
                };
                if let Some(fix) = wrong {
                    let message = format!("directories[{i}].{}: write {fix}", names[at]);
                    self.error_at(
                        &format!("{key}.{}", names[at]),
                        value.span().start,
                        "directory",
                        message,
                    );
                    whole = false;
                }
                found[at] = text;
            }
            match found {
                [Some(name), Some(url), Some(path)] if whole => {
                    out.push(Directory { name, url, path })
                }
                _ if whole => {
                    let message =
                        format!("directories[{i}] needs name, url and path; write all three");
                    self.error_at(&key, entry.span().start, "directory", message);
                }
                _ => {}
            }
        }
        Some(out)
    }

    /// A value that holds a secret key: the message never shows it.
    pub(super) fn secret_key(&mut self, key: &str, item: &Item<'_>) {
        let message = format!(
            "{key} holds a secret key, which never goes in this file; remove it, and treat a key that other people \
             can have read as lost: bigbrotr key new identity"
        );
        self.error_at(key, item.span().start, "secret-key", message);
    }

    /// What the keys send out, checked across keys (docs/spec/config.md#errors): the network of each relay, the relays
    /// and the vantage of a publication, and the key files that a value needs.
    pub(super) fn outward(&mut self, config: &Config) {
        if self.reads(&["collect.networks"]) {
            let listed: &[RelayUrl] = match &config.relays {
                Relays::Listed(list) => list,
                Relays::Discovered => &[],
            };
            for (key, relays) in [
                ("collect.relays", listed),
                ("census.publish.relays", &config.publish.relays),
                ("rank.publish.relays", &config.rank.publish.relays),
            ] {
                if let Some(own) = config.serve.url.as_ref().filter(|own| relays.contains(own)) {
                    let message = format!(
                        "{} holds {}, the url of [serve]: this installation neither reads nor writes its own archive \
                         relay; remove it",
                        key.rsplit('.').next().unwrap_or(key),
                        own.shown()
                    );
                    let f = self.finding(key, self.at(key), "relay-url", message);
                    self.errors.push(f);
                }
                let mut left_out = relays
                    .iter()
                    .filter(|r| !config.networks.contains(&r.network()));
                if let Some(relay) = left_out.next() {
                    let (of, only) = match relay.network() {
                        Network::Tor => ("a Tor relay", "clearnet"),
                        _ => ("a clearnet relay", "tor"),
                    };
                    let message = format!(
                        "{} holds {}, {of}, and networks holds only \"{only}\", so nothing contacts it; write \
                         networks = [\"clearnet\", \"tor\"] in [collect], or remove the relay",
                        key.rsplit('.').next().unwrap_or(key),
                        relay.shown()
                    );
                    let f = self.finding(key, self.at(key), "network", message);
                    self.errors.push(f);
                }
            }
        }
        let mut canary = config.census.canary.iter();
        if let Some(relay) = canary.find(|r| r.network() != Network::Clearnet) {
            let key = "census.canary";
            let message = format!(
                "canary holds {}, and its relays say whether the network of this machine is down, so they are clearnet \
                 relays; remove it: the census asks other Tor relays by itself when one is silent",
                relay.shown()
            );
            let f = self.finding(key, self.at(key), "network", message);
            self.errors.push(f);
        }
        self.relay_without_url(&config.serve);
        let publish = &config.publish;
        let enabled = "census.publish.enabled";
        let is_served = config.serve.surfaces.contains(&Surface::Relay);
        if publish.enabled && publish.relays.is_empty() && !is_served {
            let message = "enabled = true with no relays, and surfaces of [serve] has no \"relay\", so nothing is \
                           published; write relays = [\"wss://…\"] in [census.publish], add \"relay\" to surfaces, or \
                           write enabled = false";
            let f = self.finding(enabled, self.at(enabled), "publish-relays", message.into());
            self.errors.push(f);
        }
        if publish.enabled
            && publish.vantage == Vantage::Auto
            && config.census.geo_database.is_none()
        {
            self.warn(
                enabled,
                "vantage",
                "vantage unknown: set [census.publish] vantage to a geohash of 2 characters, or to \"\" to leave it \
                 out; \"auto\" finds the place only with a [census] geo_database"
                    .into(),
            );
        }
        self.needs.key_file.clone_from(&publish.key_file);
        let (own, signer) = match publish.key_file {
            Some(_) => (KeyFile::Publish, "enabled = true"),
            None => (KeyFile::Identity, "enabled = true in [census.publish]"),
        };
        for (needed, key, value, file, role, purpose) in [
            (
                config.auth,
                "collect.auth",
                "auth = \"on\"",
                KeyFile::Identity,
                "collect",
                "AUTH",
            ),
            (publish.enabled, enabled, signer, own, "census", "NIP-66"),
            (
                config.census.write_probe,
                "census.write_probe",
                "write_probe = true",
                KeyFile::Probe,
                "census",
                "write probe",
            ),
        ] {
            if needed {
                let error = self.finding(key, self.at(key), "key-file", value.into());
                self.needs.all.push(Need {
                    file,
                    role,
                    purpose,
                    error,
                });
            }
        }
    }
}

/// `directory:<name>` is a word of the registry.
fn is_name(name: &str) -> bool {
    let word =
        |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_');
    name.len() <= NAME_MAX && name.bytes().all(word)
}

/// The directories as the document and the text name them.
pub(super) fn shown(directories: &[Directory]) -> Value {
    json!(directories.iter().map(Directory::shown).collect::<Vec<_>>())
}
