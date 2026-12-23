//! The cursor of a statistics page (docs/spec/api.md#pagination): the key of its last item, the hash of the question and
//! its filter, and the insert day of page 1, so every page of a walk has one cut.

use bigbrotr_core::doc::{ProblemField, Question};
use serde::{Deserialize, Serialize};

use super::ask::first_day;
use crate::ReadError;
use crate::cursor::{decode, encode};
use crate::error::date;
use crate::filter::invalid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cursor {
    k: Vec<u32>,
    f: String,
    c: String,
}

impl Cursor {
    /// The cursor after the item with the key `key` of an answer at the end of the insert day `cut`.
    pub(super) fn after(question: Question, args: &str, key: &[u32], cut: u16) -> Cursor {
        Cursor {
            k: key.to_vec(),
            f: hash(question, args),
            c: date(cut.into()),
        }
    }

    pub(super) fn text(&self) -> String {
        encode(self)
    }

    /// The key and the insert day of a `next` of this question and filter: `400 cursor-filter-mismatch` for one of
    /// another, `400 invalid-filter` for a text that is none.
    pub(super) fn read<const N: usize>(
        text: &str,
        question: Question,
        args: &str,
    ) -> Result<([u32; N], u16), ReadError> {
        let cursor: Cursor = decode(text)?;
        if cursor.f != hash(question, args) {
            return Err(ReadError::CursorFilterMismatch);
        }
        let key = cursor.k.try_into().ok();
        key.zip(day(&cursor.c)).ok_or_else(not_one)
    }
}

/// The refusal of a text that no page gave.
pub(super) fn not_one() -> ReadError {
    let reason = "not a cursor of a page".to_owned();
    invalid(vec![ProblemField::new("cursor", reason)])
}

fn hash(question: Question, args: &str) -> String {
    let count_by = match question {
        Question::Replication(count_by) => Some(count_by),
        _ => None,
    };
    let filter = serde_json::json!([question.word(), count_by, args]).to_string();
    let hash = blake3::hash(filter.as_bytes());
    hash.to_hex().chars().take(16).collect()
}

/// The day number of `YYYY-MM-DD`; `None` for any other text.
fn day(text: &str) -> Option<u16> {
    let (month, day) = text.rsplit_once('-')?;
    let month: u32 = month.replace('-', "").parse().ok()?;
    let day: u16 = day.parse().ok()?;
    if month < 197_001 || !(1..=12).contains(&(month % 100)) || day == 0 {
        return None;
    }
    let number = first_day(month).checked_add(day - 1)?;
    (date(number.into()) == text).then_some(number)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::doc::CountBy;

    use super::*;

    const KINDS: &str = "--kinds 1";

    // Property: a cursor gives its key and its day back to its own question and filter, and is `cursor-filter-mismatch`
    // for any other, also for the same filter of another question or `count_by`; a text that no page gave is
    // `invalid-filter`, whatever is wrong in it. Source of truth: docs/spec/api.md#pagination, and the cursor written in
    // the example of docs/spec/api.md#res-stats.
    #[test]
    fn cursor_of_its_filter() {
        let page = Cursor::after(Question::Events, KINDS, &[20_785, 1], 20_796).text();
        let read = |text: &str, question, args| Cursor::read::<2>(text, question, args);
        assert_eq!(
            read(&page, Question::Events, KINDS).unwrap(),
            ([20_785, 1], 20_796)
        );
        let problem = |e: ReadError| e.problem().kind;
        for (question, args) in [
            (Question::Events, "--kinds 2"),
            (Question::Deletions, KINDS),
            (Question::Replication(CountBy::SeenAtAnyTime), KINDS),
        ] {
            let other = problem(read(&page, question, args).unwrap_err());
            assert_eq!(other, "/docs/problems#cursor-filter-mismatch");
        }
        let seen = Question::Replication(CountBy::SeenAtAnyTime);
        let groups = Question::Replication(CountBy::ContentGroups);
        let page = Cursor::after(seen, KINDS, &[202_611, 1], 20_796).text();
        let other = problem(read(&page, groups, KINDS).unwrap_err());
        assert_eq!(other, "/docs/problems#cursor-filter-mismatch");

        let hash = hash(Question::Events, KINDS);
        let wire = |k: &str, c: &str, more: &str| {
            let json = format!(r#"{{"k":{k},"f":"{hash}","c":"{c}"{more}}}"#);
            crate::cursor::b64url(json.as_bytes())
        };
        for text in [
            wire("[1]", "2026-12-09", ""),
            wire("[1,2,3]", "2026-12-09", ""),
            wire("[1,-2]", "2026-12-09", ""),
            wire("[1,4294967296]", "2026-12-09", ""),
            wire("[1,2]", "2026-12-32", ""),
            wire("[1,2]", "2026-13-01", ""),
            wire("[1,2]", "2026-12-00", ""),
            wire("[1,2]", "2026-12-9", ""),
            wire("[1,2]", "1969-12-31", ""),
            wire("[1,2]", "9999-01-01", ""),
            wire("[1,2]", "", ""),
            wire("[1,2]", "2026-12-09", r#","x":1"#),
            "a b".to_owned(),
            String::new(),
            "A".repeat(684),
        ] {
            let refused = problem(read(&text, Question::Events, KINDS).unwrap_err());
            assert_eq!(refused, "/docs/problems#invalid-filter", "{text}");
        }
        assert!(read(&wire("[1,2]", "2026-12-09", ""), Question::Events, KINDS).is_ok());

        let example: Cursor = decode(
            "eyJrIjpbMjAyNjExLDE3LDQyXSwiZiI6IjVhMGU5YzI3ZDFiNGY2MzgiLCJjIjoiMjAyNi0xMi0wOSJ9",
        )
        .unwrap();
        assert_eq!(
            (example.k, example.c.as_str()),
            (vec![202_611, 17, 42], "2026-12-09")
        );
    }
}
