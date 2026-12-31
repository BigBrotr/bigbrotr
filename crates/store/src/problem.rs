//! The problem document and the exit code of each store error (docs/spec/api.md#errors, docs/spec/cli.md#errors): one
//! answer for every command, role and check that meets it.

use bigbrotr_core::doc::{FailedWhy, ProblemDoc, ProblemType, Sought};
use bigbrotr_core::service::Service;

use crate::migrations::OTHER_SCHEMA;
use crate::ops::APPLY;
use crate::ops::backup::list::NOT_ITS_CURSOR;
use crate::reach::{self, Unreachable};
use crate::{Engine, Error};

/// The way back from a release that refuses the record: nothing of the record was changed.
pub(crate) const OLD_RELEASE: &str = "put back the compose.yaml that ran before, which upgrade keeps as compose.yaml.<version>, then: \
                           bigbrotr config env && docker compose up -d";

impl Error {
    /// The exit code of docs/spec/cli.md#exit-codes: 2 for configuration, schema, a refused login and a missing grant,
    /// which fail again without a change; 1 for an engine, 3 for a schema behind this binary, as `doctor` exits on it,
    /// 4 for a backup that is not there, 130 for Ctrl-C.
    pub fn exit_code(&self) -> u8 {
        match self {
            Error::ClickHouse { source, .. } => {
                let text = source.to_string();
                1 + u8::from(login_refused(&text) || grant_missing(&text))
            }
            Error::Postgres { .. } => 1 + u8::from(postgres_login_refused(self)),
            Error::Url { .. }
            | Error::Changed { .. }
            | Error::OtherRights
            | Error::Newer { .. }
            | Error::NoBackupTarget
            | Error::BackupRefused { .. }
            | Error::RestoreRefused { .. }
            | Error::PruneRefused { .. }
            | Error::MigrateRefused { .. }
            | Error::SqlRefused { .. } => 2,
            Error::Unreachable(_)
            | Error::CollectLocked
            | Error::CollectFenced
            | Error::CensusLocked
            | Error::Import { .. }
            | Error::NoRelay { .. }
            | Error::DiskSync { .. }
            | Error::NotSynced { .. }
            | Error::Timeout { .. }
            | Error::EpochInFlight { .. }
            | Error::BackupFailed { .. }
            | Error::RestoreFailed { .. }
            | Error::PruneRunning { .. }
            | Error::PruneNoRoom { .. }
            | Error::PruneIndexIncomplete { .. }
            | Error::CollectNotStopped { .. }
            | Error::ChainHeld { .. }
            | Error::NotDeleted { .. }
            | Error::SchemaHeld { .. }
            | Error::NoOkFinalRow { .. }
            | Error::ProvenanceOffRow { .. }
            | Error::LocatorRows { .. }
            | Error::SecretNamed { .. }
            | Error::SqlFailed { .. }
            | Error::SqlOutFailed { .. } => 1,
            Error::Behind { .. } => 3,
            Error::BackupNotFound { .. } => 4,
            Error::Interrupted { .. } => 130,
        }
    }

    /// The record is of another build: no command brings it to this one.
    pub fn of_another_record(&self) -> bool {
        matches!(self, Error::Changed { .. } | Error::Newer { .. })
    }

    /// ClickHouse refused the user or the password.
    pub fn refuses_login(&self) -> bool {
        matches!(self, Error::ClickHouse { source, .. } if login_refused(&source.to_string()))
    }

    /// Why a job failed on this error, in words for every reader: the text of an engine can quote a row, a path or a size
    /// of the host, so only its name and its code are in them (docs/spec/statistics.md#failed).
    pub fn why_failed(&self) -> (FailedWhy, String) {
        let code = match self {
            Error::Postgres { source, .. } => source.as_db_error().map(|db| db.code().code()),
            _ => None,
        };
        let text = match self {
            Error::ClickHouse { source, .. } => source.to_string(),
            _ => String::new(),
        };
        let is = |names: &[&str]| names.iter().any(|name| text.contains(name));
        let why = if self.is_over_memory()
            || is(&["(MEMORY_LIMIT_EXCEEDED)"])
            || code == Some("53200")
        {
            FailedWhy::Memory
        } else if is(&["(NOT_ENOUGH_SPACE)", "No space left on device"]) || code == Some("53100") {
            FailedWhy::Space
        } else if is(&["(TIMEOUT_EXCEEDED)", "(TOO_SLOW)"]) || code == Some("57014") {
            FailedWhy::Time
        } else {
            FailedWhy::Other
        };
        let reason = why.reason().map_or_else(
            || {
                let name = code.map(|code| format!("SQLSTATE {code}"));
                let name = name.or_else(|| refusal(&text));
                let name = name.map_or_else(String::new, |name| format!(" ({name})"));
                format!("{}{name}", self.problem().title)
            },
            str::to_owned,
        );
        (why, reason)
    }

    /// The problem that a command prints for this error, with its ways forward, the most likely first.
    pub fn problem(&self) -> ProblemDoc {
        let (kind, title, fix): (_, &str, &str) = match self {
            Error::Url { .. } => (
                ProblemType::EngineUrl,
                "an engine URL cannot be read",
                "check BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL",
            ),
            Error::Unreachable(u) => return unreachable(u),
            Error::ClickHouse { at, source } => return self.clickhouse(at, source),
            Error::Postgres { at, source } => return self.postgres(at, source),
            Error::Timeout { .. } => return silent(Engine::Postgres, self.to_string()),
            Error::ChainHeld { form, .. } => {
                return ProblemDoc::new(
                    ProblemType::StoreUnavailable,
                    "an insert of an earlier process still runs in ClickHouse".into(),
                    self.to_string(),
                    vec![
                        format!(
                            "docker compose exec clickhouse clickhouse-client --user admin --ask-password -q \"SELECT \
                             user, elapsed, query_kind FROM system.processes WHERE startsWith(query_id, '{form}:')\""
                        ),
                        "when it does not end: docker compose restart clickhouse".into(),
                        "run the same command again when that query has ended".into(),
                    ],
                );
            }
            // The engine numbers its changes right from its start on.
            Error::NotDeleted { .. } => {
                return ProblemDoc::new(
                    ProblemType::StoreUnavailable,
                    "ClickHouse did not delete the rows".into(),
                    self.to_string(),
                    vec![
                        "docker compose restart clickhouse".into(),
                        "run the same command again: the prune goes on where it stopped".into(),
                    ],
                );
            }
            Error::DiskSync { .. } => (
                ProblemType::StoreUnavailable,
                "the disk of the data did not take the rows",
                "sudo dmesg --level err,warn | tail -20",
            ),
            // `migrate`, which runs before the roles, sets the tables to what it finds.
            Error::NotSynced { .. } => (
                ProblemType::StoreUnavailable,
                "the rows of this process would not be safe on the disk",
                APPLY,
            ),
            Error::CollectLocked => (
                ProblemType::CollectLocked,
                "another collect holds this database",
                "docker compose ps -a collect",
            ),
            // Compose starts collect again, and that start loads a new dedupe map (docs/spec/collect.md#collect-fence).
            Error::CollectFenced => (
                ProblemType::CollectFenced,
                "collect lost its lock session while a prune or another collect changed the database",
                "docker compose ps -a collect",
            ),
            Error::CensusLocked => (
                ProblemType::CensusLocked,
                "another census holds this database",
                "docker compose ps -a census",
            ),
            // The same `import` again goes on from the checkpoint of its job row (docs/spec/collect.md#prune-pause,
            // step 3).
            Error::Import { .. } => (
                ProblemType::ImportStopped,
                "the import writes nothing more",
                "run the same import again: it writes only missing rows",
            ),
            Error::EpochInFlight { .. } => (
                ProblemType::EpochInFlight,
                "an epoch of collect is still in flight",
                "run bigbrotr doctor again; if the same epoch stays in flight: docker compose logs collect --tail 50",
            ),
            Error::NoRelay { .. } => (
                ProblemType::Internal,
                "an epoch cites a relay that the registry does not hold",
                "bigbrotr doctor",
            ),
            Error::NoOkFinalRow { .. } => (
                ProblemType::Internal,
                "an epoch holds a transition or a retention row without the ok final row of its session",
                "docker compose logs collect --tail 50",
            ),
            Error::ProvenanceOffRow { .. } => (
                ProblemType::Internal,
                "an epoch with provenance off holds sightings or samples",
                "docker compose logs collect --tail 50",
            ),
            Error::LocatorRows { .. } => (
                ProblemType::Internal,
                "stored bodies of a cut epoch or block have no locator row",
                "bigbrotr doctor",
            ),
            Error::SecretNamed { .. } => (
                ProblemType::Internal,
                "an event of this installation names a relay by a secret path",
                "docker compose logs census maintain --tail 50",
            ),
            Error::Behind { .. } => (
                ProblemType::SchemaMismatch,
                OTHER_SCHEMA,
                "bigbrotr migrate",
            ),
            Error::OtherRights => (ProblemType::SchemaMismatch, OTHER_SCHEMA, APPLY),
            Error::Changed { .. } | Error::Newer { .. } => (
                ProblemType::SchemaMismatch,
                "this release cannot use the record of this installation",
                OLD_RELEASE,
            ),
            Error::BackupRefused { reason, .. } if reason == NOT_ITS_CURSOR => {
                return ProblemDoc::cursor_of_another_list();
            }
            Error::NoBackupTarget => {
                return ProblemDoc::new(
                    ProblemType::NoBackupTarget,
                    "no backup target is set".into(),
                    self.to_string(),
                    vec![
                        "set BIGBROTR_BACKUP_URL in .env: a folder of another disk (file:///backup) or a bucket \
                         (s3://…)"
                            .into(),
                        APPLY.into(),
                    ],
                );
            }
            Error::BackupRefused { fix, .. } => {
                (ProblemType::BackupRefused, "the backup was refused", fix)
            }
            Error::RestoreRefused { fix, .. } => {
                (ProblemType::RestoreRefused, "the restore was refused", fix)
            }
            Error::BackupFailed { fix, .. } => {
                (ProblemType::BackupFailed, "the backup did not end", fix)
            }
            Error::RestoreFailed { fix, .. } => {
                (ProblemType::RestoreFailed, "the restore did not end", fix)
            }
            Error::BackupNotFound { fix, .. } => {
                return ProblemDoc::not_found(
                    Sought::Backup,
                    "no such backup".into(),
                    self.to_string(),
                    vec![fix.clone()],
                );
            }
            Error::PruneRefused { fix, .. } => (ProblemType::PruneRefused, "prune refused", fix),
            Error::PruneRunning { .. } => (
                ProblemType::PruneRunning,
                "another prune runs on this database",
                "bigbrotr doctor",
            ),
            Error::PruneNoRoom { fix, .. } => (
                ProblemType::PruneNoRoom,
                "the disk has no room for this prune",
                fix,
            ),
            Error::PruneIndexIncomplete { fix, progress, .. } => {
                return ProblemDoc::index_incomplete(
                    "the prune cannot find its events now: a table that it reads is incomplete"
                        .into(),
                    self.to_string(),
                    vec![fix.clone()],
                    *progress,
                );
            }
            Error::CollectNotStopped { fix, .. } => (
                ProblemType::CollectNotStopped,
                "a writer of the record did not stop for the prune",
                fix,
            ),
            Error::SchemaHeld { .. } => (
                ProblemType::SchemaLocked,
                "the old roles still hold the schema lock",
                "wait a few minutes, then: docker compose up -d",
            ),
            Error::MigrateRefused { fix, .. } => {
                (ProblemType::MigrateRefused, "migrate refused", fix)
            }
            Error::SqlFailed { fix, .. } => (ProblemType::SqlFailed, "the statement failed", fix),
            Error::SqlRefused { fix, .. } => (ProblemType::SqlRefused, "sql refused", fix),
            Error::SqlOutFailed { fix, .. } => (
                ProblemType::SqlOutFailed,
                "the rows could not be written to the file of --out",
                fix,
            ),
            Error::Interrupted { fix, .. } => {
                (ProblemType::Interrupted, "the command was interrupted", fix)
            }
        };
        // A way on of more than one step has one step a line.
        let fix = fix.lines().map(str::to_owned).collect();
        ProblemDoc::new(kind, title.into(), self.to_string(), fix)
    }

    /// The problem of a ClickHouse request that failed at the step `at`.
    fn clickhouse(&self, at: &str, source: &clickhouse::error::Error) -> ProblemDoc {
        let text = source.to_string();
        // Not the user of the URL: the dictionary of the relay map logs in as its own, when ClickHouse makes or loads it.
        if text.contains("canon_loader") && (login_refused(&text) || grant_missing(&text)) {
            return ProblemDoc::new(
                ProblemType::StorePrivilege,
                "ClickHouse has no user canon_loader that may read the relay map".into(),
                self.to_string(),
                vec![APPLY.into()],
            );
        }
        // A refused login is not an engine that does not answer: the fix is the URL or the secret file, not the engine.
        if login_refused(&text) {
            return ProblemDoc::new(
                ProblemType::StoreUnavailable,
                "ClickHouse refused the login".into(),
                self.to_string(),
                vec!["check the user and password in BIGBROTR_CLICKHOUSE_URL; when it names no user: bigbrotr config env && docker compose up -d".into()],
            );
        }
        // The user logs in but lacks a grant of this build: ClickHouse has its rights from its configuration.
        if grant_missing(&text) {
            return ProblemDoc::new(
                ProblemType::StorePrivilege,
                format!("the ClickHouse user lacks {}", missing_grant(&text)),
                self.to_string(),
                vec![APPLY.into()],
            );
        }
        if clickhouse_answered(&text) {
            return clickhouse_refusal(at, &text);
        }
        silent(
            Engine::ClickHouse,
            format!("{at}: {}", reach::in_words(source)),
        )
    }

    /// The problem of a PostgreSQL request that failed at the step `at`.
    fn postgres(&self, at: &str, source: &tokio_postgres::Error) -> ProblemDoc {
        if postgres_login_refused(self) {
            return ProblemDoc::new(
                ProblemType::StoreUnavailable,
                "PostgreSQL refused the login".into(),
                self.to_string(),
                vec!["check the user and password in BIGBROTR_POSTGRES_URL; when it has no password, the one in secrets/pg_<user>".into()],
            );
        }
        if postgres_unreadable(&source.to_string()) {
            return ProblemDoc::new(
                ProblemType::Internal,
                "PostgreSQL holds a row that this binary cannot read".into(),
                self.to_string(),
                vec!["bigbrotr backup list".into()],
            );
        }
        match source.as_db_error() {
            Some(db) if postgres_answered(self) => {
                let code = db.code().code();
                // 53100: disk_full.
                let fix = if code == "53100" {
                    "bigbrotr status disk"
                } else {
                    "bigbrotr doctor"
                };
                ProblemDoc::new(
                    ProblemType::StoreRefused,
                    "PostgreSQL refused a statement".into(),
                    format!("code {code}: {}\n({at})", db.message()),
                    vec![fix.into()],
                )
            }
            _ => silent(
                Engine::Postgres,
                format!("{at}: {}", reach::in_words(source)),
            ),
        }
    }
}

/// An engine that took no connection: where it was looked for, why, how often, and where to look next.
fn unreachable(u: &Unreachable) -> ProblemDoc {
    let mut detail = match (u.tries, u.after_s) {
        (1, 0) => format!("{}.", u.cause),
        (1, s) => format!("{}, 1 try in {s} s.", u.cause),
        (n, s) => format!("{}, {n} tries in {s} s.", u.cause),
    };
    match &u.postgres {
        None => {}
        Some(Ok(())) => {
            detail.push_str("\nPostgreSQL answers: bigbrotr status shows the roles.");
        }
        Some(Err(no)) => {
            detail.push_str(&format!(
                "\nPostgreSQL at {} gives no connection either: {}.",
                no.address, no.cause
            ));
        }
    }
    ProblemDoc {
        address: Some(u.address.clone()),
        ..silent(u.engine, detail)
    }
}

/// `engine` gave no answer.
fn silent(engine: Engine, detail: String) -> ProblemDoc {
    let service = match engine {
        Engine::ClickHouse => Service::Clickhouse,
        Engine::Postgres => Service::Postgres,
    };
    ProblemDoc {
        engine: Some(service.name().to_owned()),
        ..ProblemDoc::new(
            ProblemType::StoreUnavailable,
            format!("{} does not answer", engine.title()),
            detail,
            service.back(),
        )
    }
}

/// The problem of a statement that ClickHouse refused at the step `at`. The engine answered, so no way forward looks at
/// its container.
fn clickhouse_refusal(at: &str, text: &str) -> ProblemDoc {
    /// What a read of bytes answers that are not those written.
    const DAMAGED: [&str; 5] = [
        "(CHECKSUM_DOESNT_MATCH)",
        "(CORRUPTED_DATA)",
        "(CANNOT_DECOMPRESS)",
        "(UNKNOWN_COMPRESSION_METHOD)",
        "(CANNOT_READ_ALL_DATA)",
    ];
    const AGAIN: &str = "run the same command again: other reads share the limit";
    let (title, fix): (&str, &[&str]) = if text.contains("(MEMORY_LIMIT_EXCEEDED)") {
        (
            "ClickHouse refused a statement: over its memory limit",
            &[AGAIN, "bigbrotr status collect"],
        )
    } else if text.contains("(TIMEOUT_EXCEEDED)") {
        (
            "ClickHouse refused a statement: over its time limit",
            &[AGAIN, "bigbrotr status collect"],
        )
    } else if text.contains("(NOT_ENOUGH_SPACE)") {
        (
            "ClickHouse refused a statement: its disk has no room",
            &["bigbrotr status disk"],
        )
    } else if text.contains("(UNKNOWN_TABLE)") {
        // A table that is gone comes back from a backup only.
        (
            "a table of the record is missing in ClickHouse",
            &["bigbrotr doctor", "bigbrotr backup list"],
        )
    } else if DAMAGED.iter().any(|name| text.contains(name)) {
        // maintain takes a part that the disk never had out of its table (docs/spec/data.md#unclean-stop): `status` says
        // whether it runs.
        (
            "ClickHouse cannot read a part of a table: the disk damaged it",
            &["bigbrotr status", "bigbrotr doctor"],
        )
    } else {
        ("ClickHouse refused a statement", &["bigbrotr doctor"])
    };
    ProblemDoc::new(
        ProblemType::StoreRefused,
        title.into(),
        format!("{}\n({at})", engine_text(text)),
        fix.iter().map(|&f| f.to_owned()).collect(),
    )
}

/// `code 241: Query memory limit exceeded: …` of the text `… Code: 241. DB::Exception: Query memory limit exceeded: ….
/// (MEMORY_LIMIT_EXCEEDED) (version …)`; a text of another form as it is.
fn engine_text(text: &str) -> String {
    let parts = text.split_once("Code: ").and_then(|(_, rest)| {
        let (code, rest) = rest.split_once('.')?;
        let (_, says) = rest.split_once("DB::Exception: ")?;
        Some((code, says))
    });
    match parts {
        Some((code, says)) => {
            let says = says
                .rsplit_once(" (version ")
                .map_or(says, |(says, _)| says);
            format!("code {code}: {}", says.trim_end())
        }
        None => text.to_owned(),
    }
}

/// `ILLEGAL_COLUMN, code 44` of the error text of ClickHouse: what stands between its last brackets is a name of its own
/// only when it has the form of one. `None`: the text has no code.
fn refusal(text: &str) -> Option<String> {
    let (_, rest) = text.split_once("Code: ")?;
    let code: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let text = text
        .rsplit_once(" (version ")
        .map_or(text, |(says, _)| says);
    let name = text
        .trim_end()
        .strip_suffix(')')
        .and_then(|t| t.rsplit_once('('));
    let is_name = |name: &&str| {
        let of_a_name = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
        !name.is_empty() && name.len() <= 60 && name.chars().all(of_a_name)
    };
    let name = name.map(|(_, name)| name).filter(is_name);
    let named = name.map_or_else(String::new, |name| format!("{name}, "));
    (!code.is_empty()).then(|| format!("{named}code {code}"))
}

/// The grant that ClickHouse names in an `ACCESS_DENIED` (497) text: "it's necessary to have the grant <grant>.".
fn missing_grant(text: &str) -> String {
    text.split_once("necessary to have the grant ")
        .and_then(|(_, rest)| rest.split_once(". ").or_else(|| rest.split_once(" (")))
        .map_or_else(
            || "a grant".to_owned(),
            |(grant, _)| format!("the grant {}", grant.trim_end_matches('.')),
        )
}

/// The ClickHouse error names of a refused login: `AUTHENTICATION_FAILED` (516), `REQUIRED_PASSWORD` (194).
fn login_refused(text: &str) -> bool {
    text.contains("(AUTHENTICATION_FAILED)") || text.contains("(REQUIRED_PASSWORD)")
}

/// The ClickHouse error name of a missing grant: `ACCESS_DENIED` (497).
pub(crate) fn grant_missing(text: &str) -> bool {
    text.contains("(ACCESS_DENIED)")
}

/// ClickHouse read the statement and gave an error of its own; an answer without it comes from something between.
pub(crate) fn clickhouse_answered(text: &str) -> bool {
    text.contains("DB::Exception")
}

/// PostgreSQL refused the login: SQLSTATE class 28, invalid authorization specification (28000, 28P01).
fn postgres_login_refused(e: &Error) -> bool {
    matches!(e, Error::Postgres { source, .. }
        if source.as_db_error().is_some_and(|d| d.code().code().starts_with("28")))
}

/// PostgreSQL answered with an error of its own, and it is not stopping or starting (SQLSTATE 57P01 to 57P03).
pub(crate) fn postgres_answered(e: &Error) -> bool {
    matches!(e, Error::Postgres { source, .. }
        if source.as_db_error().is_some_and(|d| !d.code().code().starts_with("57P0")))
}

/// The client's texts for a value that is no value of its type, as a torn row of `epoch_journal` gives.
fn postgres_unreadable(text: &str) -> bool {
    text.starts_with("error deserializing column") || text.starts_with("invalid column")
}

#[cfg(test)]
mod errors {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::num::NonZeroU16;

    use super::*;
    use crate::coordination::Coordination;
    use crate::reach::NoConnection;
    use crate::testkit::TempDb;

    /// An error that ClickHouse answers the statement of the step `count` with.
    fn answered(text: &str) -> Error {
        Error::ClickHouse {
            at: "count".into(),
            source: clickhouse::error::Error::BadResponse(text.into()),
        }
    }

    fn unreachable(engine: Engine, tries: u32, after_s: u64) -> Error {
        Error::Unreachable(Box::new(Unreachable {
            engine,
            address: "somewhere:1".into(),
            cause: "connection refused".into(),
            tries,
            after_s,
            postgres: None,
        }))
    }

    fn with_postgres(answer: Result<(), NoConnection>) -> Error {
        let mut e = unreachable(Engine::ClickHouse, 3, 6);
        if let Error::Unreachable(u) = &mut e {
            u.postgres = Some(answer);
        }
        e
    }

    // Property: each error of the store has the type, title, fix and exit code of this table, and the status of its
    // type; the detail is the text of the error, or what the row says. An engine that answered with a refusal is never
    // `store-unavailable`, and no fix of it looks at a container. Source of truth: this table, written by hand from
    // docs/spec/api.md#errors (types, statuses, exit codes), docs/spec/cli.md#exit-codes and #errors.
    #[test]
    fn every_store_problem() {
        const CLICKHOUSE: [&str; 3] = [
            "docker compose up -d --no-recreate clickhouse",
            "docker compose ps -a clickhouse",
            "docker compose logs clickhouse --tail 50",
        ];
        const POSTGRES: [&str; 3] = [
            "docker compose up -d --no-recreate postgres",
            "docker compose ps -a postgres",
            "docker compose logs postgres --tail 50",
        ];
        const SHARED: [&str; 2] = [
            "run the same command again: other reads share the limit",
            "bigbrotr status collect",
        ];
        let fix = || "do this".to_owned();
        let text = || "why".to_owned();
        let own = None;
        let run = NonZeroU16::new(2).unwrap();
        // The error, its type, status and exit code, its title, its detail when that is not its text, its fixes.
        type Row = (
            Error,
            (&'static str, u16, u8),
            &'static str,
            Option<&'static str>,
            &'static [&'static str],
        );
        let rows: Vec<Row> = vec![
            (
                Error::Url {
                    engine: Engine::Postgres,
                    reason: "it is not a URL",
                },
                ("engine-url", 400, 2),
                "an engine URL cannot be read",
                own,
                &["check BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL"],
            ),
            (
                unreachable(Engine::ClickHouse, 3, 6),
                ("store-unavailable", 503, 1),
                "ClickHouse does not answer",
                Some("connection refused, 3 tries in 6 s."),
                &CLICKHOUSE,
            ),
            (
                with_postgres(Ok(())),
                ("store-unavailable", 503, 1),
                "ClickHouse does not answer",
                Some(
                    "connection refused, 3 tries in 6 s.\nPostgreSQL answers: bigbrotr status shows the roles.",
                ),
                &CLICKHOUSE,
            ),
            (
                with_postgres(Err(NoConnection {
                    address: "postgres:5432".into(),
                    cause: "name not found".into(),
                })),
                ("store-unavailable", 503, 1),
                "ClickHouse does not answer",
                Some(
                    "connection refused, 3 tries in 6 s.\nPostgreSQL at postgres:5432 gives no connection either: \
                     name not found.",
                ),
                &CLICKHOUSE,
            ),
            (
                unreachable(Engine::Postgres, 1, 30),
                ("store-unavailable", 503, 1),
                "PostgreSQL does not answer",
                Some("connection refused, 1 try in 30 s."),
                &POSTGRES,
            ),
            (
                unreachable(Engine::Postgres, 1, 0),
                ("store-unavailable", 503, 1),
                "PostgreSQL does not answer",
                Some("connection refused."),
                &POSTGRES,
            ),
            (
                Error::Timeout {
                    at: "connect".into(),
                    after_s: 30,
                },
                ("store-unavailable", 503, 1),
                "PostgreSQL does not answer",
                own,
                &POSTGRES,
            ),
            (
                Error::ClickHouse {
                    at: "count".into(),
                    source: clickhouse::error::Error::TimedOut,
                },
                ("store-unavailable", 503, 1),
                "ClickHouse does not answer",
                Some("count: timed out"),
                &CLICKHOUSE,
            ),
            // A server that is no ClickHouse at the address.
            (
                answered("<html>404 Not Found</html>"),
                ("store-unavailable", 503, 1),
                "ClickHouse does not answer",
                Some("count: the answer is not from ClickHouse"),
                &CLICKHOUSE,
            ),
            (
                answered(
                    "Code: 241. DB::Exception: Query memory limit exceeded: would use 2.13 GiB, maximum: 1.98 GiB. \
                     (MEMORY_LIMIT_EXCEEDED) (version 26.8.2.7 (official build))",
                ),
                ("store-refused", 503, 1),
                "ClickHouse refused a statement: over its memory limit",
                Some(
                    "code 241: Query memory limit exceeded: would use 2.13 GiB, maximum: 1.98 GiB. \
                     (MEMORY_LIMIT_EXCEEDED)\n(count)",
                ),
                &SHARED,
            ),
            (
                answered(
                    "Code: 159. DB::Exception: Timeout exceeded: elapsed 60 s. (TIMEOUT_EXCEEDED)",
                ),
                ("store-refused", 503, 1),
                "ClickHouse refused a statement: over its time limit",
                Some("code 159: Timeout exceeded: elapsed 60 s. (TIMEOUT_EXCEEDED)\n(count)"),
                &SHARED,
            ),
            (
                answered("Code: 243. DB::Exception: Cannot reserve 1 MiB. (NOT_ENOUGH_SPACE)"),
                ("store-refused", 503, 1),
                "ClickHouse refused a statement: its disk has no room",
                Some("code 243: Cannot reserve 1 MiB. (NOT_ENOUGH_SPACE)\n(count)"),
                &["bigbrotr status disk"],
            ),
            (
                answered(
                    "Code: 40. DB::Exception: Checksum doesn't match: corrupted data. (CHECKSUM_DOESNT_MATCH)",
                ),
                ("store-refused", 503, 1),
                "ClickHouse cannot read a part of a table: the disk damaged it",
                Some(
                    "code 40: Checksum doesn't match: corrupted data. (CHECKSUM_DOESNT_MATCH)\n(count)",
                ),
                &["bigbrotr status", "bigbrotr doctor"],
            ),
            (
                answered("Code: 60. DB::Exception: Unknown table 'bb.events'. (UNKNOWN_TABLE)"),
                ("store-refused", 503, 1),
                "a table of the record is missing in ClickHouse",
                Some("code 60: Unknown table 'bb.events'. (UNKNOWN_TABLE)\n(count)"),
                &["bigbrotr doctor", "bigbrotr backup list"],
            ),
            (
                answered("Code: 47. DB::Exception: Unknown identifier `x`. (UNKNOWN_IDENTIFIER)"),
                ("store-refused", 503, 1),
                "ClickHouse refused a statement",
                Some("code 47: Unknown identifier `x`. (UNKNOWN_IDENTIFIER)\n(count)"),
                &["bigbrotr doctor"],
            ),
            (
                answered(
                    "Code: 497. DB::Exception: census: Not enough privileges. To execute this query, it's necessary \
                     to have the grant SELECT ON system.detached_parts. (ACCESS_DENIED)",
                ),
                ("store-privilege", 403, 2),
                "the ClickHouse user lacks the grant SELECT ON system.detached_parts",
                own,
                &["bigbrotr config env && docker compose up -d"],
            ),
            (
                answered(
                    "Code: 194. DB::Exception: census: a password is required. (REQUIRED_PASSWORD)",
                ),
                ("store-unavailable", 503, 2),
                "ClickHouse refused the login",
                own,
                &[
                    "check the user and password in BIGBROTR_CLICKHOUSE_URL; when it names no user: bigbrotr config env && docker compose up -d",
                ],
            ),
            (
                Error::ChainHeld {
                    table: "events",
                    form: "chain",
                },
                ("store-unavailable", 503, 1),
                "an insert of an earlier process still runs in ClickHouse",
                own,
                &[
                    "docker compose exec clickhouse clickhouse-client --user admin --ask-password -q \"SELECT user, \
                     elapsed, query_kind FROM system.processes WHERE startsWith(query_id, 'chain:')\"",
                    "when it does not end: docker compose restart clickhouse",
                    "run the same command again when that query has ended",
                ],
            ),
            (
                Error::NotDeleted { table: "events" },
                ("store-unavailable", 503, 1),
                "ClickHouse did not delete the rows",
                own,
                &[
                    "docker compose restart clickhouse",
                    "run the same command again: the prune goes on where it stopped",
                ],
            ),
            (
                Error::CollectLocked,
                ("collect-locked", 503, 1),
                "another collect holds this database",
                own,
                &["docker compose ps -a collect"],
            ),
            (
                Error::CollectFenced,
                ("collect-fenced", 503, 1),
                "collect lost its lock session while a prune or another collect changed the database",
                own,
                &["docker compose ps -a collect"],
            ),
            (
                Error::CensusLocked,
                ("census-locked", 503, 1),
                "another census holds this database",
                own,
                &["docker compose ps -a census"],
            ),
            (
                Error::Import { run, reason: "why" },
                ("import-stopped", 503, 1),
                "the import writes nothing more",
                own,
                &["run the same import again: it writes only missing rows"],
            ),
            (
                Error::EpochInFlight {
                    epoch: Some(7),
                    waited_s: 30,
                },
                ("epoch-in-flight", 503, 1),
                "an epoch of collect is still in flight",
                own,
                &[
                    "run bigbrotr doctor again; if the same epoch stays in flight: docker compose logs collect \
                     --tail 50",
                ],
            ),
            (
                Error::NoRelay { relay: 9 },
                ("internal", 500, 1),
                "an epoch cites a relay that the registry does not hold",
                own,
                &["bigbrotr doctor"],
            ),
            (
                Error::NoOkFinalRow {
                    table: "transitions",
                    session: 5,
                },
                ("internal", 500, 1),
                "an epoch holds a transition or a retention row without the ok final row of its session",
                own,
                &["docker compose logs collect --tail 50"],
            ),
            (
                Error::ProvenanceOffRow {
                    table: "sightings",
                    rows: 3,
                },
                ("internal", 500, 1),
                "an epoch with provenance off holds sightings or samples",
                own,
                &["docker compose logs collect --tail 50"],
            ),
            (
                Error::LocatorRows {
                    table: "by_time",
                    lacks: 3,
                },
                ("internal", 500, 1),
                "stored bodies of a cut epoch or block have no locator row",
                own,
                &["bigbrotr doctor"],
            ),
            (
                Error::SecretNamed { kind: 62 },
                ("internal", 500, 1),
                "an event of this installation names a relay by a secret path",
                own,
                &["docker compose logs census maintain --tail 50"],
            ),
            (
                Error::Behind {
                    details: vec![text()],
                },
                ("schema-mismatch", 409, 3),
                "the schema is not the one of this binary",
                own,
                &["bigbrotr migrate"],
            ),
            (
                Error::Changed {
                    engine: Engine::Postgres,
                    file: "0001_record.sql".into(),
                },
                ("schema-mismatch", 409, 2),
                "this release cannot use the record of this installation",
                own,
                &[
                    "put back the compose.yaml that ran before, which upgrade keeps as compose.yaml.<version>, then: \
                    bigbrotr config env && docker compose up -d",
                ],
            ),
            (
                Error::OtherRights,
                ("schema-mismatch", 409, 2),
                "the schema is not the one of this binary",
                own,
                &["bigbrotr config env && docker compose up -d"],
            ),
            (
                Error::Newer {
                    engine: Engine::Postgres,
                    ledger: 2,
                    known: 1,
                },
                ("schema-mismatch", 409, 2),
                "this release cannot use the record of this installation",
                own,
                &[
                    "put back the compose.yaml that ran before, which upgrade keeps as compose.yaml.<version>, then: \
                    bigbrotr config env && docker compose up -d",
                ],
            ),
            (
                Error::NoBackupTarget,
                ("no-backup-target", 400, 2),
                "no backup target is set",
                own,
                &[
                    "set BIGBROTR_BACKUP_URL in .env: a folder of another disk (file:///backup) or a bucket (s3://…)",
                    "bigbrotr config env && docker compose up -d",
                ],
            ),
            (
                Error::BackupRefused {
                    reason: text(),
                    fix: fix(),
                },
                ("backup-refused", 400, 2),
                "the backup was refused",
                own,
                &["do this"],
            ),
            (
                Error::RestoreRefused {
                    reason: text(),
                    fix: fix(),
                },
                ("restore-refused", 400, 2),
                "the restore was refused",
                own,
                &["do this"],
            ),
            (
                Error::BackupRefused {
                    reason: NOT_ITS_CURSOR.into(),
                    fix: fix(),
                },
                ("cursor-filter-mismatch", 400, 2),
                "the cursor is not one of this list",
                Some(
                    "a cursor holds the filter of its list: give the filters of the page that printed it",
                ),
                &["run the command again without --cursor"],
            ),
            (
                Error::BackupFailed {
                    detail: text(),
                    fix: fix(),
                },
                ("backup-failed", 503, 1),
                "the backup did not end",
                own,
                &["do this"],
            ),
            (
                Error::RestoreFailed {
                    detail: text(),
                    fix: fix(),
                },
                ("restore-failed", 503, 1),
                "the restore did not end",
                own,
                &["do this"],
            ),
            (
                Error::BackupNotFound {
                    detail: text(),
                    fix: fix(),
                },
                ("not-found", 404, 4),
                "no such backup",
                own,
                &["do this"],
            ),
            (
                Error::PruneRefused {
                    reason: text(),
                    fix: fix(),
                },
                ("prune-refused", 400, 2),
                "prune refused",
                own,
                &["do this"],
            ),
            (
                Error::PruneRunning { detail: text() },
                ("prune-running", 409, 1),
                "another prune runs on this database",
                own,
                &["bigbrotr doctor"],
            ),
            (
                Error::PruneNoRoom {
                    detail: text(),
                    fix: fix(),
                },
                ("prune-no-room", 507, 1),
                "the disk has no room for this prune",
                own,
                &["do this"],
            ),
            (
                Error::PruneIndexIncomplete {
                    detail: text(),
                    fix: fix(),
                    progress: Some(0),
                },
                ("index-incomplete", 503, 1),
                "the prune cannot find its events now: a table that it reads is incomplete",
                own,
                &["do this"],
            ),
            (
                Error::CollectNotStopped {
                    detail: text(),
                    fix: fix(),
                },
                ("collect-not-stopped", 503, 1),
                "a writer of the record did not stop for the prune",
                own,
                &["do this"],
            ),
            (
                Error::SchemaHeld {
                    waited_s: 300,
                    holders: vec!["collect".into()],
                },
                ("schema-locked", 503, 1),
                "the old roles still hold the schema lock",
                own,
                &["wait a few minutes, then: docker compose up -d"],
            ),
            (
                Error::MigrateRefused {
                    reason: text(),
                    fix: fix(),
                },
                ("migrate-refused", 400, 2),
                "migrate refused",
                own,
                &["do this"],
            ),
            (
                Error::SqlFailed {
                    detail: text(),
                    fix: fix(),
                },
                ("sql-failed", 422, 1),
                "the statement failed",
                own,
                &["do this"],
            ),
            (
                Error::SqlOutFailed {
                    reason: text(),
                    fix: fix(),
                },
                ("sql-out-failed", 507, 1),
                "the rows could not be written to the file of --out",
                own,
                &["do this"],
            ),
            (
                Error::SqlRefused {
                    reason: text(),
                    fix: fix(),
                },
                ("sql-refused", 400, 2),
                "sql refused",
                own,
                &["do this"],
            ),
            (
                Error::Interrupted {
                    done: text(),
                    fix: fix(),
                },
                ("interrupted", 499, 130),
                "the command was interrupted",
                own,
                &["do this"],
            ),
        ];
        for (e, (kind, status, exit), title, detail, fix) in rows {
            let p = e.problem();
            assert_eq!(p.kind, format!("/docs/problems#{kind}"), "{e:?}");
            assert_eq!((p.status, e.exit_code()), (status, exit), "{e:?}");
            assert_eq!(p.title, title, "{e:?}");
            assert_eq!(
                p.detail,
                detail.map_or_else(|| e.to_string(), str::to_owned)
            );
            assert_eq!(p.fix, fix, "{e:?}");
            // The engine is named when it gave no answer, with its address when no connection came about.
            let silent = title.ends_with("does not answer");
            assert_eq!(p.engine.is_some(), silent, "{e:?}");
            let nowhere = matches!(e, Error::Unreachable(_));
            assert_eq!(p.address.as_deref(), nowhere.then_some("somewhere:1"));
            // An engine that refuses a statement does so after its next start too.
            if kind == "store-refused" {
                assert!(!fix.iter().any(|f| f.contains("docker")), "{e:?}");
            }
        }
    }

    // Property: a login that an engine refuses and a grant that it misses exit 2 with a fix that changes something, a
    // statement that PostgreSQL refuses is `store-refused` with its SQLSTATE, and no text holds the password. Source of
    // truth: the engines of compose.yaml with a wrong password, a user without a grant and a table that is not there;
    // docs/spec/cli.md#exit-codes (2: a retry without a change fails again).
    #[tokio::test]
    async fn what_the_engines_refuse() {
        let db = TempDb::new().await;
        let wrong = |url: &str| {
            let (head, host) = url.rsplit_once('@').unwrap();
            let (user, _) = head.rsplit_once(':').unwrap();
            format!("{user}:wrong-pw@{host}")
        };
        let stranger = db.clickhouse_as("census").with_password("wrong-pw");
        let refused_ch = stranger.query("SELECT 1").execute().await;
        let refused_ch = refused_ch.map_err(crate::ch_error("connect"));
        let refused_pg = Coordination::connect_once(&wrong(&db.postgres_url())).await;
        let denied = db
            .clickhouse_as("census")
            .query("SELECT * FROM system.detached_parts");
        let denied = denied.execute().await.map_err(crate::ch_error("parts"));
        let gone = db.postgres().batch_execute("SELECT * FROM not_there").await;
        let gone = gone.map_err(crate::pg_error("read"));
        for (e, kind, title, exit, fix) in [
            (
                refused_ch.unwrap_err(),
                "store-unavailable",
                "ClickHouse refused the login",
                2,
                "check the user and password in BIGBROTR_CLICKHOUSE_URL; when it names no user: bigbrotr config env && docker compose up -d",
            ),
            (
                refused_pg.map(|_| ()).unwrap_err(),
                "store-unavailable",
                "PostgreSQL refused the login",
                2,
                "check the user and password in BIGBROTR_POSTGRES_URL; when it has no password, the one in secrets/pg_<user>",
            ),
            (
                denied.unwrap_err(),
                "store-privilege",
                "the ClickHouse user lacks the grant ",
                2,
                "bigbrotr config env && docker compose up -d",
            ),
            (
                gone.unwrap_err(),
                "store-refused",
                "PostgreSQL refused a statement",
                1,
                "bigbrotr doctor",
            ),
        ] {
            let p = e.problem();
            assert_eq!(p.kind, format!("/docs/problems#{kind}"), "{e}");
            assert!(p.title.starts_with(title), "{p:?}");
            assert_eq!(
                (e.exit_code(), p.fix.as_slice()),
                (exit, &[fix.to_owned()][..]),
                "{e}"
            );
            assert!(!format!("{p:?}").contains("wrong-pw"), "{p:?}");
            if kind == "store-refused" {
                // 42P01: undefined_table.
                assert!(p.detail.starts_with("code 42P01: "), "{p:?}");
            }
        }
    }

    // Property: the reason of a failed job is memory, space or time by the name of the error, and of another error its name
    // and its code, never the text of the engine, which can quote a row, a path or a size of the host. Source of truth:
    // docs/spec/statistics.md#failed; the texts are of ClickHouse 26.8.
    #[test]
    fn the_cause_quotes_no_row() {
        use FailedWhy::{Memory, Other, Space, Time};
        let memory = "Code: 241. DB::Exception: Query memory limit exceeded: would use 2.58 GiB, maximum: 2.56 GiB. \
                      (MEMORY_LIMIT_EXCEEDED) (version 26.8.59.11 (official build))";
        let space = "Code: 243. DB::Exception: Cannot reserve 1.00 MiB, not enough space in /var/lib. (NOT_ENOUGH_SPACE)";
        let time = "Code: 159. DB::Exception: Timeout exceeded: elapsed 60 s. (TIMEOUT_EXCEEDED)";
        let quotes = "Code: 6. DB::Exception: Cannot parse string 'a row (SECRET x)' as UInt8. (CANNOT_PARSE_TEXT) \
                      (version 26.8.59.11 (official build))";
        for (text, why, reason) in [
            (memory, Memory, "there was not enough memory for it"),
            ("Code: 241", Memory, "there was not enough memory for it"),
            (space, Space, "the disk has no room for it"),
            (time, Time, "it took longer than it may"),
            (
                quotes,
                Other,
                "ClickHouse refused a statement (CANNOT_PARSE_TEXT, code 6)",
            ),
            (
                "Code: 6. DB::Exception: a text that is cut (and quotes a row)",
                Other,
                "ClickHouse refused a statement (code 6)",
            ),
        ] {
            assert_eq!(
                answered(text).why_failed(),
                (why, reason.to_owned()),
                "{text}"
            );
        }
        let (why, reason) = unreachable(Engine::ClickHouse, 3, 5).why_failed();
        assert_eq!(
            (why, reason.as_str()),
            (Other, "ClickHouse does not answer")
        );
    }
}
