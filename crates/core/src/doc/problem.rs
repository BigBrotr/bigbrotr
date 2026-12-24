//! `bigbrotr.problem/1` (docs/spec/api.md#errors): one error, the same object in the HTTP body and on the stdout of a
//! failed CLI command with `--json`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::present;

format_word!(ProblemFormat, "bigbrotr.problem/1");

macro_rules! problem_types {
    ($($variant:ident = $name:literal, $status:literal;)*) => {
        /// The type of a problem, the closed list of docs/spec/api.md#errors. Each has one HTTP status, so a program
        /// reads the type and never needs the status to tell two cases apart.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ProblemType {
            $($variant,)*
        }

        impl ProblemType {
            pub const ALL: &[ProblemType] = &[$(ProblemType::$variant,)*];

            /// The stable name: `/docs/problems#<name>`.
            pub fn name(self) -> &'static str {
                match self {
                    $(ProblemType::$variant => $name,)*
                }
            }

            pub fn status(self) -> u16 {
                match self {
                    $(ProblemType::$variant => $status,)*
                }
            }
        }
    };
}

problem_types! {
    InvalidFilter = "invalid-filter", 400;
    CutNotKept = "cut-not-kept", 422;
    ArrivalNotKept = "arrival-not-kept", 422;
    SearchUnavailable = "search-unavailable", 422;
    CursorFilterMismatch = "cursor-filter-mismatch", 400;
    TokenRequired = "token-required", 401;
    TokenScope = "token-scope", 403;
    NotFound = "not-found", 404;
    BodyTooLarge = "body-too-large", 413;
    QueryTooBroad = "query-too-broad", 422;
    RateLimited = "rate-limited", 429;
    IndexIncomplete = "index-incomplete", 503;
    SearchBuilding = "search-building", 503;
    RankUnavailable = "rank-unavailable", 503;
    StatisticsUnavailable = "statistics-unavailable", 503;
    Busy = "busy", 503;
    StoreUnavailable = "store-unavailable", 503;
    StoreRefused = "store-refused", 503;
    Usage = "usage", 400;
    Config = "config", 400;
    Unbuilt = "unbuilt", 501;
    RelayUrl = "relay-url", 400;
    EngineUrl = "engine-url", 400;
    NotApplicable = "not-applicable", 400;
    BlockedAddress = "blocked-address", 400;
    StorePrivilege = "store-privilege", 403;
    CollectLocked = "collect-locked", 503;
    CensusLocked = "census-locked", 503;
    CollectFenced = "collect-fenced", 503;
    EpochInFlight = "epoch-in-flight", 503;
    ImportStopped = "import-stopped", 503;
    SchemaMismatch = "schema-mismatch", 409;
    SchemaLocked = "schema-locked", 503;
    SchemaLost = "schema-lost", 503;
    CensusLockLost = "census-lock-lost", 503;
    NoStatus = "no-status", 503;
    StatusRow = "status-row", 500;
    RelayUnreachable = "relay-unreachable", 503;
    RelayTimeout = "relay-timeout", 504;
    RelayRefused = "relay-refused", 429;
    HostPaused = "host-paused", 429;
    ProbeLimit = "probe-limit", 429;
    Interrupted = "interrupted", 499;
    NoBackupTarget = "no-backup-target", 400;
    BackupRefused = "backup-refused", 400;
    RestoreRefused = "restore-refused", 400;
    ExportRefused = "export-refused", 400;
    ImportRefused = "import-refused", 400;
    PruneRefused = "prune-refused", 400;
    RefetchRefused = "refetch-refused", 400;
    MigrateRefused = "migrate-refused", 400;
    UpgradeRefused = "upgrade-refused", 400;
    SqlRefused = "sql-refused", 400;
    BackupFailed = "backup-failed", 503;
    ReleaseUnavailable = "release-unavailable", 503;
    ExportFailed = "export-failed", 503;
    PruneRunning = "prune-running", 409;
    RebuildRunning = "rebuild-running", 409;
    PruneNoRoom = "prune-no-room", 507;
    CollectNotStopped = "collect-not-stopped", 503;
    SqlFailed = "sql-failed", 422;
    SqlOutFailed = "sql-out-failed", 507;
    Internal = "internal", 500;
}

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
    /// `not-found`: what does not exist.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Sought")]
    pub what: Option<Sought>,
    /// `invalid-filter`: one entry per refused field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ProblemField>,
    /// `query-too-broad`: the request budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Budget")]
    pub budget: Option<Budget>,
    /// `query-too-broad`: what the plan would read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Estimate")]
    pub estimate: Option<Estimate>,
    /// `query-too-broad`: the oldest `since` that fits; `null` when no estimate says one.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Option<Fits>")]
    pub fits: Option<Option<Fits>>,
    /// `cut-not-kept`: the insert day that was asked for, `YYYY-MM-DD`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "String")]
    pub as_of: Option<String>,
    /// `cut-not-kept`: the insert days that can be asked; `null` for a question that keeps only its last state.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Option<AvailableDays>")]
    pub available: Option<Option<AvailableDays>>,
    /// `cut-not-kept`: the number of the SQL recipe of docs/spec/api.md#sql-recipes that gives the number at a cut from
    /// the record.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u8")]
    pub recipe: Option<u8>,
    /// `cut-not-kept` of a question with no such recipe: the section of its table, `statistics.md#<anchor>`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "String")]
    pub methods: Option<String>,
    /// `store-unavailable`: the engine that does not answer, `clickhouse` or `postgres`; absent when the engine
    /// refused the login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub engine: Option<String>,
    /// `store-unavailable`: where the engine was looked for, as its URL gives it, with no user and no password; absent
    /// when it was lost after the first connection, and in an answer of the API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub address: Option<String>,
    /// `token-scope`: the scope that the resource needs.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "String")]
    pub needs: Option<String>,
    /// `rate-limited`: the quota that is used.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Quota")]
    pub quota: Option<Quota>,
    /// `search-building`: the share of the text index that is built, 0 to 100.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u8")]
    pub progress: Option<u8>,
    /// The seconds after which the same request can pass; the value of `Retry-After` over HTTP.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u32")]
    pub retry_after_s: Option<u32>,
    /// Commands to go on, the most likely first.
    pub fix: Vec<String>,
    /// The `x-request-id` of the HTTP request; absent on the CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub request_id: Option<String>,
}

impl ProblemDoc {
    /// A problem with no field of its type.
    pub fn new(kind: ProblemType, title: String, detail: String, fix: Vec<String>) -> ProblemDoc {
        ProblemDoc {
            format: ProblemFormat::V1,
            kind: format!("/docs/problems#{}", kind.name()),
            title,
            status: kind.status(),
            detail,
            what: None,
            errors: Vec::new(),
            budget: None,
            estimate: None,
            fits: None,
            as_of: None,
            available: None,
            recipe: None,
            methods: None,
            engine: None,
            address: None,
            needs: None,
            quota: None,
            progress: None,
            retry_after_s: None,
            fix,
            request_id: None,
        }
    }

    /// `not-found`: `what` does not exist, and the index that says so is complete.
    pub fn not_found(what: Sought, title: String, detail: String, fix: Vec<String>) -> ProblemDoc {
        ProblemDoc {
            what: Some(what),
            ..ProblemDoc::new(ProblemType::NotFound, title, detail, fix)
        }
    }

    /// `cursor-filter-mismatch` of a list of the CLI: a `--cursor` that no page of this list printed.
    pub fn cursor_of_another_list() -> ProblemDoc {
        ProblemDoc::new(
            ProblemType::CursorFilterMismatch,
            "the cursor is not one of this list".into(),
            "a cursor holds the filter of its list: give the filters of the page that printed it"
                .into(),
            vec!["run the command again without --cursor".into()],
        )
    }

    /// Whether the problem has the type `kind`.
    pub fn is(&self, kind: ProblemType) -> bool {
        self.kind.strip_prefix("/docs/problems#") == Some(kind.name())
    }

    /// `cut-not-kept`: a well-formed request for the insert day `as_of`, at which this installation cannot answer.
    /// `available` is `None` for a question that keeps only its last state; `ask` is the first fix, the request that
    /// gets an answer in the words of the surface.
    pub fn cut_not_kept(
        as_of: String,
        available: Option<AvailableDays>,
        ask: String,
        instead: Instead,
    ) -> ProblemDoc {
        let detail = match &available {
            Some(days) => {
                let ends = match days.month_ends.as_slice() {
                    [] => String::new(),
                    [end] => format!(", and {end}"),
                    [first, .., last] => {
                        format!(", and the last day of each month from {first} to {last}")
                    }
                };
                format!(
                    "as_of {as_of} is no insert day that this question keeps: it keeps {} to {}{ends}",
                    days.from, days.to
                )
            }
            None => format!(
                "this question keeps only its last state, so it has no answer as of {as_of}"
            ),
        };
        let (recipe, methods, other) = match instead {
            Instead::Recipe(n) => (
                Some(n),
                None,
                format!("SQL recipe {n} gives the number at a cut from the record"),
            ),
            Instead::Methods(section) => (
                None,
                Some(section.to_owned()),
                format!("{section} says what the table keeps"),
            ),
        };
        ProblemDoc {
            as_of: Some(as_of),
            available: Some(available),
            recipe,
            methods,
            ..ProblemDoc::new(
                ProblemType::CutNotKept,
                "This installation cannot answer at that cut".to_owned(),
                detail,
                vec![ask, other],
            )
        }
    }
}

/// What gives the number at a cut that a question does not keep (docs/spec/api.md#cut, "Where it is not").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instead {
    /// The number of the SQL recipe that computes it from the record.
    Recipe(u8),
    /// No recipe: the section of the table, `statistics.md#<anchor>`.
    Methods(&'static str),
}

/// The quota that a refused request used (docs/spec/api.md#errors).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Quota {
    /// Of the token.
    Token,
    /// Of the address of an anonymous reader.
    Address,
    /// Of all anonymous readers together.
    Global,
}

/// What a request looked for and did not find.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Sought {
    Event,
    Coordinate,
    Author,
    Relay,
    /// A statistics question.
    Question,
    Backup,
    /// A name of the tokens file.
    Token,
    /// A release of BigBrotr, or one of its files.
    Release,
    /// A path of the HTTP surface.
    Route,
}

impl Sought {
    /// The token, which is also the word in a text.
    pub fn as_str(self) -> &'static str {
        match self {
            Sought::Event => "event",
            Sought::Coordinate => "coordinate",
            Sought::Author => "author",
            Sought::Relay => "relay",
            Sought::Question => "question",
            Sought::Backup => "backup",
            Sought::Token => "token",
            Sought::Release => "release",
            Sought::Route => "route",
        }
    }
}

/// The insert days that `as_of` takes for the tables of a question: every day from `from` to `to`, and each of
/// `month_ends`, the last days of the insert months that are rolled up (docs/spec/api.md#cut).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AvailableDays {
    /// `YYYY-MM-DD`, as every day here.
    pub from: String,
    /// The newest day that can be asked.
    pub to: String,
    /// Oldest first; empty while no insert month is rolled up.
    pub month_ends: Vec<String>,
}

/// An error echoes input only as a JSON string cut at this many characters (docs/spec/api.md#errors).
const ECHO_CHARS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProblemField {
    /// The name of the parameter, `#t` for a tag; empty when the whole filter is refused.
    pub field: String,
    /// Why it is refused; never the value.
    pub reason: String,
}

impl ProblemField {
    /// `field` is input, as an unknown name can be any text: it is cut. `reason` is not.
    pub fn new(field: &str, reason: String) -> ProblemField {
        ProblemField {
            field: field.chars().take(ECHO_CHARS).collect(),
            reason,
        }
    }
}

/// The request budget of docs/spec/api.md#budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Budget {
    pub max_rows_to_read: u64,
    pub max_time_ms: u64,
}

/// The same request with a later `since`, inside the budget as the estimate says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Fits {
    /// Unix seconds.
    pub since: u64,
    /// Always true: the read itself can still take more.
    pub estimate: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Estimate {
    pub rows: u64,
    /// The read path the plan chose.
    pub plan: String,
}
