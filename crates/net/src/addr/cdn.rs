//! The CDN ranges file `config/cdn-ranges.txt` (docs/spec/census.md#pace, docs/spec/census.md#seeds). Only `std`:
//! `build.rs` compiles this file too, so the build parses the file with the same code as the binary, and a bad file
//! fails the build in place of shipping no range.

use std::fmt;
use std::io;
use std::net::IpAddr;

/// The published address ranges of CDN providers, from the shipped file `config/cdn-ranges.txt`
/// (docs/spec/census.md#pace, docs/spec/census.md#seeds): an address inside one is exempt from the socket caps
/// (docs/spec/collect.md#limits). Empty by default: every address is capped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CdnRanges {
    pub(super) ranges: Vec<Range>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Range {
    net: IpAddr,
    len: u8,
    provider: String,
}

/// A line of a range file that is not a comment and not a range; `line` counts from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CdnError {
    pub line: usize,
    pub why: &'static str,
}

impl fmt::Display for CdnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.why)
    }
}

impl core::error::Error for CdnError {}

impl CdnRanges {
    /// The ranges of a file that `gates/seeds/` writes: lines that start with `#` and blank lines are skipped, and
    /// every other line is `<CIDR> <provider> <source URL>`. One bad line refuses the whole file, so a file in a
    /// changed form is never read in part.
    pub fn parse(text: &str) -> Result<Self, CdnError> {
        let ranges = text
            .lines()
            .enumerate()
            .filter(|(_, line)| {
                let line = line.trim();
                !line.is_empty() && !line.starts_with('#')
            })
            .map(|(n, line)| Range::parse(line).map_err(|why| CdnError { line: n + 1, why }))
            .collect::<Result<_, _>>()?;
        Ok(Self { ranges })
    }

    pub(super) fn provider(&self, ip: IpAddr) -> Option<&str> {
        self.ranges
            .iter()
            .find(|r| r.holds(ip))
            .map(|r| r.provider.as_str())
    }
}

impl Range {
    fn parse(line: &str) -> Result<Self, &'static str> {
        let mut fields = line.split_whitespace();
        let (Some(cidr), Some(provider)) = (fields.next(), fields.next()) else {
            return Err("no provider");
        };
        let Some(source) = fields.next() else {
            return Err("no source");
        };
        if fields.next().is_some() {
            return Err("more than three fields");
        }
        if !source.starts_with("https://") {
            return Err("the source is not an https URL");
        }
        let (net, len) = cidr.split_once('/').ok_or("not a CIDR range")?;
        let net: IpAddr = net.parse().map_err(|_| "not an address")?;
        let len: u8 = len.parse().map_err(|_| "not a prefix length")?;
        if len > bits(net) {
            return Err("prefix length too long");
        }
        if host_bits(net, len) != 0 {
            return Err("host bits set");
        }
        Ok(Self {
            net,
            len,
            provider: provider.to_owned(),
        })
    }

    fn holds(&self, ip: IpAddr) -> bool {
        match (self.net, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let shift = 32 - u32::from(self.len);
                u32::from(net).checked_shr(shift) == u32::from(ip).checked_shr(shift)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let shift = 128 - u32::from(self.len);
                u128::from(net).checked_shr(shift) == u128::from(ip).checked_shr(shift)
            }
            _ => false,
        }
    }
}

fn bits(ip: IpAddr) -> u8 {
    if ip.is_ipv4() { 32 } else { 128 }
}

/// The bits of `ip` after the first `len`.
fn host_bits(ip: IpAddr, len: u8) -> u128 {
    let (value, bits) = match ip {
        IpAddr::V4(a) => (u128::from(u32::from(a)), 32),
        IpAddr::V6(a) => (u128::from(a), 128),
    };
    let mask = u128::MAX
        .checked_shr(128 - bits + u32::from(len))
        .unwrap_or(0);
    value & mask
}

/// The text that the build ships, from the read of `config/cdn-ranges.txt`. No file is no range: the file comes with
/// the first refresh of `gates/seeds/` (#651). Every other read error, a text that is not UTF-8, or a bad line is an
/// error, so a bad file never ships as no range.
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "build.rs runs it; the binary reads the copy it writes"
    )
)]
pub(super) fn shipped_text(read: io::Result<Vec<u8>>) -> Result<String, String> {
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e.to_string()),
    };
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    CdnRanges::parse(&text).map_err(|e| e.to_string())?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "104.16.0.0/13 cloudflare https://www.cloudflare.com/ips-v4\n";

    /// Property: only a missing file ships as no range; a file that cannot be read, is not UTF-8 or has a bad line
    /// fails the build, and a good file ships as it is. Source of truth: the review of #1528, where a non-UTF-8 byte
    /// in the date comment of a file with one good line shipped zero ranges.
    #[test]
    fn bad_shipped_file_fails() {
        assert_eq!(
            shipped_text(Err(io::ErrorKind::NotFound.into())),
            Ok(String::new())
        );
        assert!(shipped_text(Err(io::ErrorKind::PermissionDenied.into())).is_err());
        let mut not_utf8 = b"# date: 2026-12-\xff\n".to_vec();
        not_utf8.extend_from_slice(GOOD.as_bytes());
        assert!(shipped_text(Ok(not_utf8)).is_err());
        let bad_line = format!("{GOOD}104.16.0.0/13 cloudflare\n");
        assert_eq!(
            shipped_text(Ok(bad_line.into_bytes())),
            Err("line 2: no source".to_owned())
        );
        assert_eq!(shipped_text(Ok(GOOD.into())), Ok(GOOD.to_owned()));
    }
}
