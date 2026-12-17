//! `cdn`: `config/cdn-ranges.txt` from the address lists that CDN providers publish (docs/spec/census.md#pace,
//! docs/spec/census.md#seeds, "Refresh"): `# date: YYYY-MM-DD`, then `<CIDR> <provider> <source URL>` per range.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::Command;

use crate::file;

/// The published lists, Cloudflare first: one range per line, IPv4 and IPv6 apart.
const SOURCES: [(&str, &str); 2] = [
    ("cloudflare", "https://www.cloudflare.com/ips-v4"),
    ("cloudflare", "https://www.cloudflare.com/ips-v6"),
];
/// The largest list taken. The Cloudflare lists are under 1 KB.
const MAX_BYTES: &str = "1048576";
/// The widest range taken: a list that names a wider one is not a list of CDN ranges.
const MIN_PREFIX_V4: u8 = 8;
const MIN_PREFIX_V6: u8 = 16;

#[derive(clap::Args)]
pub struct Args {
    /// The file to write
    #[arg(long, required_unless_present = "self_test")]
    out: Option<PathBuf>,
    /// Run the offline self-test on saved provider lists
    #[arg(long)]
    self_test: bool,
}

pub fn run(args: Args) -> Result<String, String> {
    if args.self_test {
        return self_test();
    }
    let out = args.out.ok_or("--out is needed")?;
    let mut lists = Vec::new();
    for (provider, url) in SOURCES {
        lists.push((provider, url, fetch(url)?));
    }
    write(&out, &lists, file::now_s())
}

/// One HTTPS GET with curl: no redirect, at most MAX_BYTES, an HTTP error status fails.
fn fetch(url: &str) -> Result<String, String> {
    let out = Command::new("curl")
        .args([
            "-sS",
            "--fail",
            "--proto",
            "=https",
            "--max-redirs",
            "0",
            "--max-time",
            "30",
        ])
        .args([
            "--max-filesize",
            MAX_BYTES,
            "--user-agent",
            "seeds-cdn",
            url,
        ])
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "fetch {url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|_| format!("fetch {url}: the list is not UTF-8"))
}

/// A range in its network form: the address with no host bit set, and the prefix length.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Range {
    net: IpAddr,
    len: u8,
}

/// The ranges of one list. The whole list is refused when one line is not a range: a list in a changed format, or
/// a page of HTML, is not read in part. Blank lines are skipped; a range named twice is one range.
fn parse(text: &str) -> Result<BTreeSet<Range>, String> {
    let mut ranges = BTreeSet::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let r = range(line).map_err(|e| format!("line {}: {e}", n + 1))?;
        ranges.insert(r);
    }
    if ranges.is_empty() {
        return Err("no range".to_owned());
    }
    Ok(ranges)
}

fn range(line: &str) -> Result<Range, &'static str> {
    let (addr, len) = line.split_once('/').ok_or("not a CIDR range")?;
    let net: IpAddr = addr.parse().map_err(|_| "not an address")?;
    let len: u8 = len.parse().map_err(|_| "not a prefix length")?;
    let (bits, min) = match net {
        IpAddr::V4(_) => (32u8, MIN_PREFIX_V4),
        IpAddr::V6(_) => (128u8, MIN_PREFIX_V6),
    };
    if len > bits {
        return Err("prefix length too long");
    }
    if len < min {
        return Err("a range wider than a CDN publishes");
    }
    let (first, last) = match net {
        IpAddr::V4(a) => {
            let host = u32::MAX.checked_shr(u32::from(len)).unwrap_or(0);
            if u32::from(a) & host != 0 {
                return Err("host bits set");
            }
            (net, IpAddr::V4((u32::from(a) | host).into()))
        }
        IpAddr::V6(a) => {
            let host = u128::MAX.checked_shr(u32::from(len)).unwrap_or(0);
            if u128::from(a) & host != 0 {
                return Err("host bits set");
            }
            (net, IpAddr::V6((u128::from(a) | host).into()))
        }
    };
    // The exemption is for public addresses: a range that starts or ends in a block of the address table of the
    // dial guard (private, loopback, reserved) is not one.
    if bigbrotr_core::url::blocked(first).is_some() || bigbrotr_core::url::blocked(last).is_some() {
        return Err("a private or reserved range");
    }
    Ok(Range { net, len })
}

fn write(
    out: &std::path::Path,
    lists: &[(&str, &str, String)],
    now: u64,
) -> Result<String, String> {
    let mut text = format!("# date: {}\n", file::date(now));
    let mut n = 0;
    for (provider, url, body) in lists {
        for r in parse(body).map_err(|e| format!("{url}: {e}"))? {
            text.push_str(&format!("{}/{} {provider} {url}\n", r.net, r.len));
            n += 1;
        }
    }
    file::replace_text(out, &text)?;
    Ok(format!("cdn: {n} ranges written to {}", out.display()))
}

/// The offline self-test: saved lists of the form that Cloudflare publishes give one range per line with its
/// source; a hostile list (HTML, a range with host bits, a private range, a /0, an empty body) writes nothing and
/// leaves the old file whole.
fn self_test() -> Result<String, String> {
    let dir = file::scratch("cdn")?;
    let out = dir.join("cdn-ranges.txt");
    let v4 = "173.245.48.0/20\n103.21.244.0/22\n\n103.21.244.0/22\n104.16.0.0/13\n";
    let v6 = "2400:cb00::/32\r\n2606:4700::/32\r\n";
    let lists = [
        ("cloudflare", SOURCES[0].1, v4.to_owned()),
        ("cloudflare", SOURCES[1].1, v6.to_owned()),
    ];
    write(&out, &lists, 1_800_000_000)?;
    let want = "# date: 2027-01-15\n\
                103.21.244.0/22 cloudflare https://www.cloudflare.com/ips-v4\n\
                104.16.0.0/13 cloudflare https://www.cloudflare.com/ips-v4\n\
                173.245.48.0/20 cloudflare https://www.cloudflare.com/ips-v4\n\
                2400:cb00::/32 cloudflare https://www.cloudflare.com/ips-v6\n\
                2606:4700::/32 cloudflare https://www.cloudflare.com/ips-v6\n";
    let got = std::fs::read_to_string(&out).map_err(|e| e.to_string())?;
    if got != want {
        return Err(format!("cdn self-test: the file is\n{got}want\n{want}"));
    }
    let hostile = [
        ("<html><body>moved</body></html>", "not an address"),
        ("moved permanently", "not a CIDR range"),
        ("173.245.48.1/20", "host bits set"),
        ("10.0.0.0/8", "a private or reserved range"),
        ("2001:db8::/32", "a private or reserved range"),
        ("0.0.0.0/0", "a range wider than a CDN publishes"),
        ("173.245.48.0/33", "prefix length too long"),
        ("173.245.48.0/x", "not a prefix length"),
        ("", "no range"),
    ];
    for (body, why) in hostile {
        let lists = [(
            "cloudflare",
            SOURCES[0].1,
            format!("104.16.0.0/13\n{body}\n"),
        )];
        let lists = if body.is_empty() {
            [("cloudflare", SOURCES[0].1, String::new())]
        } else {
            lists
        };
        match write(&out, &lists, 1_800_000_000) {
            Err(e) if e.contains(why) => {}
            other => {
                return Err(format!(
                    "cdn self-test: {body:?} gave {other:?}, want {why}"
                ));
            }
        }
        if std::fs::read_to_string(&out).map_err(|e| e.to_string())? != want {
            return Err(format!("cdn self-test: {body:?} changed the old file"));
        }
    }
    std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok("cdn self-test ok: 5 ranges of 2 saved lists, 9 hostile lists refused".to_owned())
}
