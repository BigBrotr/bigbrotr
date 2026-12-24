//! The tokens file (docs/spec/api.md#access): one token a line, `name secret rows-per-minute scope`, and at its
//! end the key of its holder, which a connection of the archive relay can prove in place of the secret. A line that starts with `#` and an empty line say nothing. No error holds a byte of the file: a line holds a secret.

use std::fmt;

use bigbrotr_core::PubKey;
use bigbrotr_core::nip19::{self, Input};

/// Every secret starts with it, so that a secret scanner finds one that reached a repository or a log.
pub const PREFIX: &str = "bbt_";
/// The name of the token that `init` writes.
pub const OPS: &str = "ops";
/// The most characters of a name: it stands in the log and in the cookie of a session (start value).
const NAME_MAX: usize = 64;

#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    pub name: String,
    secret: String,
    /// `None`: `unlimited`.
    pub rows_per_minute: Option<u64>,
    pub scope: Scope,
    /// The key that opens the archive relay as this token (NIP-42).
    pub key: Option<PubKey>,
}

impl Token {
    /// For the login link and the check of a request, never for a log.
    pub fn secret(&self) -> &str {
        &self.secret
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Token({}, {:?})", self.name, self.scope)
    }
}

/// What a token opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The public resources.
    Read,
    /// Everything.
    Ops,
}

impl Scope {
    /// As the file writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Ops => "ops",
        }
    }
}

/// The quota of a token without a limit, as the file writes it.
pub const UNLIMITED: &str = "unlimited";
/// What a quota in the file is.
pub const QUOTA_FORM: &str = "rows per minute is \"unlimited\" or a number with M or G, as 200M";

/// The first line that does not parse, counted from 1, and its rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadLine {
    pub line: usize,
    pub why: &'static str,
}

/// The line of a new token named `name` with the random bytes `random` and the quota `rows`.
pub fn line(name: &str, random: &[u8], rows: &str, scope: Scope) -> String {
    let hex: String = random.iter().map(|b| format!("{b:02x}")).collect();
    format!("{name} {PREFIX}{hex} {rows} {}\n", scope.as_str())
}

/// A quota as the file writes it: `unlimited`, `200M`, `2G`.
pub fn quota(rows_per_minute: Option<u64>) -> String {
    match rows_per_minute {
        None => UNLIMITED.to_owned(),
        Some(rows) if rows.is_multiple_of(1_000_000_000) => format!("{}G", rows / 1_000_000_000),
        Some(rows) => format!("{}M", rows / 1_000_000),
    }
}

/// The tokens of the file, in its order; none for a file with no token.
pub fn parse(text: &str) -> Result<Vec<Token>, BadLine> {
    let mut tokens: Vec<Token> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.first().is_none_or(|f| f.starts_with('#')) {
            continue;
        }
        let bad = |why| BadLine { line: i + 1, why };
        let token = token(&fields).map_err(bad)?;
        if tokens.iter().any(|t| t.name == token.name) {
            return Err(bad("the name stands on an earlier line"));
        }
        // A secret names one token, so it has one scope and one quota.
        if tokens.iter().any(|t| t.secret == token.secret) {
            return Err(bad("the secret stands on an earlier line"));
        }
        if token.key.is_some() && tokens.iter().any(|t| t.key == token.key) {
            return Err(bad("the npub stands on an earlier line"));
        }
        tokens.push(token);
    }
    Ok(tokens)
}

fn token(fields: &[&str]) -> Result<Token, &'static str> {
    let (name, secret, quota, scope, key) = match fields {
        [name, secret, quota, scope] => (name, secret, quota, scope, None),
        [name, secret, quota, scope, key] => (name, secret, quota, scope, Some(key)),
        _ => {
            return Err(
                "a line has four fields, name, secret, rows per minute, scope, or an npub after them",
            );
        }
    };
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    if name.len() > NAME_MAX || !name.bytes().all(|b| word(b) || b == b'.') {
        return Err("a name is at most 64 letters, digits, \"-\", \"_\" and \".\"");
    }
    // A secret stands in a header and in the login link.
    let rest = secret.strip_prefix(PREFIX);
    if !rest.is_some_and(|r| !r.is_empty() && r.bytes().all(word)) {
        return Err("a secret is \"bbt_\" and then letters, digits, \"-\" or \"_\"");
    }
    let scope = match *scope {
        "read" => Scope::Read,
        "ops" => Scope::Ops,
        _ => return Err("a scope is \"read\" or \"ops\""),
    };
    let key = match key.map(|key| nip19::decode(key)) {
        None => None,
        Some(Ok(Input::Author(key))) => Some(key),
        Some(_) => return Err("the fifth field is an npub"),
    };
    Ok(Token {
        name: (*name).to_owned(),
        secret: (*secret).to_owned(),
        rows_per_minute: quota_of(quota)?,
        scope,
        key,
    })
}

/// `unlimited`, or a whole number of millions or milliards of rows (`200M`, `2G`).
fn quota_of(text: &str) -> Result<Option<u64>, &'static str> {
    if text == UNLIMITED {
        return Ok(None);
    }
    let number = |digits: &str, unit: u64| {
        let digits = Some(digits).filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
        digits.parse::<u64>().ok()?.checked_mul(unit)
    };
    match (text.strip_suffix('M'), text.strip_suffix('G')) {
        (Some(n), _) => number(n, 1_000_000),
        (_, Some(n)) => number(n, 1_000_000_000),
        _ => None,
    }
    .filter(|rows| *rows > 0)
    .map(Some)
    .ok_or(QUOTA_FORM)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the example file of the specification gives its three tokens, and the line that `init` writes is one.
    // Source of truth: the example of docs/spec/api.md#access, with its shortened secrets written out, and its line of
    // a token made by hand.
    #[test]
    fn example_file() {
        let secret = |start: &str| format!("bbt_{start}{}", "0".repeat(48 - start.len()));
        let (a, b, c) = (secret("9f2c4d0e"), secret("41bd77a2"), secret("c0ffee19"));
        let text = format!(
            "# name    secret     rows per minute    scope\n\nops       {a}   unlimited          ops\n\
             laptop    {b}   2G                 ops\nagent     {c}   200M               read\n"
        );
        let tokens = parse(&text).unwrap();
        let got: Vec<_> = tokens
            .iter()
            .map(|t| (t.name.as_str(), t.secret(), t.rows_per_minute, t.scope))
            .collect();
        assert_eq!(
            got,
            [
                (OPS, a.as_str(), None, Scope::Ops),
                ("laptop", b.as_str(), Some(2_000_000_000), Scope::Ops),
                ("agent", c.as_str(), Some(200_000_000), Scope::Read),
            ]
        );
        for quota in ["unlimited", "2G", "200M", "1500M"] {
            let rows = parse(&line("a", &[1], quota, Scope::Read)).unwrap()[0].rows_per_minute;
            assert_eq!(super::quota(rows), quota);
        }
        let written = line(OPS, &[0xab; 24], UNLIMITED, Scope::Ops);
        assert_eq!(
            written,
            format!("ops bbt_{} unlimited ops\n", "ab".repeat(24))
        );
        assert_eq!(parse(&written).unwrap().len(), 1);
        for empty in ["", "\n", "# ops bbt_0 unlimited ops\n"] {
            assert_eq!(parse(empty).unwrap(), [], "{empty:?}");
        }
    }

    /// The example of NIP-19, and its key.
    const NPUB: &str = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
    const KEY: &str = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";

    // Property: a line may end with the npub of its holder, and a line without one has no key. Source of truth: the
    // fifth field of docs/spec/api.md#access and the example of NIP-19.
    #[test]
    fn the_key_of_a_holder() {
        let text = format!("a bbt_1 1M read {NPUB}\nb bbt_2 1M read\n");
        let keys = parse(&text).unwrap().into_iter().map(|t| t.key);
        let keys: Vec<_> = keys.map(|key| key.map(|k| hex::encode(k.0))).collect();
        assert_eq!(keys, [Some(KEY.to_owned()), None]);
    }

    // Property: a line that breaks a rule is named by its number, and neither the error nor the debug form of a token
    // holds its secret. Source of truth: the four fields of docs/spec/api.md#access ("refuses to start if a line does
    // not parse") and "logged by name only" of docs/spec/security.md#secrets.
    #[test]
    fn bad_lines() {
        for (line, why) in [
            ("ops bbt_5ec4e7", "four fields"),
            ("ops bbt_5ec4e7 unlimited", "four fields"),
            ("ops bbt_5ec4e7 unlimited ops npub1x", "an npub"),
            (
                "ops bbt_5ec4e7 unlimited ops nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5",
                "an npub",
            ),
            (
                "ops bbt_5ec4e7 unlimited ops 7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e 1",
                "four fields",
            ),
            (
                "ops bbt_5ec4e7 unlimited ops npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg",
                "the npub stands on an earlier line",
            ),
            ("o/ps bbt_5ec4e7 unlimited ops", "a name"),
            ("ops 5ec4e7 unlimited ops", "a secret"),
            ("ops bbt_ unlimited ops", "a secret"),
            ("ops bbt_5ec4e7&x=1 unlimited ops", "a secret"),
            ("ops bbt_5ec4e7 200 ops", "rows per minute"),
            ("ops bbt_5ec4e7 0M ops", "rows per minute"),
            ("ops bbt_5ec4e7 +2G ops", "rows per minute"),
            ("ops bbt_5ec4e7 99999999999G ops", "rows per minute"),
            ("ops bbt_5ec4e7 unlimited admin", "a scope"),
            (
                "first bbt_5ec4e7 unlimited ops",
                "the name stands on an earlier line",
            ),
            (
                "ops bbt_1 unlimited ops",
                "the secret stands on an earlier line",
            ),
        ] {
            let text = format!("# tokens\nfirst bbt_1 unlimited read {NPUB}\n{line}\n");
            let bad = parse(&text).unwrap_err();
            assert_eq!(bad.line, 3, "{line}");
            assert!(bad.why.contains(why), "{line}: {}", bad.why);
            assert!(!format!("{bad:?}").contains("5ec4e7"), "{line}");
        }
        let long = format!("{} bbt_1 1M read", "n".repeat(65));
        assert_eq!(parse(&long).unwrap_err().line, 1);
        let tokens = parse("ops bbt_5ec4e7 unlimited ops").unwrap();
        assert!(!format!("{tokens:?}").contains("5ec4e7"));
    }
}
