//! The page of a problem (docs/spec/api.md#errors). The same problem as data is the answer of the API.

use bigbrotr_core::clock;
use bigbrotr_core::doc::ProblemDoc;
use bigbrotr_pages::problem::{self, Problem};

use super::html::Html;
use super::visit::Reader;

/// The page of `doc`, the problem of the request `id` of `reader`. Not each serve `has_login`.
pub(crate) fn page(doc: &ProblemDoc, id: &str, has_login: bool, reader: Reader) -> Html {
    let kind = doc.kind.rsplit_once('#').map_or("", |(_, name)| name);
    let page = problem::page(&match (kind, doc.status) {
        ("token-required", _) if has_login => Problem::LogIn,
        ("store-unavailable", _) => {
            let now = u64::try_from(clock::now_ms() / 1000).unwrap_or_default();
            Problem::NoDatabase {
                as_of: now,
                since: None,
                live_relays: None,
                events_waiting: None,
            }
        }
        (_, 404) => match doc.not_kept_before {
            Some(before) => Problem::EventNotKept { before },
            None => Problem::NoSuchPage,
        },
        (_, 429 | 503) => Problem::TooMany {
            wait_s: doc.retry_after_s.map_or(1, u64::from),
        },
        (_, 400..500) => Problem::NotUnderstood { why: why(doc) },
        _ => Problem::Failed {
            number: id.to_owned(),
        },
    });
    Html::of(&page, reader)
}

/// What is wrong, and where: `limit: not a number from 1 to 500`.
fn why(doc: &ProblemDoc) -> String {
    let errors = doc.errors.iter();
    let errors: Vec<String> = errors
        .map(|error| format!("{}: {}", error.field, error.reason))
        .collect();
    match errors.is_empty() {
        true => doc.detail.clone(),
        false => errors.join(". "),
    }
}
