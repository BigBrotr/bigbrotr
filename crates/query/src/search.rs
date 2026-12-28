//! Text search over `search_text`, the content of the kinds of the search (docs/spec/api.md#search): the grammar of a
//! query, and whether the installation can answer one. `walk` reads the events.

pub mod analyzer;

use std::collections::HashSet;

use bigbrotr_core::Kind;
use bigbrotr_core::doc::{ProblemField, SearchSurface, TextIndex};
use bigbrotr_store::pg::rows::role_status::Role;
use serde::de::DeserializeOwned;

use crate::error::NoSearch;
use crate::filter::{Filter, invalid};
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
pub(crate) struct Question {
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

/// The tokens with a space before and after each: a phrase is in a text when its writing is a part of that of the text.
fn spaced(tokens: &[String]) -> String {
    format!(" {} ", tokens.join(" "))
}

impl Question {
    /// The conditions of a match on `search_text`, each in SQL. `found`: the index says that it holds the tokens.
    pub(crate) fn conditions(&self, found: bool) -> Vec<String> {
        let tokens = format!("tokens({}, 'splitByNonAlpha')", *v1::SQL);
        let mut conditions = Vec::new();
        if !found {
            conditions.push(format!("hasAll({tokens}, {{tokens:Array(String)}})"));
        }
        if !self.phrases.is_empty() {
            conditions.push(format!(
                "arrayAll(p -> position(concat(' ', arrayStringConcat({tokens}, ' '), ' '), p) > 0, \
                 {{phrases:Array(String)}})"
            ));
        }
        if !self.runs.is_empty() {
            conditions.push(format!(
                "arrayAll(r -> position({}, r) > 0, {{runs:Array(String)}})",
                v1::NORMAL_SQL
            ));
        }
        conditions
    }

    /// Whether a text with these words is a match.
    pub(crate) fn is_in(&self, words: &Words) -> bool {
        self.tokens.iter().all(|token| words.tokens.contains(token))
            && self.phrases.iter().all(|p| words.spaced.contains(p))
            && self.runs.iter().all(|r| words.normal.contains(r))
    }

    /// `422 search-unavailable` for a query with no token.
    pub(crate) fn parse(text: &str) -> Result<Question, ReadError> {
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

/// What a search can read while the text index is built.
pub(crate) struct BuiltPart {
    /// The first second of the oldest month built, Unix seconds.
    pub(crate) from: u64,
    /// The share of the index that is built, 0 to 100.
    pub(crate) progress: u8,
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
    /// The part of the range of `f` that a search can read now, when the index lacks months of it; `None`: all of it. A row of
    /// a month that is not built does not hold its words yet, so neither can a list of ids be read there.
    /// `422 search-unavailable` with search off, or when `f` names kinds and the index holds none of them,
    /// `503 search-building` when no month of the range is built. It reads no event.
    pub(crate) async fn built_part(&self, f: &Filter) -> Result<Option<BuiltPart>, ReadError> {
        let index = self.text_index().await?;
        let Some(index) = index.filter(|index| index.state != SearchSurface::Disabled) else {
            return Err(ReadError::SearchUnavailable(NoSearch::Off));
        };
        let holds = |k: &u16| index.kinds.contains(Kind(*k));
        if !f.kinds.is_empty() && !f.kinds.iter().any(holds) {
            return Err(ReadError::SearchUnavailable(NoSearch::Kinds(index.kinds)));
        }
        if index.state == SearchSurface::Ready {
            return Ok(None);
        }
        let progress = index.progress;
        match index.from {
            Some(from) if f.since.unwrap_or(0) >= from => Ok(None),
            Some(from) if f.until.is_none_or(|until| until >= from) => {
                Ok(Some(BuiltPart { from, progress }))
            }
            from => Err(ReadError::SearchBuilding { progress, from }),
        }
    }

    /// Nothing when a search of `f` can read its whole range now, for an answer that has no place for a part: a count, and
    /// the events that a relay serves.
    pub(crate) async fn can_search(&self, f: &Filter) -> Result<(), ReadError> {
        match self.built_part(f).await? {
            None => Ok(()),
            Some(BuiltPart { from, progress }) => Err(ReadError::SearchBuilding {
                progress,
                from: Some(from),
            }),
        }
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
