//! `bigbrotr.problem/1` (docs/spec/api.md#errors): one error, the same object in the HTTP body and on the stdout of a
//! failed CLI command with `--json`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

format_word!(ProblemFormat, "bigbrotr.problem/1");

/// An error as RFC 9457 has it, with the fields of its type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProblemDoc {
    pub format: ProblemFormat,
    /// `/docs/problems#<name>`; the name is stable.
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    /// The HTTP status of the error; on the CLI the status the same error has in the API.
    pub status: u16,
    pub detail: String,
    // The fields of a type are absent in a problem of another type.
    /// `query-too-broad`: the request budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Budget")]
    pub budget: Option<Budget>,
    /// `query-too-broad`: what the plan would read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Estimate")]
    pub estimate: Option<Estimate>,
    /// Commands to go on, the most likely first.
    pub fix: Vec<String>,
    /// The `x-request-id` of the HTTP request; absent on the CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub request_id: Option<String>,
}

impl ProblemDoc {
    /// A problem with no field of its type; `name` is the stable name of the type, one of the closed list of
    /// docs/spec/api.md#errors: `/docs/problems#<name>`.
    pub fn new(
        name: &'static str,
        title: String,
        status: u16,
        detail: String,
        fix: Vec<String>,
    ) -> ProblemDoc {
        ProblemDoc {
            format: ProblemFormat::V1,
            kind: format!("/docs/problems#{name}"),
            title,
            status,
            detail,
            budget: None,
            estimate: None,
            fix,
            request_id: None,
        }
    }
}

/// The request budget of docs/spec/api.md#budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Budget {
    pub max_rows_to_read: u64,
    pub max_time_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Estimate {
    pub rows: u64,
    /// The read path the plan chose.
    pub plan: String,
}
