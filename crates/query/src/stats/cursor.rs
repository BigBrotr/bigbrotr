//! The cursor of a statistics page (docs/spec/api.md#pagination): the key of its last item, the hash of the question and
//! its filter, and the insert day of page 1, so every page of a walk has one cut. For a table of the monthly job the
//! hash holds the run of each month too, as a month can be counted again while the newest day stays.

use std::collections::BTreeMap;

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
    /// The cursor after the item with the key `key` of an answer at the end of the insert day `cut`, from the runs
    /// `runs` of its months.
    pub(super) fn after(
        (question, args): (Question, &str),
        runs: &BTreeMap<u32, u16>,
        key: &[u32],
        cut: u16,
    ) -> Cursor {
        Cursor {
            k: key.to_vec(),
            f: hash(question, args, runs),
            c: date(cut.into()),
        }
    }

    pub(super) fn text(&self) -> String {
        encode(self)
    }

    /// `400 invalid-filter` for a text that is no cursor.
    pub(super) fn read(text: &str) -> Result<Cursor, ReadError> {
        decode(text)
    }

    /// The key and the insert day of a `next` of this question, filter and runs: `400 cursor-filter-mismatch` for one
    /// of another, `400 invalid-filter` for one that no page gave.
    pub(super) fn of<const N: usize>(
        self,
        question: Question,
        args: &str,
        runs: &BTreeMap<u32, u16>,
    ) -> Result<([u32; N], u16), ReadError> {
        if self.f != hash(question, args, runs) {
            return Err(ReadError::CursorFilterMismatch);
        }
        let key = self.k.try_into().ok();
        key.zip(day(&self.c)).ok_or_else(not_one)
    }
}

/// The refusal of a text that no page gave.
pub(super) fn not_one() -> ReadError {
    let reason = "not a cursor of a page".to_owned();
    invalid(vec![ProblemField::new("cursor", reason)])
}

fn hash(question: Question, args: &str, runs: &BTreeMap<u32, u16>) -> String {
    let filter = if runs.is_empty() {
        serde_json::json!([question.word(), args])
    } else {
        let runs: Vec<(&u32, &u16)> = runs.iter().collect();
        serde_json::json!([question.word(), args, runs])
    };
    let hash = blake3::hash(filter.to_string().as_bytes());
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
    // for any other, also for the same filter of another question and after a new run of one month; a text that no page
    // gave is `invalid-filter`, whatever is wrong in it. Source of truth: docs/spec/api.md#pagination, and the cursor written in
    // the example of docs/spec/api.md#res-stats.
    #[test]
    fn cursor_of_its_filter() {
        let none = BTreeMap::new();
        let page = Cursor::after((Question::Events, KINDS), &none, &[20_785, 1], 20_796).text();
        let read = |text: &str, question, args| Cursor::read(text)?.of::<2>(question, args, &none);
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
        let runs = |day: u16| BTreeMap::from([(202_610, 20_793), (202_611, day)]);
        let page = Cursor::after((Question::Overlap, ""), &runs(20_796), &[1], 20_796).text();
        let of = |day| {
            Cursor::read(&page)
                .unwrap()
                .of::<1>(Question::Overlap, "", &runs(day))
        };
        assert_eq!(of(20_796).unwrap(), ([1], 20_796));
        let again = problem(of(20_795).unwrap_err());
        assert_eq!(again, "/docs/problems#cursor-filter-mismatch");

        let hash = hash(Question::Events, KINDS, &none);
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
