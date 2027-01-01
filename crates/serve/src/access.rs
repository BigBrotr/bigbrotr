//! Who asks (docs/spec/api.md#access): a token, the session cookie that a token opened, or nobody. The address of a
//! client is never read here: it decides nothing about access (docs/spec/security.md#public-mode).

use std::sync::{Arc, PoisonError, RwLock};

use axum::http::{HeaderMap, HeaderValue, header};
use bigbrotr_core::PubKey;

use crate::http::Problem;
use crate::tokens::{Scope, Token};

/// The cookie of a session: `name.expiry.mac`.
const COOKIE: &str = "bigbrotr_session";
/// The life of a session, in seconds (start value).
pub(crate) const SESSION_S: u64 = 12 * 3600;

/// The tokens in force and the MAC key of the cookies.
pub struct Access {
    tokens: RwLock<Arc<[Known]>>,
    cookie_key: [u8; 32],
}

/// A token, and the hash by which a request is compared with it.
struct Known {
    token: Token,
    print: blake3::Hash,
}

/// The token that a connection of the archive relay showed, or whose key it proved, to look it up again at each read.
/// No `Debug`: it stands for the secret.
#[derive(Clone)]
pub(crate) struct Ticket {
    print: blake3::Hash,
    /// The key that opened it, which the line must still name.
    key: Option<PubKey>,
}

/// The token of a request, without its secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Holder {
    pub(crate) name: String,
    pub(crate) scope: Scope,
    /// `None`: `unlimited`.
    pub(crate) rows_per_minute: Option<u64>,
}

impl Holder {
    fn of(token: &Token) -> Holder {
        Holder {
            name: token.name.clone(),
            scope: token.scope,
            rows_per_minute: token.rows_per_minute,
        }
    }
}

impl Access {
    /// `cookie_key` is the key of `serve_cookie_key` (docs/spec/security.md#secrets).
    pub fn new(tokens: Vec<Token>, cookie_key: [u8; 32]) -> Access {
        Access {
            tokens: RwLock::new(known(tokens)),
            cookie_key,
        }
    }

    /// Puts `tokens` in force for every request from now on: a token that is gone opens nothing, its sessions neither.
    pub fn replace(&self, tokens: Vec<Token>) {
        *self.tokens.write().unwrap_or_else(PoisonError::into_inner) = known(tokens);
    }

    /// The name and the scope of each token, never its secret.
    pub(crate) fn names(&self) -> Vec<(String, Scope)> {
        let known = self.known();
        let of = |one: &Known| (one.token.name.clone(), one.token.scope);
        known.iter().map(of).collect()
    }

    fn known(&self) -> Arc<[Known]> {
        Arc::clone(&self.tokens.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// The token of a request at `now_s` (Unix seconds), `None` for one that names none. A bearer token that opens
    /// nothing is refused, because its sender believes to be somebody; a cookie that ended is what a browser keeps, and
    /// counts as none. Another scheme than `Bearer` is for a proxy in front.
    pub(crate) fn holder(
        &self,
        headers: &HeaderMap,
        now_s: u64,
    ) -> Result<Option<Holder>, Problem> {
        let mut bearers = headers
            .get_all(header::AUTHORIZATION)
            .iter()
            .filter_map(bearer);
        match (bearers.next(), bearers.next()) {
            (Some(secret), None) => self
                .token(secret)
                .map(|token| Some(Holder::of(&token)))
                .ok_or_else(Problem::token_required),
            (Some(_), Some(_)) => Err(Problem::token_required()),
            (None, _) => Ok(cookies(headers).find_map(|c| self.session(c, now_s))),
        }
    }

    /// The bearer token of an upgrade that `holder` has admitted. A cookie is none: it is for the pages.
    pub(crate) fn ticket(&self, headers: &HeaderMap) -> Option<Ticket> {
        let secret = headers
            .get_all(header::AUTHORIZATION)
            .iter()
            .find_map(bearer);
        secret.map(|secret| Ticket {
            print: blake3::hash(secret),
            key: None,
        })
    }

    /// The token whose line names `key`.
    pub(crate) fn ticket_of(&self, key: &PubKey) -> Option<Ticket> {
        let known = self.known();
        let of = known.iter().find(|k| k.token.key.as_ref() == Some(key));
        of.map(|k| Ticket {
            print: k.print,
            key: Some(*key),
        })
    }

    /// The token of `ticket` as it stands now; `None` once its line is gone or has another secret.
    pub(crate) fn renewed(&self, ticket: &Ticket) -> Option<Holder> {
        let known = self.known();
        let is_held = |k: &&Known| {
            k.print == ticket.print && (ticket.key.is_none() || k.token.key == ticket.key)
        };
        let mut held = known.iter().filter(is_held);
        held.next().map(|k| Holder::of(&k.token))
    }

    /// The token with `secret`. Each token is compared, by hashes of one length whose `==` takes constant time: the
    /// time says neither how much of a secret is right nor which token has it.
    pub(crate) fn token(&self, secret: &[u8]) -> Option<Token> {
        let print = blake3::hash(secret);
        let mut found = None;
        for known in self.known().iter() {
            if known.print == print {
                found = Some(known.token.clone());
            }
        }
        found
    }

    /// The `set-cookie` of a session that `token` opens at `now_s`; `is_https`: the browser sends it over HTTPS alone.
    pub(crate) fn open_session(&self, token: &Token, now_s: u64, is_https: bool) -> HeaderValue {
        let until = (now_s + SESSION_S).to_string();
        let mac = self.mac(&token.name, &until, token.secret()).to_hex();
        let value = format!("{}.{until}.{mac}", token.name);
        set_cookie(&value, SESSION_S, is_https)
    }

    /// The token of the session in `cookie`. A name that no token has costs the same MAC as one that has.
    fn session(&self, cookie: &str, now_s: u64) -> Option<Holder> {
        // From the right: a name can hold a dot.
        let mut parts = cookie.rsplitn(3, '.');
        let (mac, until, name) = (parts.next()?, parts.next()?, parts.next()?);
        let mac = blake3::Hash::from_hex(mac).ok()?;
        let known = self.known();
        let token = known.iter().map(|k| &k.token).find(|t| t.name == name);
        let right = self.mac(name, until, token.map_or("", Token::secret)) == mac;
        let open = until.parse::<u64>().is_ok_and(|until| now_s < until);
        token.filter(|_| right && open).map(Holder::of)
    }

    /// The MAC covers the secret, so a session ends when the line of its token gets another one. No part can hold a NUL:
    /// a header value has none, so no byte moves from one part to the next.
    fn mac(&self, name: &str, until: &str, secret: &str) -> blake3::Hash {
        let mut mac = blake3::Hasher::new_keyed(&self.cookie_key);
        for part in [name, until, secret] {
            mac.update(part.as_bytes());
            mac.update(&[0]);
        }
        mac.finalize()
    }
}

/// The `set-cookie` that ends the session of a browser.
pub(crate) fn end_session(is_https: bool) -> HeaderValue {
    set_cookie("", 0, is_https)
}

/// `value` is a token name, digits and hex, which every header takes.
fn set_cookie(value: &str, life_s: u64, is_https: bool) -> HeaderValue {
    let secure = if is_https { "; Secure" } else { "" };
    let cookie =
        format!("{COOKIE}={value}; Path=/; Max-Age={life_s}; HttpOnly; SameSite=Strict{secure}");
    HeaderValue::from_str(&cookie).unwrap_or(HeaderValue::from_static(""))
}

fn known(tokens: Vec<Token>) -> Arc<[Known]> {
    tokens
        .into_iter()
        .map(|token| Known {
            print: blake3::hash(token.secret().as_bytes()),
            token,
        })
        .collect()
}

/// What follows `Bearer` in an `authorization` header; `None` for another scheme.
fn bearer(value: &HeaderValue) -> Option<&[u8]> {
    let value = value.as_bytes();
    let end = value.iter().position(|b| *b == b' ').unwrap_or(value.len());
    let (scheme, secret) = value.split_at_checked(end)?;
    scheme
        .eq_ignore_ascii_case(b"bearer")
        .then(|| secret.trim_ascii())
}

/// Whether a request names a token, right or wrong: in its `authorization` header or in a session cookie.
pub(crate) fn has_credential(headers: &HeaderMap) -> bool {
    headers.contains_key(header::AUTHORIZATION) || cookies(headers).next().is_some()
}

/// The values of the session cookie: a browser can send two of one name. Each cookie is read alone: a browser sends
/// those of every other service of this host in the same line, and one of them can hold any byte.
fn cookies(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|v| v.as_bytes().split(|b| *b == b';'))
        .filter_map(|pair| std::str::from_utf8(pair).ok()?.trim().split_once('='))
        .filter(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::parse;

    const NOW_S: u64 = 1_796_119_200;
    const KEY: [u8; 32] = [7; 32];

    fn access(file: &str) -> Access {
        Access::new(parse(file).unwrap(), KEY)
    }

    fn headers(lines: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in lines {
            headers.append(name, HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    /// The `name=value` of the cookie that `token` of `access` gets at `NOW_S`.
    fn cookie(access: &Access, secret: &str) -> String {
        let token = access.token(secret.as_bytes()).unwrap();
        let https = access.open_session(&token, NOW_S, true);
        assert!(https.to_str().unwrap().ends_with("; Secure"));
        let set = access.open_session(&token, NOW_S, false);
        let set = set.to_str().unwrap();
        assert!(
            set.ends_with("; Path=/; Max-Age=43200; HttpOnly; SameSite=Strict"),
            "{set}"
        );
        assert!(!set.contains(secret), "{set}");
        set.split(';').next().unwrap().to_owned()
    }

    // Property: a request is the token whose secret it sends as a bearer, in any case of the scheme; a secret that is
    // wrong, cut, longer, empty or sent twice is refused, and another scheme or none is nobody. Source of truth:
    // docs/spec/api.md#access ("Scripts use `Authorization: Bearer`"), RFC 9110, 11.1 (a scheme has no case).
    #[test]
    fn bearer_tokens() {
        let access = access("ops bbt_aa1 unlimited ops\na.b bbt_aa2 1M read\n");
        let who = |lines: &[&str]| {
            let lines: Vec<_> = lines.iter().map(|l| (header::AUTHORIZATION, *l)).collect();
            access.holder(&headers(&lines), NOW_S)
        };
        for (line, name, scope) in [
            ("Bearer bbt_aa1", "ops", Scope::Ops),
            ("bearer  bbt_aa2 ", "a.b", Scope::Read),
        ] {
            let holder = who(&[line]).unwrap().unwrap();
            assert_eq!((holder.name.as_str(), holder.scope), (name, scope));
        }
        for lines in [
            &["Bearer bbt_aa"][..],
            &["Bearer bbt_aa11"],
            &["Bearer BBT_AA1"],
            &["Bearer"],
            &["Bearer "],
            &["Bearer bbt_aa1 bbt_aa1"],
            &["Bearer bbt_aa1", "Bearer bbt_aa1"],
        ] {
            assert!(who(lines).is_err(), "{lines:?}");
        }
        for lines in [&[][..], &["Basic YTpi"], &["bbt_aa1"]] {
            assert_eq!(who(lines).unwrap(), None, "{lines:?}");
        }
        // The bearer is what the request says of itself: a good cookie beside a wrong one saves nothing.
        let cookie = cookie(&access, "bbt_aa1");
        let both = headers(&[
            (header::AUTHORIZATION, "Bearer x"),
            (header::COOKIE, &cookie),
        ]);
        assert!(access.holder(&both, NOW_S).is_err());
        let basic = headers(&[
            (header::AUTHORIZATION, "Basic x"),
            (header::COOKIE, &cookie),
        ]);
        assert_eq!(access.holder(&basic, NOW_S).unwrap().unwrap().name, "ops");
    }

    // Property: a session is its token for 12 hours; each part of its cookie that is changed ends it, and so do another
    // secret or no line for its token, and another key. Source of truth: docs/spec/api.md#access (the token name, the
    // expiry and a MAC that also covers the secret; 12 h) and docs/spec/security.md#public-mode.
    #[test]
    fn sessions_end() {
        let file = "a.b bbt_aa2 1M read\nops bbt_aa1 unlimited ops\n";
        let access = access(file);
        let cookie = cookie(&access, "bbt_aa2");
        let name = |access: &Access, cookie: &str, now_s| {
            let headers = headers(&[(header::COOKIE, cookie)]);
            access.holder(&headers, now_s).unwrap().map(|h| h.name)
        };
        let some = Some("a.b".to_owned());
        let last = NOW_S + 12 * 3600 - 1;
        assert_eq!(name(&access, &cookie, NOW_S), some);
        assert_eq!(name(&access, &cookie, last), some);
        assert_eq!(name(&access, &cookie, last + 1), None);
        assert_eq!(name(&access, &format!("x=1; {cookie}; y"), NOW_S), some);
        assert_eq!(
            name(&access, &format!("{COOKIE}=old; {cookie}"), NOW_S),
            some
        );

        for other in [&b"name=Jos\xc3\xa9"[..], b"name=Jos\xe9"] {
            let line = [other, b"; ", cookie.as_bytes()].concat();
            let line = HeaderValue::from_bytes(&line).unwrap();
            let headers = HeaderMap::from_iter([(header::COOKIE, line)]);
            let holder = access.holder(&headers, NOW_S).unwrap();
            assert_eq!(holder.map(|h| h.name), some, "beside {other:?}");
        }

        let until = (NOW_S + 12 * 3600).to_string();
        let later = (NOW_S + 24 * 3600).to_string();
        for forged in [
            cookie.replace("a.b.", "ops."),
            cookie.replace("a.b.", "gone."),
            cookie.replace(&until, &later),
            cookie.replace(&until, &format!("+{until}")),
            cookie.replace(&format!(".{until}."), "."),
            format!("{cookie}0"),
            format!("{COOKIE}="),
            format!("{COOKIE}=a.b.{until}."),
        ] {
            assert_eq!(name(&access, &forged, NOW_S), None, "{forged}");
        }

        let same = Access::new(parse(file).unwrap(), KEY);
        assert_eq!(name(&same, &cookie, NOW_S), some, "a restart");
        let key = Access::new(parse(file).unwrap(), [8; 32]);
        assert_eq!(name(&key, &cookie, NOW_S), None, "another key");
        same.replace(parse("a.b bbt_aa3 1M read\n").unwrap());
        assert_eq!(name(&same, &cookie, NOW_S), None, "another secret");
        same.replace(parse("ops bbt_aa1 unlimited ops\n").unwrap());
        assert_eq!(name(&same, &cookie, NOW_S), None, "no line");
        same.replace(parse(file).unwrap());
        assert_eq!(name(&same, &cookie, NOW_S), some, "the line again");
    }
}
