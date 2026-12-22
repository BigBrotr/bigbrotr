//! Why a read gives no answer, and the one problem document of each case (docs/spec/api.md#errors): the HTTP status
//! of the API and the exit code of the CLI (docs/spec/cli.md#exit-codes).

use std::fmt;

use bigbrotr_core::doc::{self, ProblemDoc, ProblemField};

use crate::{Budget, Plan};

/// What the plan would read, when the core estimated it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Estimate {
    pub rows: u64,
    pub plan: Plan,
}

#[derive(Debug)]
pub enum ReadError {
    /// `invalid-filter`: 400 for a field of the wrong form, 422 for a field that this installation cannot answer.
    InvalidFilter {
        status: u16,
        /// One entry per refused field.
        errors: Vec<ProblemField>,
    },
    /// `400 cursor-filter-mismatch`: a cursor of another filter.
    CursorFilterMismatch,
    /// `422 query-too-broad`: the estimate is over the budget, ClickHouse stopped the read at the budget, or no path
    /// of this build answers the filter (`estimate` is then `None`). `fix` names the fields to add.
    QueryTooBroad {
        budget: Budget,
        estimate: Option<Estimate>,
        fix: Vec<&'static str>,
    },
    /// `503 index-incomplete`: a miss while `locator` is marked for a rebuild on these insert days (days since
    /// 1970-01-01), or a list read through it then: the record may hold what the locator misses.
    IndexIncomplete {
        locator: &'static str,
        days: Vec<i32>,
    },
    /// `404 not-found`: no event, address or relay, with every locator complete.
    NotFound { what: &'static str },
    /// `503 store-unavailable`: a view of the store gave a row outside its words, a bug of the view.
    Row { view: &'static str, detail: String },
    /// `503 store-unavailable`: an engine did not answer, or answered with an error.
    Store(bigbrotr_store::Error),
}

impl ReadError {
    /// The document of the error, without `request_id`, which the HTTP adapter adds.
    pub fn problem(&self) -> ProblemDoc {
        match self {
            ReadError::InvalidFilter { status, errors } => {
                let fields: Vec<String> = errors.iter().map(field_text).collect();
                ProblemDoc {
                    errors: errors.clone(),
                    ..ProblemDoc::new(
                        "invalid-filter",
                        "The filter is not valid".to_owned(),
                        *status,
                        fields.join("; "),
                        vec!["fix the fields shown".to_owned()],
                    )
                }
            }
            ReadError::CursorFilterMismatch => ProblemDoc::new(
                "cursor-filter-mismatch",
                "The cursor belongs to another filter".to_owned(),
                400,
                "the cursor was made for a page of another filter".to_owned(),
                vec!["start again without a cursor".to_owned()],
            ),
            ReadError::QueryTooBroad {
                budget,
                estimate,
                fix,
            } => {
                let limit = format!(
                    "the budget is {} rows or {} s",
                    budget.max_rows_to_read,
                    budget.max_time.as_secs()
                );
                let detail = match estimate {
                    Some(e) => format!(
                        "the plan {} would read about {} rows; {limit}",
                        e.plan.as_str(),
                        e.rows
                    ),
                    None => format!(
                        "no read path of this build answers the filter inside the budget; {limit}"
                    ),
                };
                ProblemDoc {
                    budget: Some(doc::Budget {
                        max_rows_to_read: budget.max_rows_to_read,
                        max_time_ms: u64::try_from(budget.max_time.as_millis()).unwrap_or(u64::MAX),
                    }),
                    estimate: estimate.map(|e| doc::Estimate {
                        rows: e.rows,
                        plan: e.plan.as_str().to_owned(),
                    }),
                    ..ProblemDoc::new(
                        "query-too-broad",
                        "The filter needs more than one request budget".to_owned(),
                        422,
                        detail,
                        fix.iter().map(|f| (*f).to_owned()).collect(),
                    )
                }
            }
            ReadError::IndexIncomplete { locator, days } => {
                let days: Vec<String> = days.iter().map(|d| date(*d)).collect();
                ProblemDoc::new(
                    "index-incomplete",
                    "Not found yet: the index is incomplete".to_owned(),
                    503,
                    format!(
                        "the locator {locator} is marked for a rebuild of the insert day {}: the record may hold what \
                         it misses",
                        days.join(", ")
                    ),
                    vec!["ask again after maintain has rebuilt the day".to_owned()],
                )
            }
            ReadError::NotFound { what } => ProblemDoc::new(
                "not-found",
                "Not found".to_owned(),
                404,
                format!("no {what} with this reference, and the index is complete"),
                Vec::new(),
            ),
            // The engine's text can hold bytes of the filter or of the record: the document names the step only.
            ReadError::Row { .. } | ReadError::Store(_) => ProblemDoc::new(
                "store-unavailable",
                "The store did not answer".to_owned(),
                503,
                "ClickHouse or PostgreSQL did not answer the read".to_owned(),
                vec!["see bigbrotr status".to_owned()],
            ),
        }
    }

    /// The exit code of the CLI: 2 for a request that fails again unchanged, 4 for not found, 1 for a state that a
    /// later retry can pass.
    pub fn exit_code(&self) -> u8 {
        match self {
            ReadError::InvalidFilter { .. }
            | ReadError::CursorFilterMismatch
            | ReadError::QueryTooBroad { .. } => 2,
            ReadError::NotFound { .. } => 4,
            ReadError::IndexIncomplete { .. } | ReadError::Row { .. } => 1,
            ReadError::Store(e) => e.exit_code(),
        }
    }
}

impl From<bigbrotr_store::Error> for ReadError {
    fn from(e: bigbrotr_store::Error) -> ReadError {
        ReadError::Store(e)
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadError::Store(e) => e.fmt(f),
            ReadError::Row { view, detail } => {
                write!(f, "{view} gave a row outside its words: {detail}")
            }
            other => f.write_str(&other.problem().detail),
        }
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ReadError::Store(e) => Some(e),
            _ => None,
        }
    }
}

/// A refused field in the `detail` of the problem.
fn field_text(f: &ProblemField) -> String {
    if f.field.is_empty() {
        f.reason.clone()
    } else {
        format!("{}: {}", f.field, f.reason)
    }
}

/// `YYYY-MM-DD` of a day number, days since 1970-01-01 (the civil calendar of H. Hinnant, "chrono-Compatible
/// Low-Level Date Algorithms").
fn date(days: i32) -> String {
    let z = i64::from(days) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::{Cursor, Filter};

    /// The JSON answer to `command` in docs/spec/api.md#errors.
    fn example(command: &str) -> &'static str {
        let section = include_str!("../../../docs/spec/api.md")
            .split("<a id=\"errors\"></a>")
            .nth(1)
            .unwrap();
        let answer = section.split(command).nth(1).unwrap();
        answer.split("```").next().unwrap()
    }

    // Property: the problem of a refused filter is the document of the specification, each refused field in `errors`
    // with its name cut at 256 characters, and a problem of another type has no `errors` key. Source of truth: the
    // `invalid-filter` example and the echo rule of docs/spec/api.md#errors.
    #[test]
    fn invalid_filter_errors() {
        let problem = |json: &str| Filter::parse(json.as_bytes()).unwrap_err().problem();
        let documented: ProblemDoc = serde_json::from_str(example(
            "$ curl -s 'http://localhost:7070/v1/events?kinds=70000&limit=501'",
        ))
        .unwrap();
        assert_eq!(
            problem(r#"{"kinds":[70000],"limit":501}"#),
            ProblemDoc {
                request_id: None,
                ..documented
            }
        );

        let long = problem(&format!(r#"{{"{}":1}}"#, "é".repeat(10_000)));
        let (cut, reason) = (
            "é".repeat(256),
            "an unknown field; a tag is # and one letter",
        );
        assert_eq!(long.detail, format!("{cut}: {reason}"));
        assert_eq!(
            long.errors,
            [ProblemField {
                field: cut,
                reason: reason.to_owned()
            }]
        );

        // the whole filter refused: no name before the reason
        let whole = problem("[]");
        assert_eq!(whole.errors.len(), 1);
        assert_eq!(whole.errors[0].field, "");
        assert_eq!(whole.detail, whole.errors[0].reason);

        let page = Cursor::after(
            &Filter::default(),
            crate::cursor::Key {
                at: 1,
                id: bigbrotr_core::EventId([1; 32]),
            },
        );
        let other = Filter {
            kinds: vec![1],
            ..Filter::default()
        };
        let mismatch = page.key(&other).unwrap_err().problem();
        let broad = ReadError::QueryTooBroad {
            budget: Budget::OPERATOR,
            estimate: None,
            fix: vec!["add authors"],
        }
        .problem();
        for (doc, name) in [
            (mismatch, "cursor-filter-mismatch"),
            (broad, "query-too-broad"),
        ] {
            assert_eq!(doc.kind, format!("/docs/problems#{name}"));
            let json: Value = serde_json::to_value(&doc).unwrap();
            assert!(json.get("errors").is_none(), "{json}");
        }
    }

    // Property: the day number of a date gives that date. Source of truth: `date -u -d @<days * 86400> +%F` of
    // GNU date, and the fixtures of docs/spec/api.md (20785 is 2026-11-28).
    #[test]
    fn days_are_dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(20_785), "2026-11-28");
        assert_eq!(date(11_016), "2000-02-29");
        assert_eq!(date(-1), "1969-12-31");
    }
}
