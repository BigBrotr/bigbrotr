//! The `bigbrotr` binary: parse, dispatch, map errors to exit codes (docs/spec/code.md#workspace).

mod cli;
mod config;
mod doc;
mod render;

use std::process::ExitCode;

use bigbrotr_store::{Error, Report, Store, StoreCmd};
use clap::Parser;
use clap::error::ErrorKind;

use cli::{Cli, Command, ConfigCmd, Global, Out, Problem, SchemaCmd};
use doc::ConfigCheckDoc;

// The edges of the layer table (tests/layers.rs) until code uses them.
use bigbrotr_net as _;

// The dependency set of v0.1 and v0.2: cargo warns on a dependency that no code uses. Each line goes when code uses its crate.
use prometheus_client as _;

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => return ExitCode::from(usage(&e)),
    };
    cli::logs(&cli.global);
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
        cli::usage_doc(&Problem {
            name: "usage",
            title: "wrong usage".into(),
            status: 400,
            detail: detail
                .lines()
                .next()
                .unwrap_or_default()
                .trim_start_matches("error: ")
                .to_owned(),
            fix: vec!["bigbrotr --help".into()],
        });
    }
    2
}

fn run(command: Command, global: &Global, out: &Out) -> u8 {
    match command {
        Command::Config(ConfigCmd::Check { file, strict }) => {
            let path = file.unwrap_or_else(|| global.config.clone());
            let checked = config::check(&path);
            let doc = ConfigCheckDoc::new(path.display().to_string(), checked, strict);
            match out.document(&doc, |style| render::config_check(&doc, style)) {
                0 => doc.exit(),
                failed => failed,
            }
        }
        Command::Schema(SchemaCmd::Json { command }) => schema_json(&command, out),
        Command::Store(cmd) => store(cmd, out),
    }
}

fn schema_json(words: &[String], out: &Out) -> u8 {
    let name = words.join(".");
    let documents = doc::documents();
    match documents.iter().find(|d| d.name == name) {
        Some(d) => match serde_json::to_string_pretty(&(d.schema)()) {
            Ok(text) => out.raw(&format!("{text}\n")),
            Err(e) => out.problem(
                &Problem {
                    name: "internal",
                    title: format!("the schema of {name} cannot be written"),
                    status: 500,
                    detail: e.to_string(),
                    fix: Vec::new(),
                },
                1,
            ),
        },
        None => {
            let known: Vec<String> = documents.iter().map(|d| d.name.replace('.', " ")).collect();
            out.problem(
                &Problem {
                    name: "usage",
                    title: format!("no command \"{}\" prints a JSON document", words.join(" ")),
                    status: 400,
                    detail: format!("the commands with a document: {}", known.join(", ")),
                    fix: vec!["bigbrotr schema json <command>".into()],
                },
                2,
            )
        }
    }
}

/// A database command: the engines from `BIGBROTR_CLICKHOUSE_URL` and `BIGBROTR_POSTGRES_URL`, never from the file
/// (docs/spec/config.md#tables).
fn store(cmd: StoreCmd, out: &Out) -> u8 {
    let urls = ["BIGBROTR_CLICKHOUSE_URL", "BIGBROTR_POSTGRES_URL"]
        .map(|name| (name, std::env::var(name)));
    let (ch, pg) = match urls {
        [(_, Ok(ch)), (_, Ok(pg))] => (ch, pg),
        _ => {
            let missing: Vec<&str> = urls
                .iter()
                .filter(|(_, v)| v.is_err())
                .map(|(n, _)| *n)
                .collect();
            return out.problem(
                &Problem {
                    name: "engine-url",
                    title: format!("{} not set", missing.join(" and ")),
                    status: 400,
                    detail: "the engine addresses come from the environment, never from bigbrotr.toml".into(),
                    fix: vec!["set BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL (docs/spec/deploy.md#compose)".into()],
                },
                2,
            );
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            return out.problem(
                &Problem {
                    name: "internal",
                    title: "the async runtime does not start".into(),
                    status: 500,
                    detail: e.to_string(),
                    fix: Vec::new(),
                },
                1,
            );
        }
    };
    let report = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        cmd.run(&store).await
    });
    match report {
        Ok(Report::Migrate(doc)) => out.document(&doc, |style| render::migrate(&doc, style)),
        Ok(Report::Ops(never)) => match never {},
        Err(e) => out.problem(&store_problem(&e), e.exit_code()),
    }
}

fn store_problem(e: &Error) -> Problem {
    let (name, title, status, fix) = match e {
        Error::Url { .. } => (
            "engine-url",
            "an engine URL cannot be read",
            400,
            "check BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL",
        ),
        Error::ClickHouse { .. } => (
            "store-unavailable",
            "ClickHouse does not answer",
            503,
            "docker compose ps clickhouse",
        ),
        Error::Postgres { .. } => (
            "store-unavailable",
            "PostgreSQL does not answer",
            503,
            "docker compose ps postgres",
        ),
        Error::Changed { .. } | Error::Newer { .. } => (
            "schema-mismatch",
            "the schema does not match this binary",
            409,
            "bigbrotr doctor",
        ),
    };
    Problem {
        name,
        title: title.into(),
        status,
        detail: e.to_string(),
        fix: vec![fix.into()],
    }
}
