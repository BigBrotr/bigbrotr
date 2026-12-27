//! The relay that an argument names (docs/spec/cli.md#grammar): `relay_reference` is the one reader of the argument
//! of every command that looks a relay up. `relay add` and `relay normalize` judge a URL, so they take no number.

use std::time::Duration;

use bigbrotr_core::doc::{ProblemType, Sought};
use bigbrotr_core::url::{RelayUrl, reference};
use bigbrotr_core::{RelayId, shell_word};
use bigbrotr_store::coordination::Coordination;

use super::{Class, Failure, Out, fail};

/// What the text of a reference is, before the registry is asked.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Named {
    Url(RelayUrl),
    /// Digits only: the number that logs and notifications print.
    Number(RelayId),
    /// One word with no dot, so no host of a relay: a part of one, as a person says it.
    Word(String),
}

/// The relays that a word offers.
const OFFERED: i64 = 3;
/// The longest look into the registry for a word (start value): its answer is a help beside the error.
const LOOK: Duration = Duration::from_secs(3);
/// The longest word: a key has more characters, and no text repeats one.
const WORD: usize = 32;
/// The forms of a reference.
const FORMS: &str = "a relay is named by its URL (wss://host), its host (host[:port][/path], read as wss://) or its \
                     number";
const LIST: &str = "bigbrotr relay list --scope known";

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
        Named::Word(word) => return Err(no_name(&word)),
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
    let is_of_word = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    if (2..=WORD).contains(&text.len()) && text.bytes().all(is_of_word) {
        return Ok(Named::Word(text.to_ascii_lowercase()));
    }
    reference(text)
        .map(Named::Url)
        .map_err(|e| fail::bad_url(&format!("{e}; {FORMS}"), LIST))
}

/// `word` in the place of a relay: the relays of the registry whose host has it, as commands. When the
/// registry cannot be read, nobody knows whether one has it, and it says so.
fn no_name(word: &str) -> Failure {
    let known = async {
        let pg = crate::postgres_url().ok()?;
        let registry = Coordination::connect_now(&pg).await.ok()?;
        registry.relays_named(word, OFFERED).await.ok()
    };
    let known = async { tokio::time::timeout(LOOK, known).await.ok().flatten() };
    let Some(known) = crate::started().ok().and_then(|r| r.block_on(known)) else {
        return Failure::new(
            Class::Usage,
            ProblemType::RelayUrl,
            format!("{word} is no URL of a relay"),
            format!(
                "the registry could not be read, so nobody could look for a relay with this name; {FORMS}"
            ),
            vec![LIST.to_owned()],
        );
    };
    let mut fix: Vec<String> = known
        .iter()
        .map(|url| format!("bigbrotr relay show {}", shell_word(url)))
        .collect();
    if fix.is_empty() {
        fix.push(LIST.to_owned());
    }
    Failure::new(
        Class::Usage,
        ProblemType::RelayUrl,
        format!("no relay has the name {word}"),
        FORMS.to_owned(),
        fix,
    )
}

fn no_number(number: &str) -> Failure {
    Failure::not_found(
        Sought::Relay,
        "not found: no relay with this number in the registry".into(),
        format!("{number} is the number of no relay"),
        vec![LIST.into()],
    )
}
