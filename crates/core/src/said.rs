//! The words of a relay, as they are kept.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The characters kept of one text.
pub const MOST: usize = 200;

const URL_MARK: &str = "<url>";
const ADDRESS_MARK: &str = "<address>";

/// `text` with each URL replaced by `URL_MARK` and each IP address (with or without a port) by `ADDRESS_MARK`, cut to
/// `MOST` characters. A word is a run of characters between white space; the punctuation around a word
/// stays.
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
    out.chars().take(MOST).collect()
}

/// One word with its URL or address replaced, the punctuation around it kept.
fn mark(word: &str) -> String {
    const AROUND: &[char] = &[
        // Not `[` and `]`: they belong to an IPv6 address with a port.
        '(', ')', '<', '>', '"', '\'', ',', ';', '.', '!', '?', '`',
    ];
    let core = word.trim_matches(AROUND);
    if core.is_empty() {
        return word.to_owned();
    }
    let at = word.find(core).unwrap_or(0);
    let (head, tail) = (&word[..at], &word[at + core.len()..]);
    let replaced = if core.contains("://") {
        URL_MARK
    } else if is_address(core) {
        ADDRESS_MARK
    } else {
        return word.to_owned();
    };
    format!("{head}{replaced}{tail}")
}

/// An IPv4 or IPv6 address, with or without a port or brackets (the `[` of a word may be trimmed as punctuation),
/// also after `name=`.
fn is_address(s: &str) -> bool {
    let s = s.rsplit('=').next().unwrap_or(s).trim_start_matches('[');
    if let Some((ip, port)) = s.split_once("]:") {
        return port.parse::<u16>().is_ok() && ip.parse::<Ipv6Addr>().is_ok();
    }
    let s = s.trim_end_matches(']');
    s.parse::<IpAddr>().is_ok()
        || s.rsplit_once(':')
            .is_some_and(|(ip, port)| port.parse::<u16>().is_ok() && ip.parse::<Ipv4Addr>().is_ok())
}
