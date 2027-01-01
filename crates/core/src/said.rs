//! The words of a relay, as they are kept.

use core::net::IpAddr;

use crate::url::secret;

/// The characters kept of one text.
pub const MOST: usize = 200;

const URL_MARK: &str = "<url>";
const ADDRESS_MARK: &str = "<address>";
const KEY_MARK: &str = "<key>";
/// The letters of the longest address, an IPv4 one in the form of IPv6.
const LONGEST: usize = 45;

/// `text` with each URL replaced by `URL_MARK`, each IP address, of an IPv4 one with its port, by `ADDRESS_MARK`, and what
/// looks like a secret (R11, the rule for the path of a relay URL) by `KEY_MARK`, or by `URL_MARK` when it is in a path, cut to
/// `MOST` characters. A word is a run of characters between white space; the punctuation around a word stays.
pub fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    // A bound on the work: each word of the output holds at least one character.
    for c in text.chars().take(MOST * 64) {
        if c.is_whitespace() {
            out.push_str(&mark(&word));
            word.clear();
            out.push(c);
        } else {
            word.push(c);
        }
        if out.chars().count() >= MOST {
            break;
        }
    }
    out.push_str(&mark(&word));
    let Some((at, next)) = out.char_indices().nth(MOST) else {
        return out;
    };
    out.truncate(at);
    if !is_between(next) {
        // The first part of a word can look like a secret where the whole did not.
        out.truncate(out.trim_end_matches(|c| !is_between(c)).len());
    }
    out
}

/// What is in no secret and in no address.
fn is_between(c: char) -> bool {
    !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// One word with its URL, its secret or its addresses replaced, the punctuation around it kept.
fn mark(word: &str) -> String {
    const AROUND: &[char] = &['(', ')', '<', '>', '"', '\'', ',', ';', '.', '!', '?', '`'];
    let core = word.trim_matches(AROUND);
    let is_secret = || {
        core.split(|c| is_between(c) || matches!(c, '.' | ':'))
            .any(secret)
    };
    let mark = if core.contains("://") {
        URL_MARK
    } else if is_secret() {
        if core.contains('/') {
            URL_MARK
        } else {
            KEY_MARK
        }
    } else {
        return without_addresses(word);
    };
    let at = word.find(core).unwrap_or(0);
    format!("{}{mark}{}", &word[..at], &word[at + core.len()..])
}

/// What comes after the port that `after` begins with, if any.
fn without_port(after: &str) -> &str {
    let port = after.strip_prefix(':');
    let rest = port.map(|p| p.trim_start_matches(|c: char| c.is_ascii_digit()));
    rest.filter(|rest| rest.len() + 1 < after.len())
        .unwrap_or(after)
}

/// `text` with each IP address, IPv4 and IPv6, replaced by `ADDRESS_MARK`. The port of an IPv4 address goes with it.
pub fn without_addresses(text: &str) -> String {
    parted(text).0
}

/// The IP addresses in `text`: none in what `without_addresses` gives.
pub fn addresses(text: &str) -> Vec<IpAddr> {
    parted(text).1
}

/// `text` without its addresses, and these. What is joined to one does not hide it: `node1.2.3.4`, `node2001:db8::7`,
/// `2001:db8:1:2:3:4:5:6:443`. In another form, as `1-2-3-4`, it is not found.
fn parted(text: &str) -> (String, Vec<IpAddr>) {
    let (mut out, mut found) = (String::with_capacity(text.len()), Vec::new());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some((length, ip)) = address_at(rest) {
            out.push_str(ADDRESS_MARK);
            found.push(ip.to_canonical());
            let after = &rest[length..];
            rest = if ip.is_ipv4() {
                without_port(after)
            } else {
                after
            };
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    (out, found)
}

/// The longest address with which `text` begins, and its length. One of IPv6 has a digit, as each of the public internet
/// begins with 2 or 3; the `d::` of `std::net` is none.
fn address_at(text: &str) -> Option<(usize, IpAddr)> {
    let is_of = |c: &u8| c.is_ascii_hexdigit() || matches!(c, b'.' | b':');
    let length = text.bytes().take(LONGEST).take_while(|c| is_of(c)).count();
    let run = text.get(..length)?;
    // The first number of an address has four digits at most: a key in hex costs nothing here.
    run.get(..length.min(5))?.find(['.', ':'])?;
    (2..=length).rev().find_map(|end| {
        let ip: IpAddr = run[..end].parse().ok()?;
        let has_digit = run[..end].contains(|c: char| c.is_ascii_digit());
        has_digit.then_some((end, ip))
    })
}
