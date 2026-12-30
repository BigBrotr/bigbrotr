//! `bigbrotr.problem/1` (docs/spec/api.md#errors): one error, the same object in the HTTP body and on the stdout of a
//! failed CLI command with `--json`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::cut::METHODS;
use super::{FailedTable, FirstCount, RankOver, RankRun, RankSurface, present};
use crate::visible_json;

format_word!(ProblemFormat, "bigbrotr.problem/1");

macro_rules! problem_types {
    ($($variant:ident = $name:literal, $status:literal, $when:literal, $next:literal;)*) => {
        /// The type of a problem, the closed list of docs/spec/api.md#errors. Each has one HTTP status, so a program
        /// reads the type and never needs the status to tell two cases apart.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd)]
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

            /// The `type` of its problem.
            pub fn uri(self) -> String {
                format!("/docs/problems#{}", self.name())
            }

            /// Whether only a command answers with it, never a route.
            pub fn is_of_commands(self) -> bool {
                use ProblemType::{Internal, NoStatus, StatusRow, Usage};
                // the list has the types of the routes first
                self >= Usage && !matches!(self, Internal | NoStatus | StatusRow)
            }

            /// When a reader gets it, for the page of the types. A word between backquotes is code.
            pub fn when(self) -> &'static str {
                match self {
                    $(ProblemType::$variant => $when,)*
                }
            }

            /// What the reader does then, in the same form.
            pub fn next(self) -> &'static str {
                match self {
                    $(ProblemType::$variant => $next,)*
                }
            }
        }
    };
}

problem_types! {
    InvalidFilter = "invalid-filter", 400,
        "A parameter or a field of the filter is unknown, not in its form or over its limit; `errors` names each one.",
        "Fix the fields that `errors` shows.";
    CutNotKept = "cut-not-kept", 422,
        "This installation cannot answer the question at that cut: `as_of` is outside the days that it keeps, or the question keeps only its last state.",
        "Ask for a day of `available`, or leave out `as_of`.";
    ArrivalNotKept = "arrival-not-kept", 422,
        "The walk by arrival no longer goes back to the position of the cursor or of `arrived_since`; the record still holds these events.",
        "Run `bigbrotr export`, then walk with no cursor from the day after `as_of` in its `MANIFEST.json`.";
    SearchUnavailable = "search-unavailable", 422,
        "The text search is off here, or the search text gives no word.",
        "Search by author, kind or tag.";
    CursorFilterMismatch = "cursor-filter-mismatch", 400,
        "The cursor comes from another filter, or from a cut of a statistic that is no longer kept.",
        "Start again without the cursor.";
    TokenRequired = "token-required", 401,
        "The request has no valid token, and this mode or this resource needs one.",
        "Send `Authorization: Bearer <token>`, or log in at `/login`.";
    TokenScope = "token-scope", 403,
        "The token has the scope `read`, and an operator resource needs the scope that `needs` names.",
        "Use a token with that scope.";
    RestrictedKind = "restricted-kind", 401,
        "The coordinate names a restricted kind (`restricted_kind`): a private message, a gift wrap or the data of an application. A public installation shows its events only with a token, and says so whether one is stored or not.",
        "Send `Authorization: Bearer <token>`, or log in at `/login`.";
    NotFound = "not-found", 404,
        "Nothing has this name, and the index is complete; `what` says what is absent. For an id without a token on a public installation: nothing has it, or an event of a kind that is shown only with a token.",
        "Check the identifier.";
    BodyTooLarge = "body-too-large", 413,
        "The body of the request is over 64 KiB.",
        "Split the filter.";
    QueryTooBroad = "query-too-broad", 422,
        "The request needs more rows, time or memory than one request has; `detail` says which.",
        "Narrow the filter, or use SQL for scans.";
    RateLimited = "rate-limited", 429,
        "A quota is used; `quota` says whose.",
        "Wait for `retry_after_s`.";
    IndexIncomplete = "index-incomplete", 503,
        "The identifier was not found while a lookup table is rebuilt, so it can still exist.",
        "Wait for `retry_after_s`.";
    SearchBuilding = "search-building", 503,
        "The text index is still built.",
        "Wait for `retry_after_s`.";
    RankUnavailable = "rank-unavailable", 503,
        "No ranking can be given yet; `state` says why.",
        "Wait for `retry_after_s`.";
    StatisticsUnavailable = "statistics-unavailable", 503,
        "No day is counted yet for this question; `first_count` says when, and what answers until then.",
        "Wait for `retry_after_s`.";
    Busy = "busy", 503,
        "Too many reads of this class of readers run or wait.",
        "Wait for `retry_after_s`.";
    StoreUnavailable = "store-unavailable", 503,
        "ClickHouse or PostgreSQL does not answer.",
        "Ask again in a minute; `/v1/status` and `bigbrotr doctor` say why.";
    StoreRefused = "store-refused", 503,
        "ClickHouse or PostgreSQL answered with an error of its own: over a limit that all reads share, a full disk, a missing table; `detail` says which.",
        "Ask again later.";
    Usage = "usage", 400,
        "The command cannot run with these arguments.",
        "Read `--help` of the command.";
    Config = "config", 400,
        "The command cannot run with this `bigbrotr.toml`.",
        "Run `bigbrotr config check`.";
    RelayUrl = "relay-url", 400,
        "The text is not a relay URL that the URL rules accept.",
        "Write it as `wss://host`.";
    EngineUrl = "engine-url", 400,
        "The URL of an engine is missing or is not in its form.",
        "Set it in the environment of the command.";
    NotApplicable = "not-applicable", 400,
        "This build does not dial the network of the relay.",
        "Name a relay of another network.";
    BlockedAddress = "blocked-address", 400,
        "The dial guard refuses the address of the host.",
        "Name a host with a public address.";
    StorePrivilege = "store-privilege", 403,
        "ClickHouse refuses the statement for a missing grant.",
        "Run `bigbrotr doctor`: it names the grant.";
    CollectLocked = "collect-locked", 503,
        "Another process holds the lock of collect.",
        "Stop the other process.";
    CensusLocked = "census-locked", 503,
        "Another process holds the lock of census.",
        "Stop the other process.";
    CollectFenced = "collect-fenced", 503,
        "A newer collect has taken over, so this one writes nothing.",
        "Stop the older process.";
    EpochInFlight = "epoch-in-flight", 503,
        "A batch without its acknowledgement stops this write.",
        "Run the command again in a minute.";
    ImportStopped = "import-stopped", 503,
        "The run of an import writes nothing more; `detail` says why.",
        "Run the same command again: it goes on after its last block.";
    SchemaMismatch = "schema-mismatch", 409,
        "The schema of the engines and the migrations of this binary differ.",
        "Run `bigbrotr migrate`, or use the binary of this schema.";
    SchemaLocked = "schema-locked", 503,
        "A migration holds the schema lock.",
        "Wait for its end.";
    SchemaLost = "schema-lost", 503,
        "The process lost the schema lock.",
        "Start the role again.";
    CensusLockLost = "census-lock-lost", 503,
        "The census lost its lock.",
        "Start the role again.";
    NoStatus = "no-status", 503,
        "The role that writes the numbers of the status has written none, and does not run or has run for 2 min.",
        "Start it, or read its log: `fix` has both commands.";
    StatusRow = "status-row", 500,
        "A status row cannot be read.",
        "Read the logs of the role that writes it.";
    ServeUnavailable = "serve-unavailable", 503,
        "serve does not answer where the login link would lead, or another program has its port.",
        "Start it: `docker compose up -d --no-recreate serve`.";
    RelayUnreachable = "relay-unreachable", 503,
        "The relay was not reached, or gave no answer to measure.",
        "Try again later.";
    RelayTimeout = "relay-timeout", 504,
        "The relay did not answer in time.",
        "Try again later.";
    RelayRefused = "relay-refused", 429,
        "The relay refused this installation.",
        "Wait before the next check.";
    HostPaused = "host-paused", 429,
        "The host of the relay is paused after a refusal.",
        "Wait for the end of the pause.";
    ProbeLimit = "probe-limit", 429,
        "The new connections that all roles share are used.",
        "Wait until the next one is there.";
    Interrupted = "interrupted", 499,
        "The command was stopped from the keyboard.",
        "Run it again.";
    NoBackupTarget = "no-backup-target", 400,
        "The command needs a backup target, and `.env` names none.",
        "Set `BIGBROTR_BACKUP_URL`.";
    BackupRefused = "backup-refused", 400,
        "The backup command refuses its input.",
        "Change what `fix` names.";
    RestoreRefused = "restore-refused", 400,
        "The restore refuses its input.",
        "Change what `fix` names.";
    ExportRefused = "export-refused", 400,
        "The export refuses its input.",
        "Change what `fix` names.";
    ImportRefused = "import-refused", 400,
        "The import refuses its input.",
        "Change what `fix` names.";
    PruneRefused = "prune-refused", 400,
        "The prune refuses its input.",
        "Change what `fix` names.";
    RefetchRefused = "refetch-refused", 400,
        "The refetch refuses its input.",
        "Change what `fix` names.";
    MigrateRefused = "migrate-refused", 400,
        "The migration refuses its input.",
        "Change what `fix` names.";
    UpgradeRefused = "upgrade-refused", 400,
        "The installation cannot take that release, or a file of it is not the one that it must be. Nothing was changed.",
        "Change what `fix` names.";
    SqlRefused = "sql-refused", 400,
        "The SQL command refuses its input.",
        "Change what `fix` names.";
    BackupFailed = "backup-failed", 503,
        "A backup did not complete.",
        "Run `bigbrotr backup run` again.";
    RestoreFailed = "restore-failed", 503,
        "A restore did not complete.",
        "Do what `fix` names.";
    ReleaseUnavailable = "release-unavailable", 503,
        "GitHub did not give the list of the releases or a file of one.",
        "Try again later.";
    ExportFailed = "export-failed", 503,
        "An export did not complete.",
        "Run the same command again.";
    PruneRunning = "prune-running", 409,
        "Another process runs a prune.",
        "Wait for its end.";
    RebuildRunning = "rebuild-running", 409,
        "Another process runs a rebuild.",
        "Wait for its end.";
    PruneNoRoom = "prune-no-room", 507,
        "The disk has no room for the next partition of a prune.",
        "Free some space.";
    CollectNotStopped = "collect-not-stopped", 503,
        "A prune waited and the writer that `detail` names did not stop.",
        "Stop that writer, then run the prune again.";
    SqlFailed = "sql-failed", 422,
        "ClickHouse refused the statement or stopped it.",
        "Read `detail`.";
    SqlOutFailed = "sql-out-failed", 507,
        "The rows of the statement could not be written.",
        "Check the space and the rights of the output.";
    Internal = "internal", 500,
        "A fault of the program.",
        "Read its logs for this request id.";
}

/// An error as RFC 9457 has it, with the fields of its type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProblemDoc {
    pub format: ProblemFormat,
    /// `/docs/problems#<name>`; the name is stable.
    #[serde(rename = "type")]
    pub kind: String,
    /// What the type of the error means, for people.
    pub title: String,
    /// The HTTP status of the error; on the CLI the status the same error has in the API.
    pub status: u16,
    /// What happened here, for people.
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
    // docs/spec/api.md#sql-recipes.
    /// `cut-not-kept`: the number of the SQL recipe that gives the number at a cut from the record.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u8")]
    pub recipe: Option<u8>,
    /// `cut-not-kept` of a question with no such recipe: the path of the block that says how it is counted.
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
    /// `statistics-unavailable`, `rank-unavailable`: with no counted day, when the first one is counted.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "FirstCount")]
    pub first_count: Option<FirstCount>,
    // docs/spec/api.md#errors.
    /// `index-incomplete`: the insert days whose rows are written again, `YYYY-MM-DD`; `[]` for a whole table.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Vec<String>")]
    pub insert_days: Option<Vec<String>>,
    /// `index-incomplete`, `search-building`: how much of the table or of the text index is built, 0 to 100.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "u8")]
    pub progress: Option<u8>,
    /// `rank-unavailable`: why there is no ranking, `no_converged_run`, `failed`, `over_memory_bound` or
    /// `computed_anew`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "RankSurface")]
    pub state: Option<RankSurface>,
    /// `rank-unavailable`: the newest run, which did not converge or lost its keys; `null` before the first.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "Option<RankRun>")]
    pub last: Option<Option<RankRun>>,
    /// `rank-unavailable` with `over_memory_bound`: the graph that does not fit.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "RankOver")]
    pub over: Option<RankOver>,
    /// `rank-unavailable` with `failed`: the run that failed, or that waits for a table that did.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schemars(with = "FailedTable")]
    pub failed: Option<Box<FailedTable>>,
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

/// The wait of `index-incomplete`: a marked day takes seconds, a month of a whole table some minutes.
const INDEX_RETRY_S: u32 = 60;
/// The wait of `busy`: about the time that one anonymous statement may take.
const BUSY_RETRY_S: u32 = 5;

impl ProblemDoc {
    /// A problem with no field of its type.
    pub fn new(kind: ProblemType, title: String, detail: String, fix: Vec<String>) -> ProblemDoc {
        ProblemDoc {
            format: ProblemFormat::V1,
            kind: kind.uri(),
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
            first_count: None,
            insert_days: None,
            progress: None,
            state: None,
            last: None,
            over: None,
            failed: None,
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

    /// `index-incomplete`: a table that finds events is written again, whole or for `insert_days`, and `progress` percent
    /// of it is there.
    pub fn index_incomplete(
        title: String,
        detail: String,
        fix: Vec<String>,
        insert_days: Vec<String>,
        progress: u8,
    ) -> ProblemDoc {
        ProblemDoc {
            insert_days: Some(insert_days),
            progress: Some(progress),
            retry_after_s: Some(INDEX_RETRY_S),
            ..ProblemDoc::new(ProblemType::IndexIncomplete, title, detail, fix)
        }
    }

    /// `busy`: as many reads run at once as may.
    pub fn busy(title: String, detail: String, fix: Vec<String>) -> ProblemDoc {
        ProblemDoc {
            retry_after_s: Some(BUSY_RETRY_S),
            ..ProblemDoc::new(ProblemType::Busy, title, detail, fix)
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
                "this question is not kept per insert day: it keeps only its last state, so it has no answer as of {as_of}"
            ),
        };
        let (recipe, methods, other) = match instead {
            Instead::Recipe(n) => (
                Some(n),
                None,
                format!("SQL recipe {n} gives the number at a cut from the record"),
            ),
            Instead::Methods(block) => {
                let path = format!("{METHODS}#{block}");
                let says = format!("{path} says what the question keeps");
                (None, Some(path), says)
            }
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
    /// No recipe: the block of the page "How it is counted", by the word of its question.
    Methods(&'static str),
}

// docs/spec/api.md#errors.
/// The quota that a refused request used. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Quota {
    /// Of the token.
    Token,
    /// Of the address of an anonymous reader.
    Address,
    /// Of all anonymous readers together.
    Global,
    /// The requests of this kind at once, those of all callers together.
    Busy,
}

/// What a request looked for and did not find. An open list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Sought {
    Event,
    Coordinate,
    Author,
    Relay,
    /// A version of the NIP-11 document of a relay.
    #[serde(rename = "nip11")]
    Nip11,
    /// A statistics question.
    Question,
    /// The ranking of an installation with no `[rank] seeds`.
    Ranking,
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
            Sought::Nip11 => "nip11",
            Sought::Question => "question",
            Sought::Ranking => "ranking",
            Sought::Backup => "backup",
            Sought::Token => "token",
            Sought::Release => "release",
            Sought::Route => "route",
        }
    }
}

// docs/spec/api.md#cut.
/// The insert days that `as_of` takes for the tables of a question: every day from `from` to `to`, and each of
/// `month_ends`, the last days of the insert months that are rolled up.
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
    /// Why it is refused, a whole clause. It begins with the value, when that is short and can be no secret, else "it" is
    /// the field.
    pub reason: String,
}

impl ProblemField {
    /// `field` is input, as an unknown name can be any text: it is cut. `reason` is not; "not a day 2026-11-28" reads as
    /// "it is not a day 2026-11-28".
    pub fn new(field: &str, reason: String) -> ProblemField {
        let is_open = reason.starts_with("not ");
        ProblemField {
            field: field.chars().take(ECHO_CHARS).collect(),
            reason: if is_open {
                format!("it is {reason}")
            } else {
                reason
            },
        }
    }

    /// `value` of `field` is refused with `reason`: "not a day 2026-11-28" reads as `"today" is not a day 2026-11-28`.
    pub fn of(field: &str, value: &str, reason: &str) -> ProblemField {
        let said = match quoted(value) {
            Some(value) if reason.starts_with("not ") => format!("{value} is {reason}"),
            Some(value) => format!("{value}: {reason}"),
            None => reason.to_owned(),
        };
        ProblemField::new(field, said)
    }
}

/// The longest value that an error shows, in characters.
const QUOTED_CHARS: usize = 40;
/// So many hex digits in a row can be a part of a key.
const KEY_DIGITS: usize = 16;

/// `value` as a JSON string, for an error to show; `None` for one that is empty, long, or can hold a secret: a key, an
/// address with a user or with a path.
pub fn quoted(value: &str) -> Option<String> {
    let mut run = 0;
    let lower = value.to_ascii_lowercase();
    let has_key = lower.contains("nsec")
        || value.bytes().any(|b| {
            run = if b.is_ascii_hexdigit() { run + 1 } else { 0 };
            run >= KEY_DIGITS
        });
    let is_address = value.contains('@')
        || ["://", "%2f"].iter().any(|slash| lower.contains(slash))
        || value.contains('.') && value.contains('/');
    let is_short = !value.is_empty() && value.chars().count() <= QUOTED_CHARS;
    (is_short && !has_key && !is_address)
        .then(|| visible_json(&serde_json::Value::from(value).to_string()))
}

// docs/spec/api.md#budget.
/// What one request may read and how long it may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Budget {
    /// The most rows that one request may read.
    pub max_rows_to_read: u64,
    /// The longest time that one request may take, in milliseconds.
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
    /// The rows that the read would take, an estimate.
    pub rows: u64,
    /// The read path the plan chose.
    pub plan: String,
}
