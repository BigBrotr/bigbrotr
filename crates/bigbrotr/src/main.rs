//! The `bigbrotr` binary: parse, dispatch, map errors to exit codes (docs/spec/code.md#workspace).

mod cli;
mod collect;
mod config;
mod date;
mod doc;
mod logs;
mod metrics;
mod probe;
mod render;
mod status;

use std::process::ExitCode;

use bigbrotr_core::doc::ProblemDoc;
use bigbrotr_store::ops::OpsReport;
use bigbrotr_store::{Error, Report, Store, StoreCmd};
use clap::Parser;
use clap::error::ErrorKind;

use cli::{Cli, Command, ConfigCmd, Global, Out, RelayCmd, Role, SchemaCmd};
use doc::ConfigCheckDoc;

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => return ExitCode::from(usage(&e)),
    };
    logs::init(&cli.global, cli.command.is_role());
    let out = Out::new(&cli.global);
    ExitCode::from(run(cli.command, &cli.global, &out))
}

/// clap's own text on stderr (help and version on stdout, exit 0); a usage error exits 2, with `--json` also as a
/// problem document.
fn usage(e: &clap::Error) -> u8 {
    if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
        return match e.print() {
            Ok(()) => 0,
            Err(_) => 1,
        };
    }
    let _ = e.print();
    if std::env::args().any(|a| a == "--json") {
        let detail = e.to_string();
        cli::usage_doc(&ProblemDoc::new(
            "usage",
            "wrong usage".into(),
            400,
            detail
                .lines()
                .next()
                .unwrap_or_default()
                .trim_start_matches("error: ")
                .to_owned(),
            vec!["bigbrotr --help".into()],
        ));
    }
    2
}

fn run(command: Command, global: &Global, out: &Out) -> u8 {
    match command {
        Command::Config(ConfigCmd::Check { file, strict, kind }) => {
            let path = file.unwrap_or_else(|| global.config.clone());
            let checked = config::check(&path, date::Date::today(), config::seeds::Seeds::load());
            let setup = config::setup_gaps(|name| std::env::var(name).ok());
            let doc =
                ConfigCheckDoc::new(path.display().to_string(), checked, strict, &kind, setup);
            match out.document(&doc, |style| render::config_check(&doc, style)) {
                0 => doc.exit(),
                failed => failed,
            }
        }
        Command::Schema(SchemaCmd::Json { command }) => schema_json(&command, out),
        Command::Schema(SchemaCmd::Metrics) => out.raw(&metrics::markdown(&metrics::reference(
            &metrics::reference_registry(),
        ))),
        Command::Store(cmd) => store(cmd, out),
        // collect counts into the handles with #1286 (lane collect).
        Command::Collect => metrics::serving(metrics::COLLECT_PORT, out, |handles| {
            collect::role(&global.config, out, handles)
        }),
        Command::Health {
            role: Role::Collect,
        } => collect::health(out),
        Command::Relay(RelayCmd::Probe { url }) => probe::command(&url, out),
        Command::Status(args) => status::command(&args, global, out),
        // `relay sync` goes to the collect scheduler (#1439). Until it is built, the command says so and does nothing.
        Command::Relay(RelayCmd::Sync { .. }) => unbuilt("relay sync", out),
    }
}

/// A command whose arguments this build reads but whose work is not in it yet: exit 1, nothing done.
fn unbuilt(command: &str, out: &Out) -> u8 {
    out.problem(
        &ProblemDoc::new(
            "unbuilt",
            format!("bigbrotr {command} is not in this build"),
            501,
            format!("this build reads the arguments of {command} but does not run it yet; nothing was done"),
            vec!["bigbrotr --version".into()],
        ),
        1,
    )
}

fn schema_json(words: &[String], out: &Out) -> u8 {
    let name = words.join(".");
    let documents = doc::documents();
    match documents.iter().find(|d| d.name == name) {
        Some(d) => match serde_json::to_string_pretty(&(d.schema)()) {
            Ok(text) => out.raw(&format!("{text}\n")),
            Err(e) => out.problem(
                &ProblemDoc::new(
                    "internal",
                    format!("the schema of {name} cannot be written"),
                    500,
                    e.to_string(),
                    Vec::new(),
                ),
                1,
            ),
        },
        None => {
            let known: Vec<String> = documents.iter().map(|d| d.name.replace('.', " ")).collect();
            out.problem(
                &ProblemDoc::new(
                    "usage",
                    format!("no command \"{}\" prints a JSON document", words.join(" ")),
                    400,
                    format!("the commands with a document: {}", known.join(", ")),
                    vec!["bigbrotr schema json <command>".into()],
                ),
                2,
            )
        }
    }
}

/// A database command: the engines from `BIGBROTR_CLICKHOUSE_URL` and `BIGBROTR_POSTGRES_URL`, never from the file
/// (docs/spec/config.md#tables).
fn store(cmd: StoreCmd, out: &Out) -> u8 {
    let ((ch, pg), runtime) = match engines(out).and_then(|urls| Ok((urls, runtime(out)?))) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let report = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        cmd.run(&store).await
    });
    match report {
        Ok(Report::Migrate(doc)) => out.document(&doc, |style| render::migrate(&doc, style)),
        Ok(Report::Ops(report)) => match out.document(&report, |style| match &report {
            OpsReport::Doctor(doc) => render::doctor(doc, style),
            OpsReport::Scrub(doc) => render::scrub(doc, style),
            OpsReport::Reconcile(doc) => doc.text(),
            OpsReport::Backup(doc) => doc.render(bigbrotr_store::ops::Marks::PIPE),
            OpsReport::Prune(doc) => doc.render(bigbrotr_store::ops::Marks::PIPE),
        }) {
            0 => report.exit_code(),
            failed => failed,
        },
        Err(e) => out.problem(&store_problem(&e), store_exit(&e)),
    }
}

/// The engine URLs from the environment; `Err` is the exit code after the problem is printed.
fn engines(out: &Out) -> Result<(String, String), u8> {
    let urls = ["BIGBROTR_CLICKHOUSE_URL", "BIGBROTR_POSTGRES_URL"]
        .map(|name| (name, std::env::var(name)));
    match urls {
        [(_, Ok(ch)), (_, Ok(pg))] => Ok((ch, pg)),
        _ => {
            let missing: Vec<&str> = urls
                .iter()
                .filter(|(_, v)| v.is_err())
                .map(|(n, _)| *n)
                .collect();
            Err(out.problem(
                &ProblemDoc::new(
                    "engine-url",
                    format!("{} not set", missing.join(" and ")),
                    400,
                    "the engine addresses come from the environment, never from bigbrotr.toml".into(),
                    vec![
                        "set BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL (docs/spec/deploy.md#compose)"
                            .into(),
                    ],
                ),
                2,
            ))
        }
    }
}

/// The async runtime of a command that talks to the engines or the relays.
fn runtime(out: &Out) -> Result<tokio::runtime::Runtime, u8> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            out.problem(
                &ProblemDoc::new(
                    "internal",
                    "the async runtime does not start".into(),
                    500,
                    e.to_string(),
                    Vec::new(),
                ),
                1,
            )
        })
}

/// The exit code of a store error. A refused login or a missing grant fails again on a retry without a change: 2
/// (docs/spec/cli.md#exit-codes); the rest takes `Error::exit_code`.
fn store_exit(e: &Error) -> u8 {
    match e {
        Error::ClickHouse { source, .. } if clickhouse_needs_change(&source.to_string()) => 2,
        Error::Postgres { .. } if postgres_refused(e) => 2,
        _ => e.exit_code(),
    }
}

fn store_problem(e: &Error) -> ProblemDoc {
    let (name, title, status, fix): (_, String, _, _) = match e {
        Error::Url { .. } => (
            "engine-url",
            "an engine URL cannot be read".into(),
            400,
            "check BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL",
        ),
        // A refused login is not an engine that does not answer: the fix is the URL, not the engine.
        Error::ClickHouse { source, .. } if clickhouse_refused(&source.to_string()) => (
            "store-unavailable",
            "ClickHouse refused the login".into(),
            503,
            "check the user and password in BIGBROTR_CLICKHOUSE_URL",
        ),
        // The user logs in but lacks a grant that a migration gives (found in #1180).
        Error::ClickHouse { source, .. } if clickhouse_denied(&source.to_string()) => (
            "store-privilege",
            format!(
                "the ClickHouse user lacks {}",
                missing_grant(&source.to_string())
            ),
            403,
            "bigbrotr migrate",
        ),
        Error::Postgres { .. } if postgres_refused(e) => (
            "store-unavailable",
            "PostgreSQL refused the login".into(),
            503,
            "check the user and password in BIGBROTR_POSTGRES_URL",
        ),
        Error::ClickHouse { .. } | Error::ChainHeld { .. } => (
            "store-unavailable",
            "ClickHouse does not answer".into(),
            503,
            "docker compose ps clickhouse",
        ),
        Error::Postgres { .. } | Error::Timeout { .. } => (
            "store-unavailable",
            "PostgreSQL does not answer".into(),
            503,
            "docker compose ps postgres",
        ),
        Error::CollectLocked => (
            "collect-locked",
            "another collect holds this database".into(),
            503,
            "docker compose ps collect",
        ),
        // Compose starts collect again, and that start loads a new dedupe map (docs/spec/collect.md#collect-fence).
        Error::CollectFenced => (
            "collect-fenced",
            "collect lost its lock session while a prune or another collect changed the database"
                .into(),
            503,
            "docker compose ps collect",
        ),
        Error::EpochInFlight { .. } => (
            "epoch-in-flight",
            "an epoch of collect is still in flight".into(),
            503,
            "run bigbrotr doctor again; if the same epoch stays in flight: docker compose logs collect --tail 50",
        ),
        Error::NoRelay { .. } => (
            "internal",
            "an epoch cites a relay that the registry does not hold".into(),
            500,
            "bigbrotr doctor",
        ),
        Error::Behind { .. } => (
            "schema-mismatch",
            "the schema is older than this binary".into(),
            409,
            "bigbrotr migrate",
        ),
        Error::Changed { .. } | Error::Newer { .. } => (
            "schema-mismatch",
            "the schema does not match this binary".into(),
            409,
            "bigbrotr doctor",
        ),
        Error::BackupRefused { fix, .. } => (
            "backup-refused",
            "the backup was refused".into(),
            400,
            fix.as_str(),
        ),
        Error::BackupFailed { fix, .. } => (
            "backup-failed",
            "the backup did not end".into(),
            503,
            fix.as_str(),
        ),
        Error::PruneRefused { fix, .. } => {
            ("prune-refused", "prune refused".into(), 400, fix.as_str())
        }
        Error::PruneRunning { .. } => (
            "prune-running",
            "another prune runs on this database".into(),
            409,
            "bigbrotr doctor",
        ),
        Error::SchemaHeld { .. } => (
            "schema-locked",
            "the old roles still hold the schema lock".into(),
            503,
            "docker compose up -d again in a few minutes",
        ),
        Error::MigrateRefused { fix, .. } => (
            "migrate-refused",
            "migrate refused".into(),
            400,
            fix.as_str(),
        ),
    };
    ProblemDoc::new(name, title, status, e.to_string(), vec![fix.into()])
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

/// PostgreSQL refused the login: SQLSTATE class 28, invalid authorization specification (28000, 28P01).
fn postgres_refused(e: &Error) -> bool {
    matches!(e, Error::Postgres { source, .. }
        if source.as_db_error().is_some_and(|d| d.code().code().starts_with("28")))
}

/// A refused login or a missing grant: the text of the ClickHouse error names its code.
fn clickhouse_needs_change(text: &str) -> bool {
    clickhouse_refused(text) || clickhouse_denied(text)
}

/// The ClickHouse error name of a missing grant: `ACCESS_DENIED` (497).
fn clickhouse_denied(text: &str) -> bool {
    text.contains("(ACCESS_DENIED)")
}

/// The ClickHouse error names of a refused login: `AUTHENTICATION_FAILED` (516), `REQUIRED_PASSWORD` (194).
fn clickhouse_refused(text: &str) -> bool {
    text.contains("(AUTHENTICATION_FAILED)") || text.contains("(REQUIRED_PASSWORD)")
}
