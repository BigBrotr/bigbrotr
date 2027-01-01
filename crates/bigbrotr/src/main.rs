//! The `bigbrotr` binary: parse, dispatch, map errors to exit codes (docs/spec/code.md#workspace).

mod alerts;
mod backup;
mod caller;
mod census;
mod cli;
mod collect;
mod date;
mod doc;
mod export;
mod heartbeat;
mod host;
mod https;
mod import;
mod init;
mod install;
mod keep;
mod key;
mod login;
mod logs;
mod machine;
mod maintain;
mod metrics;
mod open;
mod places;
mod read;
mod rebuild;
// The SQL rows of the read tests, shared with the process tests of `tests/read.rs`.
#[cfg(test)]
#[path = "../tests/common/record.rs"]
mod record;
mod relay;
mod remove;
mod render;
mod report;
mod restore;
mod serve;
mod settings;
mod site;
mod status;
mod token;
mod upgrade;
mod waits;

use std::process::ExitCode;

use bigbrotr_census::CensusCmd;
use bigbrotr_core::doc::ProblemType;
use bigbrotr_core::service::Service;
use bigbrotr_serve::ServeCmd;
use bigbrotr_serve::http::changes;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::migrations;
use bigbrotr_store::migrations::reader::{POSTGRES_READER, UserError, set_reader};
use bigbrotr_store::ops::doctor::{HostProbe, WrongFolder};
use bigbrotr_store::ops::{Facts, OpsCmd, OpsReport};
use bigbrotr_store::writer::whole_journal;
use bigbrotr_store::{Error, Report, Store, StoreCmd};
use clap::FromArgMatches;
use clap::error::{ContextKind, ContextValue, ErrorKind};

use cli::{Class, Cli, Command, Failure, Global, Out, Role, SchemaCmd};
use login::User;
use machine::probe::{Need, Short};
use places::RelayArgs;
use render::screen::{WIDTH, words};
use settings::Settings;
use settings::fit::Fit;

fn main() -> ExitCode {
    if std::env::args_os().len() < 2 {
        return ExitCode::from(cli::own_text(&cli::help::begin()));
    }
    let read = cli::help::matches();
    let cli = match read.and_then(|m| Cli::from_arg_matches(&m)) {
        Ok(cli) => cli,
        Err(e) => return ExitCode::from(usage(e)),
    };
    logs::init(&cli.global, cli.command.role().is_some());
    caller::follow();
    let out = Out::new(&cli.global)
        .of_strangers(cli.command.shows_strangers())
        .of_command(&cli.command.words());
    if let Some(role) = cli.command.role() {
        out.role(role);
    }
    ExitCode::from(run(cli.command, &cli.global, &out))
}

/// clap's own text on stderr (help and version on stdout, exit 0); a usage error exits 2, with `--json` also as a problem
/// document.
fn usage(mut e: clap::Error) -> u8 {
    if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
        return cli::own_text(&e.to_string());
    }
    suggest_command(&mut e);
    let whole = e.to_string();
    let detail = no_secret(&whole);
    // clap colours its own text for a terminal, where nobody but the person who ran the static binary sees it.
    match caller::named(&detail) {
        text if text == whole => {
            let _ = e.print();
        }
        text => eprint!("{text}"),
    }
    let first = detail.lines().next().unwrap_or_default();
    let wrong = Failure::usage(
        "wrong usage".into(),
        first.trim_start_matches("error: ").to_owned(),
        vec!["bigbrotr --help".into()],
    );
    if std::env::args_os().any(|a| a == "--json") {
        cli::usage_doc(&wrong.problem);
    }
    exit_code(wrong.class)
}

/// `text` with each secret key in it cut to its prefix: clap repeats a refused word, and a key pasted in the place of a
/// reference stands in a terminal log then (docs/spec/security.md#output). Bech32 is all lower or all upper case.
fn no_secret(text: &str) -> String {
    const PREFIX: &str = "nsec1";
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find(PREFIX) {
        let data = at + found + PREFIX.len();
        out.push_str(&text[at..data]);
        out.push('…');
        at = text[data..]
            .find(|c: char| !c.is_ascii_alphanumeric())
            .map_or(text.len(), |end| data + end);
    }
    out + &text[at..]
}

/// The suggestions that clap does not make. A word that is no argument where it stands and is a command of its own
/// (`maintain` before `rebuild ids`): that command. `--compare` where no number stands for it: the questions that
/// have one. A place with no name: the command that shows the names. A word that is no command of a group (`schema
/// nope`): all the commands of the group; clap names only one
/// that is near to the word.
fn suggest_command(e: &mut clap::Error) {
    let tip = match e.get(ContextKind::InvalidArg) {
        Some(ContextValue::String(word)) => cli::help::command()
            .find_subcommand(word)
            .map(|_| format!("a command of this name exists: 'bigbrotr {word}'")),
        _ if e.kind() == ErrorKind::InvalidSubcommand => commands_of_group(e),
        _ if e.kind() == ErrorKind::MissingRequiredArgument => shows_names(e),
        _ => None,
    };
    if let Some(tip) = tip {
        e.insert(
            ContextKind::Suggested,
            ContextValue::StyledStrs(vec![tip.into()]),
        );
    }
}

/// The command that shows what a place can be asked for, for one that was asked with no name.
fn shows_names(e: &clap::Error) -> Option<String> {
    let Some(ContextValue::StyledStr(usage)) = e.get(ContextKind::Usage) else {
        return None;
    };
    let usage = usage.to_string();
    let shows = match usage.split_whitespace().skip(2).take(2).collect::<Vec<_>>()[..] {
        ["relay", "[OPTIONS]"] => "relays",
        ["kind", _] => "kinds",
        ["tag", _] => "tags",
        ["statistic", _] => "statistics",
        ["pubkey" | "event", _] => "search WORDS",
        _ => return None,
    };
    Some(format!("'bigbrotr {shows}' shows what you can give here"))
}

/// The commands of the group in the usage line of `e`, "Usage: bigbrotr schema [OPTIONS] <COMMAND>"; `None` for a word
/// in the place of the command itself, whose list is the help.
fn commands_of_group(e: &clap::Error) -> Option<String> {
    let Some(ContextValue::StyledStr(usage)) = e.get(ContextKind::Usage) else {
        return None;
    };
    let usage = usage.to_string();
    let path = usage.split_whitespace().skip(2);
    let path: Vec<&str> = path.take_while(|w| !w.starts_with(['[', '<'])).collect();
    let root = cli::help::command();
    let group = path
        .iter()
        .try_fold(&root, |group, word| group.find_subcommand(word))?;
    let names: Vec<&str> = group.get_subcommands().map(|c| c.get_name()).collect();
    (!path.is_empty()).then(|| format!("bigbrotr {} takes {}", path.join(" "), names.join(", ")))
}

fn run(command: Command, global: &Global, out: &Out) -> u8 {
    match command {
        Command::Init(args) => ended(init::command(&args, out), out),
        Command::Settings(args) => ended(settings::show::command(&args, global, out), out),
        Command::Apply(args) => ended(install::apply::command(&args, out), out),
        Command::Keep(args) => keep::command(&args, global, out),
        Command::Schema(SchemaCmd::Json { name, rest }) => schema_json(name.as_deref(), &rest, out),
        Command::Schema(SchemaCmd::Metrics) => out.raw(&metrics::markdown(&metrics::reference(
            &metrics::reference_registry(),
        ))),
        Command::Schema(SchemaCmd::Docs) => schema_docs(out),
        Command::Schema(SchemaCmd::Alerts) => {
            let doc = alerts::AlertRulesDoc::new();
            out.document(&doc, |_| render::reference::alert_rules(&doc))
        }
        Command::Schema(SchemaCmd::Openapi) => out.raw(&bigbrotr_serve::http::api().openapi()),
        Command::Schema(SchemaCmd::Changes { older, newer }) => {
            match (openapi_of(&older), openapi_of(&newer)) {
                (Ok(older), Ok(newer)) => {
                    out.raw(&changes::tables(&changes::changes(&older, &newer)))
                }
                (Err(e), _) | (_, Err(e)) => e.print(out),
            }
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Doctor {
            full,
            strict,
            report: true,
            probe,
            ..
        })) => report::command(full, strict, probe, global, out),
        Command::Store(cmd) => store(with_file(cmd, global), global, out),
        Command::Collect => metrics::serving(Role::Collect, out, |handles| {
            collect::role(&global.running(), out, handles)
        }),
        Command::Health { role: Some(role) } => metrics::health(role, out),
        Command::Health { role: None } => status::health(global, out),
        Command::Census(CensusCmd::Census) => census::role(global, out),
        Command::Status(args) => status::command(args, global, out),
        Command::Upgrade(args) => upgrade::command(&args, out),
        Command::Completions { shell } => ended(cli::help::completions(shell, out), out),
        Command::Place(cmd) | Command::Relay(RelayArgs::Place(cmd)) => {
            places::command(&cmd, global, out)
        }
        Command::Relay(RelayArgs::Command(cmd)) => relay::command(cmd, global, out),
        Command::Key { cmd } => key::command(cmd, global, out),
        Command::Token { cmd } => ended(token::command(cmd.as_ref(), global, out), out),
        Command::LoginLink { token } => ended(open::command(token.as_deref(), global, out), out),
        Command::Notify => alerts::notify::by_hand::command(global, out),
        // #702: the documents of the query core.
        Command::Import(args) => import::command(&args, global, out),
        Command::Remove(args) => remove::command(&args, out),
        Command::Removed(args) => remove::list(&args, out),
        Command::Export(args) => export::command(&args, global, out),
        Command::Maintain => maintain::role(global, out),
        Command::Serve(ServeCmd::Serve) => serve::role(global, out),
        Command::Rebuild(args) => rebuild::command(&args, global, out),
        Command::Backup(args) => backup::command(&args, out),
        Command::Restore(args) => restore::command(&args, out),
        Command::Wait => ended(caller::wait(out), out),
    }
}

/// The one mapping from the class of a failure to the exit code (docs/spec/cli.md#exit-codes).
fn exit_code(class: Class) -> u8 {
    match class {
        Class::Runtime => 1,
        Class::Usage => 2,
        Class::Check => 3,
        Class::NotFound => 4,
        Class::Interrupted => 130,
    }
}

/// The exit of a command that returns a failure: its problem printed, its code from its class.
fn ended(result: Result<u8, Failure>, out: &Out) -> u8 {
    result.unwrap_or_else(|failure| failure.print(out))
}

/// The schema of one document; with no name, the name of every document, one per line. A name is one word: `rest`, the
/// words after it, refuses the command.
fn schema_json(name: Option<&str>, rest: &[String], out: &Out) -> u8 {
    let documents = doc::documents();
    let names: Vec<&str> = documents.iter().map(|d| d.name).collect();
    let Some(name) = name else {
        return out.raw(&format!("{}\n", names.join("\n")));
    };
    if !rest.is_empty() {
        let dotted = format!("{name}.{}", rest.join("."));
        let command = match names.contains(&dotted.as_str()) {
            true => format!("bigbrotr schema json {dotted}"),
            false => "bigbrotr schema json".to_owned(),
        };
        return Failure::usage(
            "schema json takes one name".into(),
            "the parts of a name are joined with dots".into(),
            vec![command],
        )
        .print(out);
    }
    match documents.iter().find(|d| d.name == name) {
        Some(d) => match serde_json::to_string_pretty(&(d.schema)()) {
            Ok(text) => out.raw(&format!("{text}\n")),
            Err(e) => Failure::internal(
                format!("the schema of {name} cannot be written"),
                e.to_string(),
            )
            .print(out),
        },
        None => Failure::usage(
            format!("no document has the name \"{name}\""),
            words(&format!("the names are {}", names.join(", ")), WIDTH).join("\n"),
            vec!["bigbrotr schema json".into()],
        )
        .print(out),
    }
}

/// The document that `schema openapi` of some release wrote to `file`.
fn openapi_of(file: &std::path::Path) -> Result<serde_json::Value, Failure> {
    let refused = |why: String| {
        Failure::usage(
            format!("{} is no document of schema openapi", file.display()),
            why,
            vec!["bigbrotr schema openapi > openapi.json".into()],
        )
    };
    let text = std::fs::read(file).map_err(|e| refused(e.to_string()))?;
    let document: serde_json::Value =
        serde_json::from_slice(&text).map_err(|e| refused(e.to_string()))?;
    if document["paths"].is_object() {
        Ok(document)
    } else {
        Err(refused("it has no \"paths\"".into()))
    }
}

/// What `doctor` takes from the settings. With settings that cannot be read it shows no guards.
fn with_file(mut cmd: StoreCmd, global: &Global) -> StoreCmd {
    let StoreCmd::Ops(OpsCmd::Doctor { facts, .. }) = &mut cmd else {
        return cmd;
    };
    facts.folders = install::wrong_folders();
    facts.compose = caller::compose().map(Into::into);
    facts.file = install::file(&global.running()).map(Box::new);
    let read = settings::alone(global).ok();
    let ranks = read.as_ref().is_some_and(Settings::ranks);
    facts.setup = Some(settings::setup_gaps(ranks));
    facts.public_without_proxy = read.as_ref().is_some_and(Settings::public_without_proxy);
    facts.config =
        read.and_then(|settings| Some(Box::new(for_store(&settings, &settings.fit().ok()?))));
    cmd
}

/// What the store takes from the settings, for a command and for the jobs of maintain: the free room that the governor of
/// collect runs with, the nights that a restore can go back, and the share of ClickHouse.
fn for_store(settings: &Settings, fit: &Fit) -> bigbrotr_store::ops::Checked {
    bigbrotr_store::ops::Checked {
        disk_free_min: settings.machine.disk_free,
        nights: settings.backup.days.0,
        clickhouse_share: fit.split.part(Service::Clickhouse),
    }
}

/// A database command: the engines from `BIGBROTR_CLICKHOUSE_URL` and `BIGBROTR_POSTGRES_URL`, never from the file.
/// After its migrations, `migrate` gives the PostgreSQL user `reader` its password from `pg_reader` of
/// `BIGBROTR_SECRETS_DIR`, at every start but `--dry-run`, which writes nothing. The step is here, not in
/// `migrations::migrate`: the test kit runs that for every test database, and the users are global on the shared engine
/// (docs/spec/code.md#isolation).
fn store(cmd: StoreCmd, global: &Global, out: &Out) -> u8 {
    let users = matches!(&cmd, StoreCmd::Migrate(m) if !m.dry_run);
    let wrong_folder = match &cmd {
        StoreCmd::Ops(OpsCmd::Doctor { facts, .. }) => facts.folders.first().cloned(),
        _ => None,
    };
    // `doctor`: whether its warnings count (`--strict`), and whether it measures the host (`--probe`).
    let doctor = match &cmd {
        StoreCmd::Ops(OpsCmd::Doctor { strict, probe, .. }) => Some((*strict, *probe)),
        _ => None,
    };
    let user = match &cmd {
        StoreCmd::Sql(_) => User::Reader,
        StoreCmd::Migrate(_) | StoreCmd::Ops(_) => User::Admin,
    };
    let ((ch, pg), runtime) = match engines_and_runtime(user, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    // Every error of the command is a `UserError::Engine`; only `set_reader` gives a `UserError::Secret`.
    let report = runtime.block_on(async {
        // A dead engine is an answer of `doctor`; any other command waits for one that starts again.
        let store = match doctor {
            Some(_) => async { Store::connect_now(&ch, &pg).await?.with_clickhouse().await }.await,
            None => Store::connect(&ch, &pg).await,
        };
        let mut store = store.map_err(UserError::Engine)?;
        if users {
            let folder = machine::disk_folder();
            store = store
                .on_disk(folder.as_deref())
                .await
                .map_err(UserError::Engine)?;
        }
        if users {
            whole_journal(&store).await.map_err(UserError::Engine)?;
        }
        let report = match cmd {
            StoreCmd::Ops(cmd) => cmd
                .run_with(&store, &mut |stop| {
                    out.step(|style| render::plan::stop(stop, style))
                })
                .await
                .map(Report::Ops),
            cmd => cmd.run(&store).await,
        }
        .map_err(UserError::Engine)?;
        if users {
            let secrets = Facts::default().secrets;
            set_reader(&store, &secrets, POSTGRES_READER).await?;
        }
        Ok(report)
    });
    match report {
        Ok(Report::Migrate(store)) => {
            out.document(&store, |style| render::migrate::migrate(&store, style))
        }
        Ok(Report::Ops(mut report)) => {
            if let (Some((strict, probe)), OpsReport::Doctor(doc)) = (doctor, &mut report) {
                let ((verdict, census, stopped, failed), sightings) = runtime.block_on(async {
                    tokio::join!(status::judged(global, pg), status::sightings(Some(&ch)))
                });
                doc.installation((verdict, census, &stopped), failed, sightings, strict);
                if probe {
                    let (host, short) = probed(global, out);
                    let short = short.into_iter().map(Short::finding).collect();
                    doc.probed(host, short, strict);
                }
            }
            match out.document(&report, |style| render::ops(&report, style)) {
            0 => report.exit_code(),
            failed => failed,
            }
        }
        Ok(Report::Sql(answer)) => match runtime.block_on(render::sql::print(answer, out)) {
            Ok(code) => code,
            Err(e) => Failure::store(&e).print(out),
        },
        Err(UserError::Engine(e)) => {
            let mut failure = stopped(wrong_folder, &e);
            // A slow disk can be why an engine does not answer.
            if doctor.is_some_and(|(_, probe)| probe) && e.problem().engine.is_some() {
                let (host, short) = probed(global, out);
                let problem = &mut failure.problem;
                let speeds = render::host::speeds(&host).join(", ");
                problem.detail = format!("{}\nthe probe of this host: {speeds}", problem.detail);
                for finding in short.into_iter().map(Short::finding) {
                    problem.detail = format!("{}\n{}", problem.detail, finding.detail);
                    problem.fix.extend(finding.fix);
                }
            }
            failure.print(out)
        }
        // A file that is missing or breaks the file rules: a retry without a change fails again, exit 2. The text
        // names the path and the rule, never a byte of the file (`secret::read_secret`).
        Err(e @ UserError::Secret { .. }) => Failure::config(
            "the secret file of a user cannot be used".into(),
            format!("{e}; the migrations ran, and the user has no password of it"),
            vec![
                "write the secret file (one line, the password; owned by the uid that runs bigbrotr, mode 0600), \
                 then run bigbrotr migrate again"
                    .into(),
            ],
        )
        .print(out),
    }
}

/// The probe of `doctor --probe` for the relays of the file of `-c`, with each part of the host that does not carry
/// them. A file with an error, which `doctor` names itself, gives the numbers alone.
fn probed(global: &Global, out: &Out) -> (HostProbe, Vec<Short>) {
    if out.style().tty && !out.style().quiet {
        out.line(machine::probe::RUNS);
    }
    let settings = settings::alone(global).ok();
    let data = settings
        .as_ref()
        .unwrap_or(settings::defaults())
        .machine
        .data
        .0
        .clone();
    let measured = machine::probe::measure(&data);
    let fit = settings.as_ref().and_then(|settings| settings.fit().ok());
    let need = settings.zip(fit);
    let need = need.map(|(settings, fit)| Need::of(&settings, &fit, machine::cores()));
    let (host, mut short) = measured.judge(need.as_ref());
    short.extend(need.and_then(|need| measured.memory_short(&need)));
    (host, short)
}

/// The failure of a database command that ended with `e`. An engine that cannot write in its folder does not start, so
/// beside one that does not answer, the only problem that names an engine, the `wrong` folder is what to mend first;
/// every other error is its own.
fn stopped(wrong: Option<WrongFolder>, e: &Error) -> Failure {
    let problem = e.problem();
    match wrong {
        Some(folder) if problem.engine.is_some() => Failure::config(
            folder.detail,
            format!(
                "a service of this installation cannot write in it, and doctor stopped: {}",
                problem.title
            ),
            folder.fix,
        ),
        _ => Failure::store(e),
    }
}

/// The reference of the `bb.*` views, read from the database of `BIGBROTR_CLICKHOUSE_URL`, whose user needs only the
/// grants of `reader`; `BIGBROTR_POSTGRES_URL` gives the schema lock and the ledger (docs/spec/cli.md#short-commands).
fn schema_docs(out: &Out) -> u8 {
    let ((ch, pg), runtime) = match engines_and_runtime(User::Reader, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let text = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        bigbrotr_store::migrations::schema::docs(&store).await
    });
    match text {
        Ok(text) => out.raw(&text),
        Err(e) => Failure::store(&e).print(out),
    }
}

/// The settings of this installation and what they become. `Err` is the exit code after the problem, whose title ends
/// with `without`: what the command cannot do without them.
fn read_settings(global: &Global, out: &Out, without: &str) -> Result<(Settings, Fit), u8> {
    let path = global.running();
    let read = settings::alone(global).and_then(|settings| {
        let fit = settings.fit().map_err(settings::whole)?;
        Ok((settings, fit))
    });
    read.map_err(|errors| {
        let mut failure = settings::refused(&path, &errors);
        failure.problem.title = format!("{}, so {without}", failure.problem.title);
        failure.print(out)
    })
}

/// The settings for a command that only reads the databases, which no error in them stops: then it goes by the defaults,
/// and one line of the log says so.
fn settings_to_read(global: &Global) -> (Settings, Fit) {
    let path = global.running();
    let settings = settings::alone(global).unwrap_or_else(|errors| {
        let error = errors.first().map(ToString::to_string).unwrap_or_default();
        tracing::warn!(file = %path.display(), %error, "the settings have an error: this answer goes by the defaults");
        Settings::default()
    });
    let fit = settings.fit().unwrap_or_else(|_| {
        let seeds = settings::seeds::Seeds::none();
        Fit::of(&settings, settings.memory(&seeds), &seeds)
    });
    (settings, fit)
}

/// What a command that reads the engines says with no address of them: it runs in no installation.
fn no_installation(missing: &str) -> Failure {
    Failure::new(
        Class::Usage,
        ProblemType::EngineUrl,
        "this command needs a running installation".into(),
        format!("{missing} is not set; ./bigbrotr sets it"),
        vec!["in the install folder: ./bigbrotr status".into()],
    )
}

/// A variable of the environment; one that is not UTF-8 counts as not set.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The engine URLs from the environment, with the login of the ClickHouse user `user`; `Err` is the exit code after
/// the problem is printed.
fn engines(user: User, out: &Out) -> Result<(String, String), u8> {
    let read = || -> Result<_, login::Refused> {
        Ok((login::clickhouse(user, &env)?, login::postgres(&env)?))
    };
    let missing = match read() {
        Ok((Some(ch), Some(pg))) => return Ok((ch, pg)),
        Ok((None, Some(_))) => "BIGBROTR_CLICKHOUSE_URL",
        Ok((Some(_), None)) => "BIGBROTR_POSTGRES_URL",
        Ok((None, None)) => "BIGBROTR_CLICKHOUSE_URL or BIGBROTR_POSTGRES_URL",
        Err(refused) => return Err(Failure::from(refused).print(out)),
    };
    Err(no_installation(missing).print(out))
}

/// `BIGBROTR_POSTGRES_URL` with its login, for a command that reads PostgreSQL alone.
fn postgres_url() -> Result<String, Failure> {
    login::postgres(&env)?.ok_or_else(|| no_installation("BIGBROTR_POSTGRES_URL"))
}

/// Why the engines of the environment hold a record that this binary cannot use; `None` also where none answers, and for
/// each refusal that `migrate` or the files of `apply` mend.
fn refused_record(out: &Out) -> Option<bigbrotr_store::Error> {
    let postgres = login::postgres(&env).ok()??;
    let clickhouse = login::clickhouse_that_counts(&env);
    runtime(out).ok()?.block_on(async {
        let c = Coordination::connect_now(&postgres).await.ok()?;
        let refused = migrations::refused(&c, clickhouse.as_deref()).await;
        refused.filter(bigbrotr_store::Error::of_another_record)
    })
}

/// The async runtime of a command that talks to the engines or the relays.
fn runtime(out: &Out) -> Result<tokio::runtime::Runtime, u8> {
    started().map_err(|failure| failure.print(out))
}

fn started() -> Result<tokio::runtime::Runtime, Failure> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build();
    runtime.map_err(|e| Failure::internal("the async runtime does not start".into(), e.to_string()))
}

/// The engine URLs and the runtime of a command that talks to the engines: the preamble of every such command. `Err`
/// is the exit code after the problem is printed.
fn engines_and_runtime(
    user: User,
    out: &Out,
) -> Result<((String, String), tokio::runtime::Runtime), u8> {
    let urls = engines(user, out)?;
    Ok((urls, runtime(out)?))
}

/// Runs `work` on a store of the engines of the environment, as the ClickHouse user `user`; `Err` is the exit code after
/// the problem.
fn with_store<T>(
    user: User,
    out: &Out,
    work: impl AsyncFnOnce(Store) -> Result<T, Failure>,
) -> Result<T, u8> {
    let ((ch, pg), runtime) = engines_and_runtime(user, out)?;
    runtime
        .block_on(async {
            let store = Store::connect(&ch, &pg)
                .await
                .map_err(|e| Failure::store(&e))?;
            // The reads of a person who went away end with it.
            work(match user {
                User::Reader => store.ending_dropped_reads(),
                _ => store,
            })
            .await
        })
        .map_err(|failure| failure.print(out))
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::Sought;
    use bigbrotr_query::ReadError;
    use bigbrotr_store::Error;
    use bigbrotr_store::locator::Incomplete;
    use bigbrotr_store::locator::Locator;

    use super::*;
    use clap::Parser as _;

    // Property: each class of failure exits with its code, and "cannot answer" is never "not found": an
    // `index-incomplete` problem exits 1, a `not-found` problem 4. Source of truth: the table of
    // docs/spec/cli.md#exit-codes and its line "with an incomplete id index a command never says not found";
    // docs/spec/api.md#errors for the types and statuses.
    #[test]
    fn failure_classes() {
        let incomplete = Failure::read(&ReadError::IndexIncomplete(Incomplete {
            locator: Locator::Ids,
            progress: Some(62),
        }));
        assert_eq!(exit_code(incomplete.class), 1);
        assert_eq!(incomplete.problem.kind, "/guide#index-incomplete");
        assert_eq!(incomplete.problem.status, 503);
        let missing =
            Failure::not_found(Sought::Event, "no event".into(), String::new(), Vec::new());
        assert_eq!(exit_code(missing.class), 4);
        assert_eq!(missing.problem.kind, "/guide#not-found");
        assert_eq!(missing.problem.status, 404);
        assert_eq!(
            exit_code(Failure::usage(String::new(), String::new(), Vec::new()).class),
            2
        );
        assert_eq!(exit_code(Class::Check), 3);
    }

    // Property: a wrong bind folder hides no error of doctor but that of an engine that does not answer: Ctrl-C is
    // 130 and `interrupted`, an epoch in flight keeps its own words and its exit 1. Source of truth: the table of
    // docs/spec/cli.md#exit-codes. The engine that is down is a case of the process test of the bind folders.
    #[test]
    fn a_wrong_folder_hides_no_other_error() {
        let folder = WrongFolder {
            path: "/data/backups".into(),
            detail: "the folder /data/backups is owned by uid 0".into(),
            fix: vec!["sudo chown -R 1000:1000 /data/backups".into()],
        };
        let interrupted = Error::Interrupted {
            done: "nothing was written".into(),
            fix: "run it again".into(),
        };
        let in_flight = Error::EpochInFlight {
            epoch: Some(1),
            waited_s: 300,
        };
        for (e, class) in [
            (interrupted, Class::Interrupted),
            (in_flight, Class::Runtime),
        ] {
            let failure = stopped(Some(folder.clone()), &e);
            assert_eq!(exit_code(failure.class), exit_code(class), "{e}");
            assert_eq!(failure.problem.title, e.problem().title);
        }
    }

    // Property: each failure that a crate or this binary builds exits with the code that the table of the problem types
    // gives its type. Source of truth: the columns `type`, `status` and `exit` of the CLI table of
    // docs/spec/api.md#errors, read from the file.
    #[test]
    fn exit_of_each_type_is_the_table() {
        let api = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/api.md"),
        )
        .unwrap();
        let rows: Vec<Vec<&str>> = api
            .split_once("| type | status | exit | When |")
            .unwrap()
            .1
            .lines()
            .skip(2)
            .take_while(|l| l.starts_with('|'))
            .map(|l| l.split('|').map(str::trim).collect())
            .collect();
        // The exits of a cell: `1; 2 for a refused login`.
        let exits = |cell: &str| -> Vec<u8> {
            cell.split(|c: char| !c.is_ascii_digit())
                .filter_map(|n| n.parse().ok())
                .collect()
        };
        let text = || "x".to_owned();
        let store = [
            Error::Url {
                engine: bigbrotr_store::Engine::ClickHouse,
                reason: "x",
            },
            Error::CollectLocked,
            Error::CollectFenced,
            Error::CensusLocked,
            Error::Import {
                run: std::num::NonZeroU16::MIN,
                reason: "x",
            },
            Error::NoRelay { relay: 1 },
            Error::Timeout {
                at: text(),
                after_s: 5,
            },
            Error::EpochInFlight {
                epoch: Some(1),
                waited_s: 300,
            },
            Error::Behind { details: vec![] },
            Error::Newer {
                engine: bigbrotr_store::Engine::ClickHouse,
                ledger: 2,
                known: 1,
            },
            Error::NoBackupTarget,
            Error::BackupRefused {
                reason: text(),
                fix: text(),
            },
            Error::RestoreRefused {
                reason: text(),
                fix: text(),
            },
            Error::BackupFailed {
                detail: text(),
                fix: text(),
            },
            Error::RestoreFailed {
                detail: text(),
                fix: text(),
            },
            Error::ChainHeld {
                table: "events",
                form: "chain",
            },
            Error::SchemaHeld {
                waited_s: 300,
                holders: vec![],
            },
            Error::MigrateRefused {
                reason: text(),
                fix: text(),
            },
            Error::LocatorRows {
                table: "ids",
                lacks: 1,
            },
            Error::SecretNamed { kind: 62 },
            Error::SqlFailed {
                detail: text(),
                fix: text(),
            },
            Error::SqlOutFailed {
                reason: text(),
                fix: text(),
            },
            Error::Interrupted {
                done: text(),
                fix: text(),
            },
            Error::SqlRefused {
                reason: text(),
                fix: text(),
            },
        ];
        let mut failures: Vec<Failure> = store.iter().map(Failure::store).collect();
        for (class, kind) in [
            (Class::Usage, ProblemType::ExportRefused),
            (Class::Runtime, ProblemType::ExportFailed),
            (Class::Usage, ProblemType::ImportRefused),
            (Class::Runtime, ProblemType::ImportStopped),
        ] {
            failures.push(Failure::new(class, kind, text(), text(), Vec::new()));
        }
        failures.push(Failure::usage(text(), text(), Vec::new()));
        failures.push(Failure::config(text(), text(), Vec::new()));
        failures.push(Failure::internal(text(), text()));
        let mut seen = 0;
        for f in &failures {
            let kind = f.problem.kind.trim_start_matches("/guide#");
            let row = rows
                .iter()
                .find(|r| r[1].split(", ").any(|t| t == format!("`{kind}`")))
                .unwrap_or_else(|| panic!("{kind} has no row"));
            assert_eq!(row[2], f.problem.status.to_string(), "{kind}");
            let exit = exit_code(f.class);
            assert!(exits(row[3]).contains(&exit), "{kind}: {exit}, {}", row[3]);
            seen += 1;
        }
        assert_eq!(seen, 31);
    }

    // Property: a refused word of the command line that is or holds a secret key comes back cut to its prefix, in
    // either case and beside other text; a text with none is unchanged. Source of truth: docs/spec/security.md#output;
    // the secret key of the NIP-19 test vector.
    #[test]
    fn secret_key_is_cut() {
        let nsec = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
        for (text, want) in [
            (
                format!("'{nsec}' is no day"),
                "'nsec1…' is no day".to_owned(),
            ),
            (
                format!("nostr:{} {nsec}", nsec.to_uppercase()),
                "nostr:NSEC1… nsec1…".to_owned(),
            ),
            ("è nsec1".to_owned(), "è nsec1…".to_owned()),
            (
                "'2027-13' is no month".to_owned(),
                "'2027-13' is no month".to_owned(),
            ),
        ] {
            assert_eq!(no_secret(&text), want);
        }
    }

    /// What `with_file` gives `doctor` of a file with `text`.
    fn facts(text: &str) -> bigbrotr_store::ops::Facts {
        let name = format!(
            "bigbrotr-facts-{}-{:?}.toml",
            std::process::id(),
            std::thread::current().id()
        );
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, text).unwrap();
        let args = ["bigbrotr", "-c", path.to_str().unwrap(), "doctor"];
        let cli = Cli::try_parse_from(args).unwrap();
        let Command::Store(cmd) = cli.command else {
            panic!("{args:?} is not a store command");
        };
        let cmd = with_file(cmd, &cli.global);
        let _ = std::fs::remove_file(&path);
        match cmd {
            StoreCmd::Ops(OpsCmd::Doctor { facts, .. }) => facts,
            other => panic!("{args:?} gave {other:?}"),
        }
    }

    // Property: `doctor` says that there is no ranking, until the file has the keys that it starts from.
    #[test]
    fn doctor_takes_the_ranking_gap_of_the_file() {
        let seed = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
        for (text, want) in [
            ("", true),
            (&format!("[rank]\nseeds = [\"{seed}\"]\n"), false),
        ] {
            let gaps = facts(text).setup.unwrap();
            let is_open =
                |gap: &bigbrotr_core::doc::SetupGap| gap.id == bigbrotr_core::doc::SetupId::Ranking;
            assert_eq!(gaps.iter().any(is_open), want, "{text}: {gaps:?}");
        }
    }
}
