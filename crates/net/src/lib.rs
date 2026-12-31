//! Everything that talks to a relay: the dial guard and the NIP-11 GET through it, the SOCKS5 proxy of Tor relays, the per-address table, one actor per relay with its live session, the verify pool that checks its copies, the message codec, the REQ walk, the NIP-77 client, the class probe, the validation of a candidate, the DNS records and the TLS handshake of the census checks, NIP-42 AUTH, the delivery of one signed event, and the read of one event of this installation.

pub mod actor;
pub mod addr;
pub mod auth;
pub mod bandwidth;
pub mod dial;
pub mod fetch;
pub mod limit;
pub mod listing;
pub mod live;
pub mod metrics;
pub mod msg;
pub mod neg;
pub mod probe;
pub mod publish;
pub mod read_back;
pub mod reading;
pub mod records;
pub mod refused;
pub mod site;
pub mod socks;
pub mod ssl;
pub mod stream;
pub mod validate;
pub mod verify;
mod way;

use std::fmt;

use tokio_tungstenite::tungstenite::http::HeaderValue;

/// The documentation site, the one source of each of its URLs (docs/spec/product.md, "The documentation site URL"):
/// the operators page of `USER_AGENT` is built from it. A macro, so that `concat!` builds constants from it.
#[macro_export]
macro_rules! site {
    () => {
        "https://bigbrotr.com"
    };
}

/// The version of this build: of a release the plain version, of any other build `<version>+<7 digits of its commit>`
/// (`build.rs`).
pub const VERSION: &str = env!("BIGBROTR_VERSION");

/// The `User-Agent` of every upgrade and every HTTP request of the installation (docs/spec/collect.md#user-agent):
/// the software, its version (`VERSION`) and the operators page. It names no person: an operator contact comes only
/// from `[identity] contact` (`user_agent`).
pub const USER_AGENT: &str = concat!(
    "bigbrotr/",
    env!("BIGBROTR_VERSION"),
    " (+",
    site!(),
    "/operators)"
);

/// The `User-Agent` with `; <contact>` after the operators page when `[identity] contact` is set, else `USER_AGENT`
/// (docs/spec/config.md#identity). The contact goes inside the comment of the header (RFC 9110, 5.6.5), so it must
/// not end the comment or the header: only visible ASCII other than `(`, `)` and `\`; a URI has no space.
// Not a parser: the contact is the operator's own setting, checked byte by byte against one set.
pub fn user_agent(contact: Option<&str>) -> Result<HeaderValue, BadContact> {
    let Some(contact) = contact else {
        return Ok(HeaderValue::from_static(USER_AGENT));
    };
    let fits = |b: u8| b.is_ascii_graphic() && !matches!(b, b'(' | b')' | b'\\');
    if contact.is_empty() || !contact.bytes().all(fits) {
        return Err(BadContact);
    }
    let head = USER_AGENT.trim_end_matches(')');
    HeaderValue::from_str(&format!("{head}; {contact})")).map_err(|_| BadContact)
}

/// A contact that the `User-Agent` cannot carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadContact;

impl fmt::Display for BadContact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the contact must be visible ASCII with no space, `(`, `)` or `\\`")
    }
}

impl core::error::Error for BadContact {}
