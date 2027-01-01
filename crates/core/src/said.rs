//! The words of a relay, as they are kept.

use core::net::{Ipv4Addr, Ipv6Addr};

use crate::url::secret;

/// The characters kept of one text.
pub const MOST: usize = 200;

const URL_MARK: &str = "<url>";
const ADDRESS_MARK: &str = "<address>";
const KEY_MARK: &str = "<key>";

/// `text` with each URL replaced by `URL_MARK`, each IP address, of an IPv4 one with its port, by `ADDRESS_MARK`, and what looks like a secret (R11, the rule
/// for the path of a relay URL) by `KEY_MARK`, or by `URL_MARK` when it is in a path, cut to `MOST` characters. A word is a
/// run of characters between white space; the punctuation around a word stays.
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
        // The first part of a word can be an address where the whole was none.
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
        let v4 = without(
            word,
            |c| c.is_ascii_digit() || c == '.',
            |s| s.parse::<Ipv4Addr>().is_ok(),
        );
        return without(
            &v4,
            |c| c.is_ascii_hexdigit() || matches!(c, '.' | ':'),
            is_v6,
        );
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

/// Each address of the public internet has a digit, as it begins with 2 or 3; the `d::` of `std::net` is none.
fn is_v6(s: &str) -> bool {
    s.contains(|c: char| c.is_ascii_digit()) && s.parse::<Ipv6Addr>().is_ok()
}

/// `word` with `ADDRESS_MARK` for each run of the characters `of` that is an address, whatever points and colons are around
/// it.
fn without(word: &str, of: fn(char) -> bool, is_address: fn(&str) -> bool) -> String {
    let mut out = String::new();
    let mut rest = word;
    while let Some(from) = rest.find(of) {
        let (before, run) = rest.split_at(from);
        let (run, after) = run.split_at(run.find(|c| !of(c)).unwrap_or(run.len()));
        out.push_str(before);
        let first = run.find(|c| !matches!(c, '.' | ':')).unwrap_or(run.len());
        let last = run.trim_end_matches(['.', ':']).len().max(first);
        // An address begins and ends with two colons at most.
        let starts = first.saturating_sub(2)..=first;
        let found = starts
            .flat_map(|a| {
                (last..=(last + 2).min(run.len()))
                    .rev()
                    .map(move |b| (a, b))
            })
            .find(|(a, b)| is_address(&run[*a..*b]));
        match found {
            Some((a, b)) => {
                out.push_str(&run[..a]);
                out.push_str(ADDRESS_MARK);
                out.push_str(&run[b..]);
                rest = without_port(after);
            }
            None => {
                out.push_str(run);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}
