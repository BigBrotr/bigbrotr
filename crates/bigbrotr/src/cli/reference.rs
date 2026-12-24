//! The relay that an argument names (docs/spec/cli.md#grammar): `relay_reference` is the one reader of the argument
//! of every command that looks a relay up. `relay add` and `relay normalize` judge a URL, so they take no number.

use bigbrotr_core::RelayId;
use bigbrotr_core::doc::Sought;
use bigbrotr_core::url::{RelayUrl, reference};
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
    relay_named(input).map_err(|failure| failure.print(out))
}

/// `relay_reference` for a caller that prints the problem itself. It has a runtime of its own: no task calls it.
pub(crate) fn relay_named(input: &str) -> Result<RelayUrl, Failure> {
    let number = match named(input)? {
        Named::Url(url) => return Ok(url),
        Named::Number(number) => number,
    };
    let pg = crate::postgres_url()?;
    let runtime = crate::started()?;
    let found =
        runtime.block_on(async { Coordination::connect(&pg).await?.relay_url(number).await });
    match found {
        Ok(Some(url)) => Ok(url),
        Ok(None) => Err(no_number(&number.0.to_string())),
        Err(e) => Err(Failure::store(&e)),
    }
}

/// `input` without the spaces that URL rule R1 removes.
fn trimmed(input: &str) -> &str {
    input.trim_matches(|c: char| c <= ' ')
}

/// Whether `input` is the number of a relay: digits only.
pub(crate) fn is_relay_number(input: &str) -> bool {
    let text = trimmed(input);
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// What `input` is.
fn named(input: &str) -> Result<Named, Failure> {
    let text = trimmed(input);
    if is_relay_number(text) {
        return match text.parse() {
            Ok(number) => Ok(Named::Number(RelayId(number))),
            // More digits than a relay number can have.
            Err(_) => Err(no_number(text)),
        };
    }
    reference(text).map(Named::Url).map_err(|e| {
        fail::bad_url(
            &format!(
                "{e}; a relay is named by its URL (wss://host), its host (host[:port][/path], read as wss://) or its \
                 number"
            ),
            "bigbrotr relay list --scope known",
        )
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
