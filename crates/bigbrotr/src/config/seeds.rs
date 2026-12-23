//! The seed list (docs/spec/census.md#seeds): its header gives the network rate and the relays per event, each URL
//! line the cumulative event share and the mean relays per event of the first N lines. Every rate that `config check`
//! uses comes from here, never from a constant of the code (docs/spec/config.md#shares, "Events per day").

use std::collections::HashMap;

use bigbrotr_core::url;

/// The list this binary ships: `config/seeds.txt` of the build, copied by `build.rs`; empty when the build had none.
const SHIPPED: &str = include_str!(concat!(env!("OUT_DIR"), "/seeds.txt"));

/// Names a seed list file in place of the shipped one: the tests give a fixture header, so their numbers do not move
/// with each refresh of the shipped list.
pub(crate) const ENV: &str = "BIGBROTR_SEEDS";

/// Shares and means are written with at most this many decimals: parts per million.
const PPM: u64 = 1_000_000;

#[derive(Clone, Debug)]
pub(crate) struct Seeds {
    /// `# date:` of the header.
    pub(crate) date: String,
    /// `# network_rate:`: distinct events a day.
    pub(crate) network_rate: u64,
    /// `# relays_per_event:` over the whole staging registry, in millionths.
    pub(crate) relays_per_event: u64,
    pub(crate) lines: Vec<Line>,
    /// The 1-based line of each URL: a list of thousands of relays is matched against the seed list at once.
    index: HashMap<String, usize>,
}

/// One URL line: the numbers are those of the first N lines, N being its line number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    /// The canonical form (docs/spec/census.md#url-rules), as a listed relay compares to it.
    pub(crate) url: String,
    /// The cumulative share of distinct events, in millionths.
    pub(crate) share: u64,
    /// The mean relays per event, in millionths.
    pub(crate) relays_per_event: u64,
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

    /// The events a day of the first `n` lines: the network rate × the share of line `n`.
    pub(crate) fn rate(&self, n: usize) -> u64 {
        match n.checked_sub(1).and_then(|i| self.lines.get(i)) {
            Some(line) => mul_ppm(self.network_rate, line.share),
            None => 0,
        }
    }

    /// The rate of the first line, the relay with the most events: the upper bound of one relay outside the list.
    pub(crate) fn first_rate(&self) -> u64 {
        self.rate(1)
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

/// `value × ppm ÷ 10^6`, in u128 so no product overflows.
pub(crate) fn mul_ppm(value: u64, ppm: u64) -> u64 {
    u64::try_from(u128::from(value) * u128::from(ppm) / u128::from(PPM)).unwrap_or(u64::MAX)
}

/// The header and the URL lines; a line that is neither a comment nor a URL with its two numbers is an error.
pub(crate) fn parse(text: &str) -> Result<Seeds, String> {
    let mut date = None;
    let mut network_rate = None;
    let mut relays_per_event = None;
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
        lines.push(Line {
            url: canonical.as_str().to_owned(),
            share,
            relays_per_event: mean,
        });
    }
    let missing = |key: &str| format!("the header has no \"# {key}: …\" line");
    if lines.is_empty() {
        return Err("no relay URL line".into());
    }
    let mut index = HashMap::new();
    for (i, l) in lines.iter().enumerate() {
        index.entry(l.url.clone()).or_insert(i + 1);
    }
    Ok(Seeds {
        index,
        date: date.ok_or_else(|| missing("date"))?,
        network_rate: network_rate.ok_or_else(|| missing("network_rate"))?,
        relays_per_event: relays_per_event.ok_or_else(|| missing("relays_per_event"))?,
        lines,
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

    /// Property: the header form of docs/spec/census.md#seeds reads into its numbers, and the rate of the first N
    /// lines is the network rate × the share of line N. Source of truth: the header example of census.md#seeds and
    /// the shares of config.md#shares (0.648 of 3.0 M = 1.944 M; the first line 0.178 = 534,000).
    #[test]
    fn header_and_lines() {
        let text = "# date: 2027-01-20\n# staging: /work/staging · bigbrotr 0.3.0\n# network_rate: 3000000\n\
                    # relays_per_event: 9.69\n# bytes: total 1 478\nwss://a.example.com  # 0.178 1\n\
                    wss://B.example.com/  # 0.648 1.56\n";
        let seeds = parse(text).unwrap();
        assert_eq!(seeds.date, "2027-01-20");
        assert_eq!(seeds.network_rate, 3_000_000);
        assert_eq!(seeds.relays_per_event, 9_690_000);
        assert_eq!(seeds.first_rate(), 534_000);
        assert_eq!(seeds.rate(2), 1_944_000);
        assert_eq!(seeds.rate(3), 0);
        assert_eq!(seeds.line_of("wss://b.example.com"), Some(2));
        assert_eq!(seeds.lines[1].relays_per_event, 1_560_000);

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
