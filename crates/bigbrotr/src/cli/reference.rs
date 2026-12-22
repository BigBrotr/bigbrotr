//! The relay that an argument names (docs/spec/cli.md#grammar): `relay_reference` is the one reader of the argument
//! of every command that looks a relay up. `relay add` and `relay normalize` judge a URL, so they do not use it.

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::Sought;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_store::coordination::Coordination;

use super::{Failure, Out, fail};

/// What the text of a reference is, before the registry is asked.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Named {
    Url(RelayUrl),
    /// Digits only: the number that logs and notifications print.
    Number(RelayId),
}

/// The canonical URL of the relay that `input` names: its URL, a bare `host[:port][/path]`, which is read as `wss://`,
/// or its number, which the registry of `BIGBROTR_POSTGRES_URL` turns into its URL (exit 4 when no relay has it). A
/// URL is not looked up here: what a URL of no relay means is the command's to say. `Err` is the exit code after the
/// problem.
pub(crate) fn relay_reference(input: &str, out: &Out) -> Result<RelayUrl, u8> {
    let number = match named(input) {
        Ok(Named::Url(url)) => return Ok(url),
        Ok(Named::Number(number)) => number,
        Err(failure) => return Err(failure.print(out)),
    };
    let pg =
        crate::postgres_url("the number of a relay is looked up in the registry in PostgreSQL")
            .map_err(|failure| failure.print(out))?;
    let runtime = crate::runtime(out)?;
    let found =
        runtime.block_on(async { Coordination::connect(&pg).await?.relay_url(number).await });
    match found {
        Ok(Some(url)) => Ok(url),
        Ok(None) => Err(no_number(&number.0.to_string()).print(out)),
        Err(e) => Err(Failure::store(&e).print(out)),
    }
}

/// What `input` is. A text with a scheme goes through the URL rules as it is, so `https://host` is refused by its
/// rule and never read as a host.
fn named(input: &str) -> Result<Named, Failure> {
    // The spaces that URL rule R1 removes.
    let text = input.trim_matches(|c: char| c <= ' ');
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return match text.parse() {
            Ok(number) => Ok(Named::Number(RelayId(number))),
            // More digits than a relay number can have.
            Err(_) => Err(no_number(text)),
        };
    }
    let url = if has_scheme(text) {
        canonical(text)
    } else {
        canonical(&format!("wss://{text}"))
    };
    url.map(Named::Url).map_err(|e| {
        fail::bad_url(
            &format!(
                "{e}; a relay is named by its URL (wss://host), its host (host[:port][/path], read as wss://) or its \
                 number"
            ),
            "bigbrotr relay list --scope known",
        )
    })
}

/// `text` starts with a scheme and `://` (RFC 3986 section 3.1). `://` further on is a part of a path or a query.
fn has_scheme(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
    })
}

fn no_number(number: &str) -> Failure {
    Failure::not_found(
        Sought::Relay,
        "not found: no relay with this number in the registry".into(),
        format!("{number} is the number of no relay"),
        vec!["bigbrotr relay list --scope known".into()],
    )
}
