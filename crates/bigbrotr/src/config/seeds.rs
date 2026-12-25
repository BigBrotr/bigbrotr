//! The seed list (docs/spec/census.md#seeds): its header gives the network rate and the relays per event, each URL
//! line the cumulative event share and the mean relays per event of the first N lines. Every rate that `config check`
//! uses comes from here, never from a constant of the code (docs/spec/config.md#shares, "Events per day").

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use bigbrotr_core::kinds::ENCRYPTED;
use bigbrotr_core::url::Network;
use bigbrotr_core::{Kind, url};

/// The list this binary ships: `config/seeds.txt` of the build, copied by `build.rs`; empty when the build had none.
const SHIPPED: &str = include_str!(concat!(env!("OUT_DIR"), "/seeds.txt"));

/// Names a seed list file in place of the shipped one: the tests give a fixture header, so their numbers do not move
/// with each refresh of the shipped list.
pub(crate) const ENV: &str = "BIGBROTR_SEEDS";

/// Shares and means are written with at most this many decimals: parts per million.
pub(crate) const PPM: u64 = 1_000_000;

/// The kind groups of docs/spec/data.md#kind-group-ids: every kind that is not ephemeral is in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Group {
    Encrypted,
    App,
    Social,
    Other,
}

impl Group {
    /// In the order of the header, by which the arrays of `Bytes` are read.
    pub(crate) const ALL: [Group; 4] = [Group::Encrypted, Group::App, Group::Social, Group::Other];

    fn name(self) -> &'static str {
        match self {
            Group::Encrypted => "encrypted",
            Group::App => "app",
            Group::Social => "social",
            Group::Other => "other",
        }
    }

    pub(crate) fn of(kind: u16) -> Option<Group> {
        match kind {
            _ if ENCRYPTED.contains(&Kind(kind)) => Some(Group::Encrypted),
            334 | 1000 | 30078 => Some(Group::App),
            0 | 1 | 3 | 5 | 6 | 7 | 9735 | 10002 => Some(Group::Social),
            20_000..=29_999 => None,
            _ => Some(Group::Other),
        }
    }
}

/// The content that the header counts as large, in bytes, and the value of `content_max` that leaves it out: of a kind
/// that people do not read, a content above it (docs/spec/config.md#content-max).
pub(crate) const LARGE: u32 = 16 * 1024;

/// The `bytes` lines of the header: what a stored event takes at the default levels, by kind group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bytes {
    /// The share of each group in the stored events, in millionths.
    pub(crate) share: [u64; 4],
    /// The bytes of the `events` rows of each group, per event of the group.
    pub(crate) events: [u64; 4],
    /// The part of `events` that is large content (`LARGE`). A few authors write most of it, so it is another one in
    /// each archive: the numbers with it and without it are the range of the estimate.
    pub(crate) large: [u64; 4],
    /// The bytes of the whole record, per event.
    pub(crate) total: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Seeds {
    /// `# date:` of the header; `None`: this is `Seeds::none`.
    pub(crate) date: Option<String>,
    /// `# network_rate:`: distinct events a day.
    pub(crate) network_rate: u64,
    /// `# relays_per_event:` over the whole staging registry, in millionths.
    pub(crate) relays_per_event: u64,
    /// `# nip77_share:`, the lowest and the highest share of the copies on relays that serve NIP-77, in millionths.
    /// `Err` says why there is none; only the download of history needs it.
    pub(crate) nip77_share: Result<[u64; 2], String>,
    /// `# bytes:`. `Err` names the line that is missing or wrong: the estimates of the disk are not known then, and
    /// no other number depends on it.
    pub(crate) bytes: Result<Bytes, String>,
    /// `# text:` and `# text_all:`, the bytes of content per stored event, uncompressed and compressed: of the kinds of
    /// `[search] kinds = "text"`, and of every kind. `Err` says why there is none; only the cost of the text index needs
    /// them.
    pub(crate) text: Result<[u64; 2], String>,
    pub(crate) text_all: Result<[u64; 2], String>,
    pub(crate) lines: Vec<Line>,
    /// The lines that `on` left out, by network.
    pub(crate) elsewhere: BTreeMap<Network, usize>,
    /// The 1-based line of each URL: a list of thousands of relays is matched against the seed list at once.
    index: HashMap<String, usize>,
}

/// The share of the distinct events that a relay outside the list serves at least, however short the list is: that of the
/// largest relay of the test corpus (bucket 00).
const LARGEST_RELAY: u64 = 178_000;

/// One URL line: the numbers are those of the first N lines, N being its line number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    /// The canonical form (docs/spec/census.md#url-rules), as a listed relay compares to it.
    pub(crate) url: String,
    pub(crate) network: Network,
    /// The cumulative share of distinct events, in millionths.
    pub(crate) share: u64,
    /// The mean relays per event, in millionths.
    pub(crate) relays_per_event: u64,
    /// The share of the distinct events that this relay serves alone, in millionths: the copies of the first N lines
    /// less those of the lines above. The numbers of a line are rounded, so it is held to what is always true: at least
    /// the events that no line above has, at most those of the first N lines. Never 0: each relay of a list served an
    /// event, and a millionth is the least that a line can say.
    pub(crate) own: u64,
}

impl Seeds {
    /// The list of `BIGBROTR_SEEDS`, else the shipped one; `None` when there is neither. `Err` names the file and the
    /// line that cannot be read.
    pub(crate) fn load() -> Option<Result<Seeds, String>> {
        Seeds::load_from(std::env::var_os(ENV))
    }

    /// `load` with `var` as the value of `BIGBROTR_SEEDS`.
    pub(crate) fn load_from(var: Option<std::ffi::OsString>) -> Option<Result<Seeds, String>> {
        if let Some(path) = var.filter(|p| !p.is_empty()) {
            let name = path.to_string_lossy().into_owned();
            return Some(
                std::fs::read_to_string(&path)
                    .map_err(|e| format!("cannot read {name} ({ENV}): {e}"))
                    .and_then(|text| parse(&text).map_err(|e| format!("{name}: {e}"))),
            );
        }
        (!SHIPPED.is_empty())
            .then(|| parse(SHIPPED).map_err(|e| format!("the shipped config/seeds.txt: {e}")))
    }

    /// What stands for the list in a build with none, when the file names its relays: no line, and two bounds
    /// (docs/spec/config.md#shares, "Without a seed list"). Every estimate of the disk and the traffic of such a relay is
    /// not known, as for each relay outside a list.
    pub(crate) fn none() -> Seeds {
        let why = || "unknown until 24 h of collection".to_owned();
        Seeds {
            date: None,
            network_rate: 3_000_000,
            // No bound: it is the mean over a registry that no one measured.
            relays_per_event: u64::MAX,
            nip77_share: Err(why()),
            bytes: Err(why()),
            text: Err(why()),
            text_all: Err(why()),
            lines: Vec::new(),
            elsewhere: BTreeMap::new(),
            index: HashMap::new(),
        }
    }

    /// The list as a file with `networks` reads it: its lines on those networks, and nothing contacts the others. Each
    /// line keeps its numbers, which count the lines left out above it too, so an estimate is never below the events of
    /// the relays that stay.
    pub(crate) fn on(&self, networks: &[Network]) -> Cow<'_, Seeds> {
        if self.lines.iter().all(|l| networks.contains(&l.network)) {
            return Cow::Borrowed(self);
        }
        let (lines, others): (Vec<Line>, Vec<Line>) = self
            .lines
            .iter()
            .cloned()
            .partition(|l| networks.contains(&l.network));
        let mut elsewhere = self.elsewhere.clone();
        for line in others {
            *elsewhere.entry(line.network).or_default() += 1;
        }
        Cow::Owned(Seeds {
            index: index(&lines),
            lines,
            elsewhere,
            ..self.clone()
        })
    }

    /// `seed list 2026-12-14`, as a text names the source of a number.
    pub(crate) fn name(date: Option<&str>) -> String {
        date.map_or("no seed list".to_owned(), |date| {
            format!("seed list {date}")
        })
    }

    /// The events a day of the first `n` lines: the network rate × the share of line `n`.
    pub(crate) fn rate(&self, n: usize) -> u64 {
        match n.checked_sub(1).and_then(|i| self.lines.get(i)) {
            Some(line) => mul_ppm(self.network_rate, line.share),
            None => 0,
        }
    }

    /// The rate that a relay outside the list counts with: that of the relay with the most events on it.
    pub(crate) fn outside_rate(&self) -> u64 {
        let largest = self.lines.iter().map(|l| l.own).max();
        let largest = largest.unwrap_or(0).max(LARGEST_RELAY);
        mul_ppm(self.network_rate, largest)
    }

    /// The 1-based number of the line of each URL, by its canonical form.
    pub(crate) fn order(self) -> HashMap<String, usize> {
        self.index
    }

    /// The 1-based number of the line of `url` (canonical form), if it is on the list.
    pub(crate) fn line_of(&self, url: &str) -> Option<usize> {
        self.index.get(url).copied()
    }
}

fn index(lines: &[Line]) -> HashMap<String, usize> {
    let mut index = HashMap::new();
    for (i, l) in lines.iter().enumerate() {
        index.entry(l.url.clone()).or_insert(i + 1);
    }
    index
}

/// `value × ppm ÷ 10^6`, in u128 so no product overflows.
pub(crate) fn mul_ppm(value: u64, ppm: u64) -> u64 {
    u64::try_from(u128::from(value) * u128::from(ppm) / u128::from(PPM)).unwrap_or(u64::MAX)
}

/// The two values of `# nip77_share:` on line `n`.
fn range(n: usize, value: &str) -> Result<[u64; 2], String> {
    let mut values = value.split_whitespace().map(decimal);
    match (values.next(), values.next(), values.next()) {
        (Some(Some(low)), Some(Some(high)), None) if low <= high && high <= PPM => Ok([low, high]),
        _ => Err(format!("line {n} of the seed list is no NIP-77 share")),
    }
}

/// The two values of `# text:` or `# text_all:` on line `n`.
fn content(n: usize, value: &str) -> Result<[u64; 2], String> {
    let mut values = value.split_whitespace().map(str::parse);
    match (values.next(), values.next(), values.next()) {
        (Some(Ok(plain)), Some(Ok(compressed)), None) => Ok([plain, compressed]),
        _ => Err(format!("line {n} of the seed list is no bytes of text")),
    }
}

/// The five `bytes` lines, each with its line number: `<group> <share> <bytes> <large>`, and `total 1 <bytes>`.
fn bytes(lines: &[(usize, &str)]) -> Result<Bytes, String> {
    let read = |name: &str| -> Result<(usize, u64, u64, u64), String> {
        let mut named = lines
            .iter()
            .filter(|(_, l)| l.split_whitespace().next() == Some(name));
        let (Some((n, line)), None) = (named.next(), named.next()) else {
            return Err(format!(
                "the header has no single \"# bytes: {name} …\" line"
            ));
        };
        let mut words = line.split_whitespace().skip(1);
        let is_group = name != "total";
        let share = words.next().and_then(decimal).filter(|s| *s <= PPM);
        let bytes: Option<u64> = words.next().and_then(|b| b.parse().ok());
        let large: Option<u64> = match words.next() {
            None if !is_group => Some(0),
            large => large.filter(|_| is_group).and_then(|b| b.parse().ok()),
        };
        match (share, bytes, large, words.next()) {
            (Some(share), Some(bytes), Some(large), None) if large <= bytes => {
                Ok((*n, share, bytes, large))
            }
            _ => Err(format!(
                "line {n}: write \"# bytes: {name} <share> <bytes>{}\", the share at most 1",
                if is_group { " <large>" } else { "" }
            )),
        }
    };
    let (mut share, mut events, mut large) = ([0; 4], [0; 4], [0; 4]);
    for (i, group) in Group::ALL.into_iter().enumerate() {
        (_, share[i], events[i], large[i]) = read(group.name())?;
    }
    let (n, _, total, _) = read("total")?;
    // The shares are written with three decimals each, so their sum can miss 1 by a little.
    let sum: u64 = share.iter().sum();
    if !(PPM - PPM / 100..=PPM + PPM / 100).contains(&sum) {
        return Err("the shares of the four \"# bytes:\" groups do not add up to 1".into());
    }
    let bytes = Bytes {
        share,
        events,
        large,
        total,
    };
    if bytes.of_events() > total {
        return Err(format!(
            "line {n}: the total is below the bytes of its four groups"
        ));
    }
    Ok(bytes)
}

impl Bytes {
    /// The bytes of the `events` rows per stored event.
    pub(crate) fn of_events(&self) -> u64 {
        let groups = self.share.iter().zip(self.events);
        groups.map(|(share, bytes)| mul_ppm(bytes, *share)).sum()
    }
}

/// The header and the URL lines; a line that is neither a comment nor a URL with its two numbers is an error.
pub(crate) fn parse(text: &str) -> Result<Seeds, String> {
    let mut date = None;
    let mut network_rate = None;
    let mut relays_per_event = None;
    let mut nip77_share = Err("the seed list has no NIP-77 share".to_owned());
    let mut text_bytes = Err("the seed list has no bytes of text".to_owned());
    let mut text_all = Err("the seed list has no bytes of the text of every kind".to_owned());
    let mut bytes_lines = Vec::new();
    let mut lines = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let n = i + 1;
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            // Header lines come before the first URL line; a later comment is free text.
            if lines.is_empty()
                && let Some((key, value)) = comment.trim().split_once(": ")
            {
                let value = value.trim();
                match key {
                    "date" => date = Some(value.to_owned()),
                    "network_rate" => {
                        network_rate = Some(value.parse::<u64>().map_err(|_| {
                            format!("line {n}: network_rate \"{value}\" is not a whole number")
                        })?);
                    }
                    "relays_per_event" => {
                        relays_per_event = Some(decimal(value).ok_or_else(|| {
                            format!("line {n}: relays_per_event \"{value}\" is not a number")
                        })?);
                    }
                    "nip77_share" => nip77_share = range(n, value),
                    "bytes" => bytes_lines.push((n, value)),
                    "text" => text_bytes = content(n, value),
                    "text_all" => text_all = content(n, value),
                    _ => {}
                }
            }
            continue;
        }
        let (address, numbers) = line.split_once('#').ok_or_else(|| {
            format!("line {n}: no \"# <share> <relays per event>\" after the URL")
        })?;
        let canonical = url::canonical(address.trim())
            .map_err(|e| format!("line {n}: the URL rules refuse it: {e}"))?;
        let mut parts = numbers.split_whitespace().map(decimal);
        let (Some(Some(share)), Some(Some(mean)), None) =
            (parts.next(), parts.next(), parts.next())
        else {
            return Err(format!(
                "line {n}: write \"# <share> <relays per event>\" after the URL, such as \"# 0.648 1.56\""
            ));
        };
        if share > PPM || lines.last().is_some_and(|l: &Line| share < l.share) {
            return Err(format!(
                "line {n}: the share is cumulative: at most 1 and never below the line above"
            ));
        }
        let (above, copies_above) = lines
            .last()
            .map_or((0, 0), |l| (l.share, mul_ppm(l.share, l.relays_per_event)));
        let copies = mul_ppm(share, mean);
        lines.push(Line {
            url: canonical.as_str().to_owned(),
            network: canonical.network(),
            share,
            relays_per_event: mean,
            own: copies
                .saturating_sub(copies_above)
                .clamp(share - above, share)
                .max(1),
        });
    }
    let missing = |key: &str| format!("the header has no \"# {key}: …\" line");
    if lines.is_empty() {
        return Err("no relay URL line".into());
    }
    Ok(Seeds {
        index: index(&lines),
        date: Some(date.ok_or_else(|| missing("date"))?),
        network_rate: network_rate.ok_or_else(|| missing("network_rate"))?,
        relays_per_event: relays_per_event.ok_or_else(|| missing("relays_per_event"))?,
        nip77_share,
        bytes: bytes(&bytes_lines),
        text: text_bytes,
        text_all,
        lines,
        elsewhere: BTreeMap::new(),
    })
}

/// A decimal such as `0.648` or `9.69` in millionths; `None` for anything else or more than six decimals.
fn decimal(text: &str) -> Option<u64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || !digits(whole) || !digits(fraction) || fraction.len() > 6 {
        return None;
    }
    let whole: u64 = whole.parse().ok()?;
    let padded = format!("{fraction:0<6}");
    let fraction: u64 = padded.parse().ok()?;
    whole.checked_mul(PPM)?.checked_add(fraction)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// Property: `on` keeps the lines of the networks in their order with their own numbers, finds each by its new place
    /// and counts the others by network; a list with no other line stays as it is. Source of truth: the lines here.
    #[test]
    fn lines_on_networks() {
        let onion = format!("ws://{}.onion", "a".repeat(56));
        let text = format!(
            "# date: 2027-01-20\n# network_rate: 3000000\n# relays_per_event: 9.69\nwss://a.example.com  # 0.5 1\n\
             {onion}  # 0.6 1.1\nwss://b.example.com  # 0.7 1.2\n"
        );
        let seeds = parse(&text).unwrap();
        let on = seeds.on(&[Network::Clearnet]);
        let urls: Vec<_> = on.lines.iter().map(|l| (l.url.as_str(), l.share)).collect();
        assert_eq!(
            urls,
            [
                ("wss://a.example.com", 500_000),
                ("wss://b.example.com", 700_000)
            ]
        );
        assert_eq!(on.line_of("wss://b.example.com"), Some(2));
        assert_eq!(on.line_of(&onion), None);
        assert_eq!(on.elsewhere, BTreeMap::from([(Network::Tor, 1)]));
        let all = seeds.on(&[Network::Clearnet, Network::Tor]);
        assert!(matches!(all, Cow::Borrowed(_)));
        assert_eq!(all.lines.len(), 3);
        assert_eq!(seeds.on(&[Network::I2p]).lines, []);
    }

    /// Property: the header form of docs/spec/census.md#seeds reads into its numbers, and the rate of the first N
    /// lines is the network rate × the share of line N. Source of truth: the header example of census.md#seeds, and by
    /// hand 0.648 of 3.0 M = 1.944 M.
    #[test]
    fn header_and_lines() {
        let text = "# date: 2027-01-20\n# staging: /data/staging · bigbrotr 0.3.0\n# network_rate: 3000000\n\
                    # relays_per_event: 9.69\n# bytes: total 1 478\nwss://a.example.com  # 0.178 1\n\
                    wss://B.example.com/  # 0.648 1.56\n";
        let seeds = parse(text).unwrap();
        assert_eq!(seeds.date.as_deref(), Some("2027-01-20"));
        assert_eq!(seeds.network_rate, 3_000_000);
        assert_eq!(seeds.relays_per_event, 9_690_000);
        assert_eq!(seeds.rate(2), 1_944_000);
        assert_eq!(seeds.rate(3), 0);
        assert_eq!(seeds.line_of("wss://b.example.com"), Some(2));
        assert_eq!(seeds.lines[1].relays_per_event, 1_560_000);

        // Only the disk estimates need the bytes, so a header without all of them still reads.
        assert!(seeds.bytes.unwrap_err().contains("encrypted"));
        let with = |total: &str| {
            let lines = "# bytes: encrypted 0.098 169 0\n# bytes: app 0.026 600 480\n# bytes: social 0.764 245 0\n\
                         # bytes: other 0.112 559 559\n";
            let text = text.replace("# bytes: total 1 478\n", &format!("{lines}{total}"));
            parse(&text).unwrap().bytes
        };
        let bytes = with("# bytes: total 1 481\n").unwrap();
        assert_eq!(bytes.share, [98_000, 26_000, 764_000, 112_000]);
        assert_eq!(bytes.events, [169, 600, 245, 559]);
        assert_eq!(bytes.large, [0, 480, 0, 559]);
        assert_eq!(bytes.total, 481);
        for wrong in ["169", "169 170", "169 x", "169 0 0"] {
            let text = text.replace(
                "# bytes: total 1 478\n",
                &format!("# bytes: encrypted 0.098 {wrong}\n"),
            );
            let e = parse(&text).unwrap().bytes.unwrap_err();
            assert!(
                e.contains("line 5") && e.contains("<large>"),
                "{wrong}: {e}"
            );
        }
        for (total, why) in [
            ("# bytes: total 1 x\n", "line 9"),
            ("# bytes: total 1.1 481\n", "line 9"),
            ("# bytes: total 1 481 9\n", "line 9"),
            ("# bytes: total 1 200\n", "below the bytes"),
            ("# bytes: total 1 481\n# bytes: total 1 481\n", "no single"),
        ] {
            let e = with(total).unwrap_err();
            assert!(e.contains(why), "{total}: {e}");
        }

        // The share of a relay alone from numbers with too few decimals: the difference is below 0, below the events that
        // are new with its line, or above those of the first lines.
        for (above, line, own) in [
            ("0.9 2.00", "0.9 1.99", 1),
            ("0.5 1.01", "0.51 1", 10_000),
            ("0.001 1", "0.002 2", 2_000),
        ] {
            let text = format!(
                "# date: d\n# network_rate: 1\n# relays_per_event: 1\nwss://a.example.com # {above}\n\
                 wss://b.example.com # {line}\n"
            );
            assert_eq!(parse(&text).unwrap().lines[1].own, own, "{above}, {line}");
        }

        // A share that falls, a line without its numbers, a header without the rate.
        assert!(parse("# date: d\n# network_rate: 1\n# relays_per_event: 1\nwss://a.example.com # 0.5 1\nwss://b.example.com # 0.4 1\n").is_err());
        assert!(
            parse("# date: d\n# network_rate: 1\n# relays_per_event: 1\nwss://a.example.com\n")
                .is_err()
        );
        assert!(parse("# date: d\n# relays_per_event: 1\nwss://a.example.com # 0.5 1\n").is_err());
        assert_eq!(decimal("0.0000001"), None);
        assert_eq!(decimal(".5"), None);
    }
}
