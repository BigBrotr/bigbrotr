//! The rules of the two files of the seed list (docs/spec/census.md#seeds, #seeds-exclude). `build` holds its own list
//! to them before it writes the file, and the test `deploy::seeds_file_parses` holds the shipped file to them.

use std::collections::HashSet;
use std::path::Path;

use bigbrotr_core::time::Date;
use bigbrotr_core::url::{self, RelayUrl};

use super::file::parse_time;

/// The keys of the header, in their order.
pub const HEADER: [&str; 14] = [
    "date",
    "staging",
    "criteria",
    "window",
    "network_rate",
    "relays_per_event",
    "nip77_share",
    "bytes",
    "bytes",
    "bytes",
    "bytes",
    "bytes",
    "text",
    "text_all",
];
/// Domains whose names do not last: quick tunnels, where a name lives as long as one run, and names that hold an
/// address, which can pass to somebody else.
const PASSING: [&str; 11] = [
    "trycloudflare.com",
    "ngrok-free.app",
    "ngrok-free.dev",
    "ngrok.app",
    "ngrok.io",
    "loca.lt",
    "lhr.life",
    "serveo.net",
    "pinggy.link",
    "sslip.io",
    "nip.io",
];
/// The words of the paths that bots make up, one to three of them joined by dashes: every such path of the candidates of
/// the first pass uses these 52 (census.md, sources: 86.5% of the URLs with a path).
const BOT_WORDS: [&str; 52] = [
    "alpha", "anchor", "beacon", "bravo", "charlie", "cipher", "delta", "dynamo", "echo", "ember",
    "flint", "foxtrot", "glyph", "golf", "haven", "hotel", "india", "ivory", "jade", "juliet",
    "karma", "kilo", "lantern", "lima", "marble", "mike", "nexus", "november", "onyx", "oscar",
    "papa", "prism", "quartz", "quebec", "raven", "romeo", "sable", "sierra", "tango", "titan",
    "umbra", "uniform", "vertex", "victor", "warden", "whiskey", "xenon", "xray", "yankee",
    "yonder", "zenith", "zulu",
];

/// The URL does not last or is no address of its own: its host is an IP address or a name of `PASSING`, or its last path
/// segment is made of `BOT_WORDS`, which the host serves as its one relay (census.md, alias test).
pub fn passing(url: &RelayUrl) -> bool {
    let host = url.host();
    let of = |d: &&str| host.strip_suffix(*d).is_some_and(|h| h.ends_with('.'));
    let last = url.path().rsplit('/').next().unwrap_or("");
    let words: Vec<&str> = last.split('-').collect();
    url.ip().is_some()
        || PASSING.iter().any(of)
        || (words.len() <= 3 && words.iter().all(|w| BOT_WORDS.contains(w)))
}

/// The shortest window of a list: one validation pass (start value).
pub const HOURS: u64 = 6;

/// The hosts of the relays whose operator asked the project to leave them out. A line with a URL stands for its host too:
/// most URLs of a host are one relay under many paths (docs/spec/census.md), and the list has one URL of a host, so
/// another path, port or scheme would take the place of the one that left.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Exclude {
    hosts: HashSet<String>,
}

impl Exclude {
    /// The list of the file at `path`. With no file there is no list: a build that took it for an empty one would bring
    /// back a relay that asked to leave.
    pub fn read(path: &Path) -> Result<Exclude, String> {
        let text = std::fs::read_to_string(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!(
                "{} is missing: write it with a line for each relay that asked to leave the list, as <URL or host>  # \
                 <YYYY-MM-DD> #<issue>, or with a comment line when none did",
                path.display()
            ),
            _ => format!("read {}: {e}", path.display()),
        })?;
        Exclude::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// One relay a line, `<canonical URL or host name>  # <YYYY-MM-DD> #<issue>`; blank lines and lines that start with
    /// `#` say nothing. A line of another form is an error: a request that is not read is a request that is lost.
    pub fn parse(text: &str) -> Result<Exclude, String> {
        let mut list = Exclude::default();
        for (n, line) in lines(text) {
            let (relay, why) = line.split_once("  # ").unwrap_or((line, ""));
            let asked = why.split_once(" #").is_some_and(|(day, issue)| {
                Date::parse_day(day).is_some()
                    && issue.parse::<u32>().is_ok_and(|i| i > 0)
                    && issue.bytes().all(|b| b.is_ascii_digit())
            });
            if !asked {
                return Err(format!(
                    "line {n}: write the day and the issue of the request after the relay, as \"  # 2027-01-20 #1234\""
                ));
            }
            let host = url::canonical(&format!("wss://{relay}")).ok();
            let named = canonical(relay).or(host.filter(|u| u.host() == relay));
            let Some(url) = named else {
                return Err(format!(
                    "line {n}: neither a URL in its canonical form (bigbrotr relay normalize prints it) nor the host name \
                     of one"
                ));
            };
            list.hosts.insert(url.host().to_owned());
        }
        Ok(list)
    }

    pub fn holds(&self, url: &RelayUrl) -> bool {
        self.hosts.contains(url.host())
    }
}

/// The lines that hold something, with their numbers.
fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let numbered = text.lines().enumerate().map(|(i, l)| (i + 1, l));
    numbered.filter(|(_, l)| !l.trim().is_empty() && !l.starts_with('#'))
}

/// The URL of a text that is its canonical form already.
fn canonical(text: &str) -> Option<RelayUrl> {
    url::canonical(text).ok().filter(|u| u.as_str() == text)
}

/// The URL lines of a list: URL, share, mean relays per event. `Err` names the line of another form.
pub fn rows(text: &str) -> Result<Vec<(String, f64, f64)>, String> {
    let row = |line: &str| {
        let (url, numbers) = line.split_once("  # ")?;
        let (share, mean) = numbers.split_once(' ')?;
        let number = |t: &str| {
            let digits = t.bytes().all(|b| b.is_ascii_digit() || b == b'.');
            t.parse::<f64>().ok().filter(|_| digits)
        };
        Some((url.to_owned(), number(share)?, number(mean)?))
    };
    lines(text)
        .map(|(n, l)| {
            row(l).ok_or_else(|| format!("line {n}: not \"<URL>  # <share> <relays per event>\""))
        })
        .collect()
}

/// The header lines, in order: key, value.
pub fn header(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.strip_prefix("# ")?.split_once(": "))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// Every rule that the text of a list can show, against the relays of `exclude`: how many relays it lists, or the first
/// rule that does not hold. The numbers of the header are read by the product's own parser
/// (`crates/bigbrotr/src/config/seeds.rs`), not here.
pub fn check(text: &str, exclude: &Exclude) -> Result<usize, String> {
    let head = header(text);
    let keys: Vec<&str> = head.iter().map(|(k, _)| k.as_str()).collect();
    if keys != HEADER {
        return Err(format!("the header has the keys {keys:?}, want {HEADER:?}"));
    }
    let value = |key: &str| head.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v);
    let window = value("window").split_once('/');
    let length = window.and_then(|(from, to)| parse_time(to)?.checked_sub(parse_time(from)?));
    if length.is_none_or(|s| s < HOURS * 3600) {
        return Err(format!(
            "the window of the header is no pass of {HOURS} h or more"
        ));
    }
    let rows = rows(text)?;
    if rows.is_empty() {
        return Err("the list has no relay".to_owned());
    }
    let (mut hosts, mut above) = (HashSet::new(), 0.0);
    for (n, (address, share, mean)) in rows.iter().enumerate() {
        let n = n + 1;
        let url = canonical(address)
            .ok_or_else(|| format!("relay {n}: the URL is not in its canonical form"))?;
        if url.secret_path() {
            return Err(format!("relay {n}: the URL has a secret path"));
        }
        if passing(&url) {
            return Err(format!(
                "relay {n}, {address}: a name that does not last, or a path that a bot made up"
            ));
        }
        if exclude.holds(&url) {
            return Err(format!(
                "relay {n}, {address}: its operator asked to leave the list"
            ));
        }
        if !hosts.insert(url.host().to_owned()) {
            return Err(format!("relay {n}, {address}: a second URL of its host"));
        }
        if *share < above || *share > 1.0 {
            return Err(format!(
                "relay {n}, {address}: the share is below the line above or over 1"
            ));
        }
        if *share <= 0.0 || *mean < 1.0 {
            return Err(format!(
                "relay {n}, {address}: the share is 0 or an event has under one relay"
            ));
        }
        above = *share;
    }
    Ok(rows.len())
}
