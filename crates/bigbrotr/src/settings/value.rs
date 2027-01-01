//! The types of the settings. Each one reads, checks and writes itself here, once: a setting of the table
//! (`super::table`) only names its type.

use bigbrotr_core::PubKey;
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::url::{self, Network, RelayUrl};
use bigbrotr_net::fetch::HttpUrl;
use bigbrotr_serve::settings::{Access, Block, NotABlock, NotAnOrigin, Origin, Surface};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::save::Address;
use toml::Spanned;
use toml::de::DeValue;

use super::size::{self, SizeError};
use crate::key::npub_text;

/// A value of the file, with its place.
pub(crate) type Item<'i> = Spanned<DeValue<'i>>;

/// Why a value is refused. The loader says which setting it is, what it takes, and what the file has in its place.
#[derive(Debug, Default)]
pub(crate) struct Wrong {
    /// The place of the entry of a list; `None`: the value itself.
    pub(crate) at: Option<usize>,
    /// The rule in words; empty for a value of another type, where what the setting takes says it all.
    pub(crate) why: String,
}

impl From<String> for Wrong {
    fn from(why: String) -> Wrong {
        Wrong { at: None, why }
    }
}

impl From<&str> for Wrong {
    fn from(why: &str) -> Wrong {
        why.to_owned().into()
    }
}

pub(crate) trait Value: Sized {
    /// What a person can write, with an example.
    fn takes() -> String;
    fn read(item: &Item<'_>) -> Result<Self, Wrong>;
    /// As the file has it: `read` gives the same value back.
    fn write(&self) -> String;
    /// As other people can see it.
    fn shown(&self) -> String {
        self.write()
    }
}

/// What a message shows of a refused value. A log keeps the message, and a person can write a secret in the wrong place:
/// so a key, a token, and a URL that is no plain relay are never shown.
pub(crate) fn shown(raw: &str) -> String {
    let raw = raw.trim();
    if raw.starts_with(['[', '{']) {
        return raw.chars().take(1).chain("…".chars()).collect();
    }
    let text = raw.trim_matches(['"', '\'']);
    let lower = text.to_ascii_lowercase();
    let holds = |parts: &[&str]| parts.iter().any(|part| lower.contains(part));
    let is_key = text.len() >= 40 && text.bytes().all(|b| b.is_ascii_alphanumeric());
    if is_key || holds(&["nsec1", bigbrotr_serve::tokens::PREFIX]) {
        return "(not shown)".to_owned();
    }
    if holds(&["//", "\\", "@", "?", "#", "http", "ws:", "wss"]) {
        let relay = url::reference(text).ok();
        return relay.map_or("(a URL, not shown)".to_owned(), |relay| {
            quoted(&relay.shown())
        });
    }
    raw.chars().take(60).collect()
}

/// `text` as a TOML string.
pub(crate) fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

pub(crate) fn string<'a>(item: &'a Item<'_>) -> Result<&'a str, Wrong> {
    match item.get_ref() {
        DeValue::String(text) => Ok(text.trim()),
        _ => Err(Wrong::default()),
    }
}

fn whole(item: &Item<'_>) -> Result<u64, Wrong> {
    match item.get_ref() {
        DeValue::Integer(n) => {
            u64::from_str_radix(n.as_str(), n.radix()).map_err(|_| Wrong::default())
        }
        _ => Err(Wrong::default()),
    }
}

fn bytes(text: &str) -> Result<u64, Wrong> {
    size::parse(text).map_err(|e| match e {
        SizeError::NoUnit => format!("no unit: \"{text}GB\" or \"{text}MB\"?").into(),
        e => e.to_string().into(),
    })
}

impl Value for bool {
    fn takes() -> String {
        "true or false".into()
    }
    fn read(item: &Item<'_>) -> Result<bool, Wrong> {
        match item.get_ref() {
            DeValue::Boolean(is) => Ok(*is),
            _ => Err(Wrong::default()),
        }
    }
    fn write(&self) -> String {
        self.to_string()
    }
}

/// A whole number from `LEAST` to `MOST`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Whole<const LEAST: u32, const MOST: u32>(pub(crate) u32);

impl<const LEAST: u32, const MOST: u32> Value for Whole<LEAST, MOST> {
    fn takes() -> String {
        format!("a whole number from {LEAST} to {MOST}")
    }
    fn read(item: &Item<'_>) -> Result<Self, Wrong> {
        let n = u32::try_from(whole(item)?).ok();
        let n = n.filter(|n| (LEAST..=MOST).contains(n));
        n.map(Whole).ok_or_else(Wrong::default)
    }
    fn write(&self) -> String {
        self.0.to_string()
    }
}

/// A port of this computer.
pub(crate) type Port = Whole<1, 65_535>;

/// Days, as `"35 days"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Days<const LEAST: u32>(pub(crate) u32);

impl<const LEAST: u32> Value for Days<LEAST> {
    fn takes() -> String {
        format!("a number of days from {LEAST} to 3650, as \"35 days\"")
    }
    fn read(item: &Item<'_>) -> Result<Self, Wrong> {
        match bigbrotr_core::time::quantity(string(item)?) {
            Some((n, "d" | "day" | "days")) if (LEAST..=3_650).contains(&n) => Ok(Days(n)),
            _ => Err(Wrong::default()),
        }
    }
    fn write(&self) -> String {
        quoted(&format!("{} days", self.0))
    }
}

/// A size in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Size(pub(crate) u64);

impl Value for Size {
    fn takes() -> String {
        "a size, as \"16GB\"".into()
    }
    fn read(item: &Item<'_>) -> Result<Size, Wrong> {
        bytes(string(item)?).map(Size)
    }
    fn write(&self) -> String {
        quoted(&size::text(self.0))
    }
}

/// `"auto"`: the product works it out on this machine; or what a person wrote, which always wins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Auto<T> {
    #[default]
    Auto,
    Is(T),
}

impl<T> Auto<T> {
    pub(crate) fn set(self) -> Option<T> {
        match self {
            Auto::Auto => None,
            Auto::Is(value) => Some(value),
        }
    }
}

fn is(item: &Item<'_>, word: &str) -> bool {
    matches!(item.get_ref(), DeValue::String(text) if text == word)
}

impl<T: Value> Value for Auto<T> {
    fn takes() -> String {
        format!("\"auto\", or {}", T::takes())
    }
    fn read(item: &Item<'_>) -> Result<Self, Wrong> {
        if is(item, "auto") {
            return Ok(Auto::Auto);
        }
        T::read(item).map(Auto::Is)
    }
    fn write(&self) -> String {
        match self {
            Auto::Auto => quoted("auto"),
            Auto::Is(value) => value.write(),
        }
    }
}

/// A limit of bytes, a second or a month; `None`: no limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limit<const A_SECOND: bool>(pub(crate) Option<u64>);

impl<const A_SECOND: bool> Value for Limit<A_SECOND> {
    fn takes() -> String {
        let of = if A_SECOND {
            "a rate, as \"5MB/s\""
        } else {
            "a size, as \"16KiB\" or \"500GB\""
        };
        format!("\"none\", or {of}")
    }
    fn read(item: &Item<'_>) -> Result<Self, Wrong> {
        let text = string(item)?;
        if text == "none" {
            return Ok(Limit(None));
        }
        let size = match text.strip_suffix("/s") {
            Some(size) if A_SECOND => size,
            None if !A_SECOND => text,
            _ => return Err(Wrong::default()),
        };
        match bytes(size)? {
            0 => Err("0 would stop it; \"none\" is no limit".into()),
            n => Ok(Limit(Some(n))),
        }
    }
    fn write(&self) -> String {
        let a_second = if A_SECOND { "/s" } else { "" };
        quoted(&self.0.map_or_else(
            || "none".to_owned(),
            |n| format!("{}{a_second}", size::text(n)),
        ))
    }
}

impl Value for DiskFreeMin {
    fn takes() -> String {
        "\"auto\", a size, as \"200GB\", or a part of the disk from \"10%\" to \"50%\"".into()
    }
    fn read(item: &Item<'_>) -> Result<Self, Wrong> {
        let text = string(item)?;
        if text == "auto" {
            return Ok(DiskFreeMin::Auto);
        }
        let Some(percent) = text.strip_suffix('%') else {
            return bytes(text).map(DiskFreeMin::Bytes);
        };
        let percent = percent.parse().ok().filter(|p| (10..=50).contains(p));
        percent.map(DiskFreeMin::Percent).ok_or_else(Wrong::default)
    }
    fn write(&self) -> String {
        quoted(&match self {
            DiskFreeMin::Auto => "auto".to_owned(),
            DiskFreeMin::Bytes(n) | DiskFreeMin::Refusal(n) => size::text(*n),
            DiskFreeMin::Percent(p) => format!("{p}%"),
        })
    }
}

/// A word of a closed list.
macro_rules! words {
    ($($name:ty { $($word:literal => $value:path),+ })+) => {$(
        impl Value for $name {
            fn takes() -> String {
                [$(quoted($word)),+].join(" or ")
            }
            fn read(item: &Item<'_>) -> Result<Self, Wrong> {
                match string(item)? {
                    $($word => Ok($value),)+
                    _ => Err(Wrong::default()),
                }
            }
            fn write(&self) -> String {
                quoted(match self { $($value => $word),+ })
            }
        }
    )+};
}

/// Which alerts are messages to `secrets/notify_url`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Notify {
    /// Those on which a person must act.
    #[default]
    Action,
    All,
}

words! {
    Access { "private" => Access::Private, "public" => Access::Public }
    Notify { "action" => Notify::Action, "all" => Notify::All }
}

/// A text that can be missing: an empty one is a setting that is not set.
macro_rules! texts {
    ($($(#[$doc:meta])* $name:ident: $takes:literal, $read:expr;)+) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, Default, PartialEq, Eq)]
        pub(crate) struct $name(pub(crate) Option<String>);

        impl Value for $name {
            fn takes() -> String {
                $takes.into()
            }
            fn read(item: &Item<'_>) -> Result<Self, Wrong> {
                let text = string(item)?;
                if text.is_empty() {
                    return Ok($name(None));
                }
                let read: fn(&str) -> Result<(), Wrong> = $read;
                read(text).map(|()| $name(Some(text.to_owned())))
            }
            fn write(&self) -> String {
                quoted(self.0.as_deref().unwrap_or_default())
            }
        }
    )+};
}

/// `Ok` when `is`, else a value that is not what the setting takes.
fn when(is: bool) -> Result<(), Wrong> {
    is.then_some(()).ok_or_else(Wrong::default)
}

/// The identifiers of the SPDX licence list, one a line below the line of its version.
const LICENCES: &str = include_str!("licences.txt");

texts! {
    /// It stands in every line that cites a number.
    Name: "one line of text, at most 64 characters", |text| {
        when(text.chars().count() <= 64 && !text.chars().any(char::is_control))
    };
    /// It goes in the `User-Agent` that every relay sees.
    Contact: "https://…, mailto:… or nostr:npub1…, at most 200 characters with no space", |text| {
        when(is_contact(text))
    };
    Nip05: "a NIP-05 name in lower case, as \"_@example.org\"", |text| when(is_nip05(text));
    Licence: "an SPDX name, as \"CC0-1.0\" or \"CC-BY-4.0\"", |text| {
        let near = |known: &&str| known.eq_ignore_ascii_case(text);
        match LICENCES.lines().skip(1).find(near) {
            Some(known) if known == text => Ok(()),
            Some(known) => Err(format!("did you mean \"{known}\"?").into()),
            None => Err("no name of https://spdx.org/licenses/".into()),
        }
    };
    /// A place database of MaxMind's form.
    Database: "the path of a .mmdb file", |text| {
        when(text.ends_with(".mmdb") && !text.contains("//"))
    };
    /// A key file of the person's own.
    KeyPath: "the path of a key file, as \"/run/secrets/nip66_key\"", |text| {
        when(text.contains('/') && !text.contains("//"))
    };
    /// Where the backups go. An `s3://` target has its login in `secrets/backup_credentials`, never here.
    Target: "file:///<folder> or s3://<bucket>/<folder>", |text| match Address::parse(text) {
        Ok(_) => Ok(()),
        Err(bigbrotr_store::Error::BackupRefused { reason, .. }) => Err(reason.into()),
        Err(_) => Err(Wrong::default()),
    };
}

/// Where this installation measures from, as it says itself in its census.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Vantage {
    /// The place of its address in the place database.
    #[default]
    Auto,
    /// A geohash of 2 characters.
    Cell(String),
    Unsaid,
}

impl Value for Vantage {
    fn takes() -> String {
        "\"auto\", a geohash of 2 characters, as \"u0\", or \"\" for not said".into()
    }
    fn read(item: &Item<'_>) -> Result<Vantage, Wrong> {
        const GEOHASH: &str = "0123456789bcdefghjkmnpqrstuvwxyz";
        match string(item)? {
            "auto" => Ok(Vantage::Auto),
            "" => Ok(Vantage::Unsaid),
            cell if cell.len() == 2 && cell.chars().all(|c| GEOHASH.contains(c)) => {
                Ok(Vantage::Cell(cell.to_owned()))
            }
            _ => Err(Wrong::default()),
        }
    }
    fn write(&self) -> String {
        quoted(match self {
            Vantage::Auto => "auto",
            Vantage::Cell(cell) => cell,
            Vantage::Unsaid => "",
        })
    }
}

fn is_contact(text: &str) -> bool {
    let known = if let Some(rest) = text.strip_prefix("https://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        !host.is_empty() && !host.contains('@')
    } else if let Some(address) = text.strip_prefix("mailto:") {
        matches!(address.split_once('@'), Some((user, host))
            if !user.is_empty() && !host.is_empty() && !host.contains('@'))
    } else if let Some(key) = text.strip_prefix("nostr:") {
        key.starts_with("npub1") && matches!(decode(key), Ok(Input::Author(_)))
    } else {
        false
    };
    known && text.len() <= 200 && bigbrotr_net::user_agent(Some(text)).is_ok()
}

fn is_nip05(text: &str) -> bool {
    let word = |s: &str, more: &[u8]| {
        let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || more.contains(&b);
        !s.is_empty() && s.bytes().all(allowed)
    };
    matches!(text.split_once('@'), Some((name, domain))
        if word(name, b"-_.") && domain.contains('.') && domain.split('.').all(|l| word(l, b"-")))
}

/// The data folder, as Compose mounts it: a path with a `:` breaks a mount, one without `/` or `./` at its start names a
/// volume, and the containers cannot find `~` and `..` from their own folders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Folder(pub(crate) String);

impl Value for Folder {
    fn takes() -> String {
        "a folder, as \"./data\" or \"/mnt/disk/bigbrotr\", with no \"..\" and no \":\"".into()
    }
    fn read(item: &Item<'_>) -> Result<Folder, Wrong> {
        let text = string(item)?;
        let path = text.trim_end_matches('/');
        let starts = path.starts_with('/') || path.starts_with("./");
        let plain = !path.contains(':') && !path.chars().any(char::is_control);
        when(starts && plain && !path.split('/').any(|part| part == ".."))?;
        Ok(Folder(path.to_owned()))
    }
    fn write(&self) -> String {
        quoted(&self.0)
    }
}

/// The name of the Compose project, which names the containers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Project(pub(crate) String);

impl Value for Project {
    fn takes() -> String {
        "a name of lower-case letters, digits, - and _".into()
    }
    fn read(item: &Item<'_>) -> Result<Project, Wrong> {
        let text = string(item)?;
        let holds = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b);
        when(text.bytes().all(holds) && !text.is_empty() && !text.starts_with(['-', '_']))?;
        Ok(Project(text.to_owned()))
    }
    fn write(&self) -> String {
        quoted(&self.0)
    }
}

/// The address at which other people reach this installation: of its pages, and of its relay below it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Site(Option<String>);

impl Site {
    pub(crate) fn text(&self) -> Option<&str> {
        self.0.as_deref()
    }

    /// Where clients read the archive relay.
    pub(crate) fn relay(&self) -> Option<RelayUrl> {
        let rest = self.0.as_deref()?;
        let rest = rest.strip_prefix("http")?;
        url::canonical(&format!("ws{rest}/relay")).ok()
    }

    /// The name that the certificate is for: that of an `https` address with no port and no path.
    pub(crate) fn host(&self) -> Option<&str> {
        let host = self.0.as_deref()?.strip_prefix("https://")?;
        (!host.contains(['/', ':'])).then_some(host)
    }
}

impl Value for Site {
    fn takes() -> String {
        "the address that people open, as \"https://observatory.example.org\"".into()
    }
    fn read(item: &Item<'_>) -> Result<Site, Wrong> {
        let text = string(item)?.trim_end_matches('/');
        if text.is_empty() {
            return Ok(Site(None));
        }
        let text = text.strip_suffix("/relay").unwrap_or(text);
        let site = Site(Some(text.to_owned()));
        when(!text.contains(['?', '#', '@']) && HttpUrl::parse(text).is_ok())?;
        when(site.relay().is_some())?;
        Ok(site)
    }
    fn write(&self) -> String {
        quoted(self.0.as_deref().unwrap_or_default())
    }
}

/// An entry of a list. One that stands twice counts once.
pub(crate) trait Entry: Sized + PartialEq {
    /// The list in words, with an example.
    const MANY: &'static str;
    /// Why the list cannot be empty.
    const NEEDS_ONE: Option<&'static str> = None;
    fn read(text: &str) -> Result<Self, Wrong>;
    fn text(&self) -> String;
    fn shown(&self) -> String {
        self.text()
    }
    /// The order of the file means nothing where this gives another one.
    fn in_order(list: Vec<Self>) -> Vec<Self> {
        list
    }
}

fn list(texts: impl Iterator<Item = String>) -> String {
    let texts: Vec<String> = texts.map(|text| quoted(&text)).collect();
    format!("[{}]", texts.join(", "))
}

impl<T: Entry> Value for Vec<T> {
    fn takes() -> String {
        T::MANY.into()
    }
    fn read(item: &Item<'_>) -> Result<Self, Wrong> {
        let DeValue::Array(entries) = item.get_ref() else {
            return Err(Wrong::default());
        };
        let mut all = Vec::new();
        for entry in entries.iter() {
            let read = string(entry).and_then(T::read);
            let read = read.map_err(|wrong| Wrong {
                at: Some(entry.span().start),
                ..wrong
            })?;
            if !all.contains(&read) {
                all.push(read);
            }
        }
        match T::NEEDS_ONE {
            Some(why) if all.is_empty() => Err(why.into()),
            _ => Ok(T::in_order(all)),
        }
    }
    fn write(&self) -> String {
        list(self.iter().map(T::text))
    }
    fn shown(&self) -> String {
        list(self.iter().map(T::shown))
    }
}

impl Entry for RelayUrl {
    const MANY: &'static str = "a list of relays, as [\"wss://relay.example.com\"]";
    fn read(text: &str) -> Result<RelayUrl, Wrong> {
        let relay = url::reference(text).map_err(|e| e.to_string())?;
        match relay.network() {
            Network::Clearnet | Network::Tor => Ok(relay),
            other => Err(format!("the network {} is not read yet", other.as_str()).into()),
        }
    }
    fn text(&self) -> String {
        self.as_str().to_owned()
    }
    /// With no secret path.
    fn shown(&self) -> String {
        RelayUrl::shown(self)
    }
}

impl Entry for Network {
    const MANY: &'static str = "a list of \"clearnet\" and \"tor\"";
    const NEEDS_ONE: Option<&'static str> = Some("with no network nothing is contacted");
    fn read(text: &str) -> Result<Network, Wrong> {
        let mut known = [Network::Clearnet, Network::Tor].into_iter();
        known
            .find(|n| n.as_str() == text)
            .ok_or_else(Wrong::default)
    }
    fn text(&self) -> String {
        self.as_str().to_owned()
    }
}

impl Entry for Surface {
    const MANY: &'static str = "a list of \"web\", \"api\" and \"relay\"";
    const NEEDS_ONE: Option<&'static str> = Some("with no door nobody can read anything");
    fn read(text: &str) -> Result<Surface, Wrong> {
        let mut all = Surface::ALL.into_iter();
        all.find(|s| s.as_str() == text).ok_or_else(Wrong::default)
    }
    fn text(&self) -> String {
        self.as_str().to_owned()
    }
    fn in_order(list: Vec<Surface>) -> Vec<Surface> {
        let all = Surface::ALL.into_iter();
        all.filter(|s| list.contains(s)).collect()
    }
}

/// One network, for the few that change the one of the proxy.
impl Value for Block {
    fn takes() -> String {
        format!("a network of its own, as \"{}\"", Block::EDGE)
    }

    fn read(item: &Item<'_>) -> Result<Block, Wrong> {
        <Block as Entry>::read(string(item)?)
    }

    fn write(&self) -> String {
        quoted(&self.to_string())
    }
}

impl Entry for Block {
    const MANY: &'static str = "a list of addresses, as [\"10.0.0.5\", \"172.20.0.0/16\"]";
    fn read(text: &str) -> Result<Block, Wrong> {
        text.parse().map_err(|e| match e {
            NotABlock::Form => Wrong::default(),
            NotABlock::Everyone => {
                "it holds every address, so each visitor could name another one".into()
            }
            NotABlock::HostBits(block) => format!("did you mean \"{block}\"?").into(),
        })
    }
    fn text(&self) -> String {
        self.to_string()
    }
}

impl Entry for Origin {
    const MANY: &'static str = "a list of web pages, as [\"https://app.example.org\"]";
    fn read(text: &str) -> Result<Origin, Wrong> {
        text.parse().map_err(|e| match e {
            NotAnOrigin::Wildcard => "one entry is one page, with no *".into(),
            NotAnOrigin::Form => "write only the scheme and the host, with no path".into(),
        })
    }
    fn text(&self) -> String {
        self.as_str().to_owned()
    }
}

impl Entry for PubKey {
    const MANY: &'static str = "a list of public keys, as [\"npub1…\"]";
    fn read(text: &str) -> Result<PubKey, Wrong> {
        let key = match decode(text) {
            Ok(Input::Author(key)) if text.starts_with("npub1") => Some(key),
            Ok(Input::Hex(id)) => Some(PubKey(id.0)),
            _ => None,
        };
        key.filter(|key| key.is_key()).ok_or_else(Wrong::default)
    }
    fn text(&self) -> String {
        npub_text(*self)
    }
    fn in_order(mut list: Vec<PubKey>) -> Vec<PubKey> {
        list.sort_unstable();
        list
    }
}

/// `relays`: what the product finds by itself, or a list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Relays {
    #[default]
    Discovered,
    Listed(Vec<RelayUrl>),
}

impl Value for Relays {
    fn takes() -> String {
        format!("\"discovered\", or {}", RelayUrl::MANY)
    }
    fn read(item: &Item<'_>) -> Result<Relays, Wrong> {
        if is(item, "discovered") {
            return Ok(Relays::Discovered);
        }
        Value::read(item).map(Relays::Listed)
    }
    fn write(&self) -> String {
        match self {
            Relays::Discovered => quoted("discovered"),
            Relays::Listed(list) => list.write(),
        }
    }
    fn shown(&self) -> String {
        match self {
            Relays::Discovered => self.write(),
            Relays::Listed(list) => Value::shown(list),
        }
    }
}

impl Value for OwnHosts {
    fn takes() -> String {
        "a list of host names, as [\"relay.example.com\"]".into()
    }
    fn read(item: &Item<'_>) -> Result<OwnHosts, Wrong> {
        let DeValue::Array(entries) = item.get_ref() else {
            return Err(Wrong::default());
        };
        let mut hosts = Vec::new();
        for entry in entries.iter() {
            let text = string(entry).unwrap_or_default();
            // A port, a path or a login is more than a host, and the URL rules take a `*`.
            let host = url::reference(&format!("wss://{text}")).ok();
            let host = host.map(|u| u.host().to_owned());
            let host = host.filter(|host| host.eq_ignore_ascii_case(text) && !host.contains('*'));
            hosts.push(host.ok_or(Wrong {
                at: Some(entry.span().start),
                why: "not the name of a host".into(),
            })?);
        }
        Ok(OwnHosts::new(hosts))
    }
    fn write(&self) -> String {
        list(self.names().map(str::to_owned))
    }
}

/// When the daily work of `maintain` starts: a time of the day, in UTC or at an offset from it. No time zone: a rule of
/// summer time would need the zone files, and moves the hour by one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QuietHour {
    /// Minutes after midnight.
    minute: i64,
    /// Minutes east of UTC, at most 14 h either way.
    offset: i64,
}

impl Default for QuietHour {
    fn default() -> QuietHour {
        QuietHour {
            minute: 180,
            offset: 0,
        }
    }
}

impl QuietHour {
    /// `HH:MM`, which is UTC, or `HH:MM+HH:MM`.
    pub(crate) fn parse(text: &str) -> Option<QuietHour> {
        let (time, offset) = match text.find(['+', '-']) {
            Some(at) => (&text[..at], offset(&text[at..])?),
            None => (text, 0),
        };
        let minute = clock(time)?;
        (minute < 24 * 60).then_some(QuietHour { minute, offset })
    }

    /// The default hour at the offset `text`, as `date +%z` writes it.
    pub(crate) fn at_offset(text: &str) -> Option<QuietHour> {
        let offset = offset(text)?;
        Some(QuietHour {
            offset,
            ..QuietHour::default()
        })
    }

    /// The hour in ms after midnight UTC.
    pub(crate) fn utc_ms(self) -> i64 {
        (self.minute - self.offset).rem_euclid(24 * 60) * 60_000
    }
}

impl std::fmt::Display for QuietHour {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:02}:{:02}", self.minute / 60, self.minute % 60)?;
        if self.offset == 0 {
            return Ok(());
        }
        let (sign, far) = (if self.offset < 0 { '-' } else { '+' }, self.offset.abs());
        write!(f, "{sign}{:02}:{:02}", far / 60, far % 60)
    }
}

/// `+09:00` or `+0900`, in minutes.
fn offset(text: &str) -> Option<i64> {
    let (sign, far) = match text.split_at_checked(1)? {
        ("+", far) => (1, far),
        ("-", far) => (-1, far),
        _ => return None,
    };
    let minutes = match far.split_at_checked(2) {
        Some((hour, minute)) if minute.len() == 2 => clock(&format!("{hour}:{minute}")),
        _ => clock(far),
    }?;
    (minutes <= 14 * 60).then_some(sign * minutes)
}

/// `HH:MM`, two digits each, in minutes.
fn clock(text: &str) -> Option<i64> {
    let (hour, minute) = text.split_once(':')?;
    let two = |text: &str| -> Option<i64> {
        let digits = text.len() == 2 && text.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| text.parse().ok())?
    };
    let (hour, minute) = (two(hour)?, two(minute)?);
    (minute < 60).then_some(hour * 60 + minute)
}

impl Value for QuietHour {
    fn takes() -> String {
        "a time of the day in UTC, as \"03:00\", or with your offset, as \"03:00+09:00\"".into()
    }
    fn read(item: &Item<'_>) -> Result<QuietHour, Wrong> {
        QuietHour::parse(string(item)?).ok_or_else(Wrong::default)
    }
    fn write(&self) -> String {
        quoted(&self.to_string())
    }
}
