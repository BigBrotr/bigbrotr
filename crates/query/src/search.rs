//! Text search over `search_text`, the content of the kinds of the search (docs/spec/api.md#search): the grammar of a
//! query, and whether the installation can answer one. `walk` reads the events.

pub mod analyzer;

use std::collections::HashSet;

use bigbrotr_core::Kind;
use bigbrotr_core::doc::{ProblemField, SearchSurface, TextIndex};
use bigbrotr_core::filter::Filter;
use bigbrotr_store::pg::rows::role_status::Role;
use serde::de::DeserializeOwned;

use crate::error::NoSearch;
use crate::error::invalid;
use crate::status::field;
use crate::{Query, ReadError};
use analyzer::v1;

/// The key of the text index in `fields` of the `role_status` row of maintain, a [`TextIndex`]; null while search is off.
pub const TEXT_INDEX: &str = "text_index";

/// The most bytes of the words of a query (docs/spec/security.md#input-limits). They go as query parameters, more than
/// once, and an engine field holds 128 KiB.
const MAX_BYTES: usize = 32 * 1024;

/// A query of words and phrases.
#[derive(Debug, PartialEq, Eq)]
pub struct Question {
    /// Each token once: a match holds all of them.
    pub(crate) tokens: Vec<String>,
    /// The tokens of each phrase, written as [`spaced`].
    pub(crate) phrases: Vec<String>,
    /// The runs of characters with no space between words that a phrase holds as they are.
    pub(crate) runs: Vec<String>,
}

/// The words of a text in memory, as the conditions of [`Question::conditions`] read those of `search_text`.
#[derive(Debug)]
pub(crate) struct Words {
    normal: String,
    spaced: String,
    tokens: HashSet<String>,
}

impl Words {
    pub(crate) fn of(text: &str) -> Words {
        let tokens = v1::tokens(text);
        Words {
            normal: v1::normal(text),
            spaced: spaced(&tokens),
            tokens: tokens.into_iter().collect(),
        }
    }
}

/// A text of a reader in a statement.
fn text(value: &str) -> String {
    format!("unhex('{}')", hex::encode(value))
}

fn texts(values: &[String]) -> String {
    values
        .iter()
        .map(|value| text(value))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The tokens with a space before and after each: a phrase is in a text when its writing is a part of that of the text.
fn spaced(tokens: &[String]) -> String {
    format!(" {} ", tokens.join(" "))
}

impl Question {
    /// The rows of `events` with every word, as the index of words finds them.
    pub(crate) fn in_index(&self) -> String {
        format!("hasAllTokens(search_text, [{}])", texts(&self.tokens))
    }

    /// The text of one event is a match: a word can have left it since, and the index knows no phrase.
    pub(crate) fn in_text(&self) -> String {
        let tokens = format!("tokens({}, 'splitByNonAlpha')", *v1::SQL);
        let mut all = vec![format!("hasAll({tokens}, [{}])", texts(&self.tokens))];
        let spaced = format!("concat(' ', arrayStringConcat({tokens}, ' '), ' ')");
        all.extend(
            self.phrases
                .iter()
                .map(|phrase| format!("position({spaced}, {}) > 0", text(phrase))),
        );
        all.extend(
            self.runs
                .iter()
                .map(|run| format!("position({}, {}) > 0", v1::NORMAL_SQL, text(run))),
        );
        all.join(" AND ")
    }

    /// Whether a text with these words is a match.
    pub(crate) fn is_in(&self, words: &Words) -> bool {
        self.tokens.iter().all(|token| words.tokens.contains(token))
            && self.phrases.iter().all(|p| words.spaced.contains(p))
            && self.runs.iter().all(|r| words.normal.contains(r))
    }

    /// `422 search-unavailable` for a query with no token.
    pub fn parse(text: &str) -> Result<Question, ReadError> {
        let mut all = Vec::new();
        let (mut phrases, mut runs) = (Vec::new(), Vec::new());
        for part in parts(text) {
            let tokens = v1::tokens(part);
            if tokens.len() > 1 {
                phrases.push(spaced(&tokens));
                // the token alone finds a run of one character
                runs.extend(v1::runs(part).into_iter().filter(|r| r.chars().count() > 1));
            }
            all.extend(tokens);
        }
        if all.is_empty() {
            return Err(ReadError::SearchUnavailable(NoSearch::NoToken));
        }
        if spaced(&all).len() > MAX_BYTES {
            let reason = "the words are longer together than 32 KiB".to_owned();
            return Err(invalid(vec![ProblemField::new("search", reason)]));
        }
        for list in [&mut all, &mut phrases, &mut runs] {
            list.sort_unstable();
            list.dedup();
        }
        Ok(Question {
            tokens: all,
            phrases,
            runs,
        })
    }
}

/// The words of `text` and the texts between two `"`. A `"` with no second one separates, as any other sign.
fn parts(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('"') {
        parts.extend(words(before));
        rest = match after.split_once('"') {
            Some((phrase, after)) => {
                parts.push(phrase);
                after
            }
            None => after,
        };
    }
    parts.extend(words(rest));
    parts
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace().filter(|w| !is_extension(w))
}

/// A `key:value` of NIP-50, which this core has none of, so it is ignored; an `https://…` is a word.
fn is_extension(word: &str) -> bool {
    word.split_once(':').is_some_and(|(key, value)| {
        key.starts_with(|c: char| c.is_ascii_alphabetic())
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            && !value.is_empty()
            && !value.starts_with("//")
    })
}

/// What a search of the words of the events can do now.
#[derive(Clone, Copy, Debug)]
pub struct SearchNow {
    pub surface: SearchSurface,
    /// Whether it can read a month now.
    pub reads: bool,
    /// The share of the index that is built, 0 to 100; only while it is being built.
    pub progress: Option<u8>,
}

impl Query {
    /// Whether a search of `f` can read all its time now. `422 search-unavailable` with search off, or when `f` names kinds
    /// and the index holds none of them; `503 search-building` when it asks for months whose words are not in the index
    /// yet: the error says from when on they are. It reads no event.
    pub(crate) async fn can_search(&self, f: &Filter) -> Result<(), ReadError> {
        let index = self.text_index().await?;
        let Some(index) = index.filter(|index| index.state != SearchSurface::Disabled) else {
            return Err(ReadError::SearchUnavailable(NoSearch::Off));
        };
        let holds = |k: &u16| index.kinds.contains(Kind(*k));
        if !f.kinds.is_empty() && !f.kinds.iter().any(holds) {
            return Err(ReadError::SearchUnavailable(NoSearch::Kinds(index.kinds)));
        }
        let (progress, from) = (index.progress, index.from);
        let is_built = from.is_some_and(|from| f.since.unwrap_or(0) >= from);
        if index.state == SearchSurface::Ready || is_built {
            return Ok(());
        }
        Err(ReadError::SearchBuilding { progress, from })
    }

    /// `Disabled` also before the first tick of maintain.
    pub async fn search_state(&self) -> Result<SearchNow, ReadError> {
        let index = self.text_index().await?;
        let off = SearchNow {
            surface: SearchSurface::Disabled,
            reads: false,
            progress: None,
        };
        Ok(index.map_or(off, |index| SearchNow {
            surface: index.state,
            reads: index.state == SearchSurface::Ready || index.from.is_some(),
            progress: (index.state == SearchSurface::Building).then_some(index.progress),
        }))
    }

    /// The text index as maintain last said it; `None` while search is off, or before the first tick of maintain.
    pub(crate) async fn text_index(&self) -> Result<Option<TextIndex>, ReadError> {
        self.of_maintain(TEXT_INDEX).await
    }

    /// What maintain last said under `key` of its status row; `None` when it said nothing there.
    pub(crate) async fn of_maintain<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, ReadError> {
        let roles = self.coordination.lock().await.role_statuses().await?;
        let row = roles.iter().find(|r| r.role == Role::Maintain);
        Ok(row.and_then(|r| field(r, key)))
    }
}
