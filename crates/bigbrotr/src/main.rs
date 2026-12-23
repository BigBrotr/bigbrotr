//! The `bigbrotr` binary: parse, dispatch, map errors to exit codes (docs/spec/code.md#workspace).

mod alerts;
mod around;
mod census;
mod cli;
mod collect;
mod config;
mod date;
mod deploy;
mod doc;
mod event;
mod host;
mod https;
mod init;
mod key;
mod login;
mod logs;
mod machine;
mod maintain;
mod metrics;
mod open;
mod probe;
mod prune;
mod read;
mod rebuild;
// The SQL rows of the read tests, shared with the process tests of `tests/read.rs`.
#[cfg(test)]
#[path = "../tests/common/record.rs"]
mod record;
mod relay;
mod render;
mod report;
mod restore;
mod serve;
mod status;
mod token;
mod transfer;
#[cfg(test)]
mod turns;
mod upgrade;

use std::process::ExitCode;

use bigbrotr_census::CensusCmd;
use bigbrotr_core::doc::{ProblemDoc, ProblemType, Sought};
use bigbrotr_jobs::JobsCmd;
use bigbrotr_serve::ServeCmd;
use bigbrotr_store::migrations::Machine;
use bigbrotr_store::migrations::users::{USERS, UserError, set_users};
use bigbrotr_store::ops::backup::list::{ListDoc, NOT_ITS_CURSOR};
use bigbrotr_store::ops::backup::{self, BackupCmd};
use bigbrotr_store::ops::page::Page;
use bigbrotr_store::ops::restore::whole;
use bigbrotr_store::ops::{APPLY, Facts, OpsCmd, OpsReport, Plan};
use bigbrotr_store::{Error, Report, Store, StoreCmd};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{CommandFactory, Parser};

use cli::{
    Class, Cli, Command, ConfigCmd, Failure, Global, NotifyCmd, Out, RelayCmd, Role, SchemaCmd,
};
use config::Service;
use config::exposed::ExposedDoc;
use doc::ConfigCheckDoc;
use login::User;
use render::screen::{WIDTH, words};

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => return ExitCode::from(usage(e)),
    };
    logs::init(&cli.global, cli.command.role().is_some());
    let out = Out::new(&cli.global);
    if let Some(role) = cli.command.role() {
        out.role(role);
    }
    ExitCode::from(run(cli.command, &cli.global, &out))
}

/// clap's own text on stderr (help and version on stdout, exit 0); a usage error exits 2 and an unknown question of
/// `stats` 4, with `--json` also as a problem document.
fn usage(mut e: clap::Error) -> u8 {
    if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
        return match e.print() {
            Ok(()) => 0,
            Err(_) => 1,
        };
    }
    suggest_command(&mut e);
    let whole = e.to_string();
    let detail = no_secret(&whole);
    if detail == whole {
        let _ = e.print();
    } else {
        eprint!("{detail}");
    }
    let wrong = read::no_question(&e).unwrap_or_else(|| {
        Failure::usage(
            "wrong usage".into(),
            detail
                .lines()
                .next()
                .unwrap_or_default()
                .trim_start_matches("error: ")
                .to_owned(),
            vec!["bigbrotr --help".into()],
        )
    });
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
/// (`maintain` before `rebuild id_index`): that command. A word that is no command of a group (`schema nope`): all the
/// commands of the group; clap names only one that is near to the word.
fn suggest_command(e: &mut clap::Error) {
    let tip = match e.get(ContextKind::InvalidArg) {
        Some(ContextValue::String(word)) => Cli::command()
            .find_subcommand(word)
            .map(|_| format!("a command of this name exists: 'bigbrotr {word}'")),
        _ if e.kind() == ErrorKind::InvalidSubcommand => commands_of_group(e),
        _ => None,
    };
    if let Some(tip) = tip {
        e.insert(
            ContextKind::Suggested,
            ContextValue::StyledStrs(vec![tip.into()]),
        );
    }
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
    let root = Cli::command();
    let group = path
        .iter()
        .try_fold(&root, |group, word| group.find_subcommand(word))?;
    let names: Vec<&str> = group.get_subcommands().map(|c| c.get_name()).collect();
    (!path.is_empty()).then(|| format!("bigbrotr {} takes {}", path.join(" "), names.join(", ")))
}

fn run(command: Command, global: &Global, out: &Out) -> u8 {
    match command {
        Command::Config(ConfigCmd::Check {
            file,
            strict,
            kinds,
        }) => {
            let path = file.unwrap_or_else(|| global.config.clone());
            let seeds = config::seeds::Seeds::load();
            let root = std::path::Path::new("/");
            let doc = config_check(&path, seeds, deploy::env::variable, root, strict, &kinds);
            match out.document(&doc, |style| render::config_check(&doc, style)) {
                0 => doc.exit(),
                failed => failed,
            }
        }
        Command::Init(args) => ended(init::command(&args, out), out),
        Command::Schema(SchemaCmd::Json { name, rest }) => schema_json(name.as_deref(), &rest, out),
        Command::Schema(SchemaCmd::Metrics) => out.raw(&metrics::markdown(&metrics::reference(
            &metrics::reference_registry(),
        ))),
        Command::Schema(SchemaCmd::Docs) => schema_docs(out),
        Command::Schema(SchemaCmd::Config) => {
            let doc = config::ConfigKeysDoc::new();
            out.document(&doc, |_| render::reference::config_keys(&doc))
        }
        Command::Schema(SchemaCmd::Alerts) => {
            let doc = alerts::AlertRulesDoc::new();
            out.document(&doc, |_| render::reference::alert_rules(&doc))
        }
        Command::Schema(SchemaCmd::Openapi) => Failure::unbuilt("schema openapi").print(out),
        Command::Store(StoreCmd::Ops(OpsCmd::Prune(args))) => prune::command(args, global, out),
        Command::Store(StoreCmd::Ops(OpsCmd::Restore(args))) => restore::command(args, global, out),
        Command::Store(StoreCmd::Ops(OpsCmd::Backup(BackupCmd::List { from, page, facts }))) => {
            backup_list(from.as_deref(), &page, &facts, out)
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Doctor {
            full,
            strict,
            report: true,
            ..
        })) => report::command(full, strict, global, out),
        Command::Store(cmd) => {
            if matches!(cmd, StoreCmd::Ops(OpsCmd::Doctor { .. }))
                && let Some(refused) = deploy::foreign_folder(&global.config)
            {
                return refused.print(out);
            }
            store(
                with_file(cmd, global, config::seeds::Seeds::load),
                global,
                out,
            )
        }
        Command::Collect => metrics::serving(Role::Collect, out, |handles| {
            collect::role(&global.config, out, handles)
        }),
        Command::Health { role } => metrics::health(role, out),
        Command::Census(CensusCmd::Census) => census::role(global, out),
        Command::Relay(RelayCmd::Check { relay, store }) => {
            probe::command(&relay, store, global, out)
        }
        Command::Status(args) => status::command(args, global, out),
        Command::Upgrade(args) => upgrade::command(&args, global, out),
        Command::Config(ConfigCmd::Env) => ended(deploy::config_env(global, out), out),
        Command::Completions { shell } => ended(deploy::completions(shell, out), out),
        // The commands below read their arguments, refuse what no retry can change, and say that this build does not
        // run them yet; the work of each is the issue named on its line.
        Command::Relay(RelayCmd::Sync(args)) => relay::sync(&args, out),
        Command::Event(args) => event::command(&args, out),
        Command::Relay(RelayCmd::List(args)) => relay::list(&args, global, out),
        Command::Relay(RelayCmd::Show(args)) => relay::show(&args, global, out),
        Command::Relay(RelayCmd::Add(args)) => relay::add(&args, global, out),
        Command::Relay(RelayCmd::Block(args)) => relay::block(&args, out),
        Command::Relay(RelayCmd::Unblock { relay }) => relay::unblock(&relay, out),
        Command::Relay(RelayCmd::Discover(args)) => relay::discover(&args, out),
        Command::Relay(RelayCmd::Normalize { urls }) => relay::normalize(&urls, out),
        Command::Key(cmd) => key::command(cmd, global, out),
        Command::Token(cmd) => ended(token::command(&cmd, out), out),
        Command::Open { token } => ended(open::command(token.as_deref(), out), out),
        Command::Notify(NotifyCmd::Test) => alerts::notify::by_hand::command(global, out),
        // #705: the decision and the reload of the relay map.
        Command::Relay(RelayCmd::Alias(args)) => relay::alias(&args, out),
        // #702: the documents of the query core.
        Command::Author(args) => ended(read::author(&args), out),
        Command::Coverage(args) => ended(read::coverage(&args), out),
        Command::Query(args) => read::query(&args, global, out),
        Command::Stats(cmd) => ended(read::stats(&cmd), out),
        Command::Jobs(JobsCmd::Io(cmd)) => transfer::command(cmd, global, out),
        Command::Maintain => maintain::role(global, out),
        Command::Serve(ServeCmd::Serve) => serve::role(global, out),
        Command::Rebuild(args) => rebuild::command(&args, global, out),
    }
}

/// The document of `config check` for the file at `path`, with the seed list `seeds` (`Seeds::load`) and the setup
/// variables that `env` gives; `/proc` and `/sys` of the machine are under `root`; `strict` and `kinds` are its flags.
/// With no file at `path` that is the one error: the secret files belong to an installation that is not there.
fn config_check(
    path: &std::path::Path,
    seeds: Option<Result<config::seeds::Seeds, String>>,
    env: impl Fn(&str) -> Option<String>,
    root: &std::path::Path,
    strict: bool,
    kinds: &[u16],
) -> ConfigCheckDoc {
    let mut checked = config::check(path, date::today(), seeds.clone());
    checked.key_files(&env);
    let around = around::compare(&mut checked, &env, root);
    let (setup, secret_files) = config::setup_gaps(&env);
    let setup = setup.iter().map(render::form::gap).collect();
    if !checked.errors.iter().any(|f| f.rule == config::NO_FILE) {
        checked.errors.extend(secret_files);
    }
    let install = deploy::check(&mut checked).map(|(files, now)| doc::Install {
        files,
        applied: around::applied(&now, &env, &mut checked.notes),
        changes: around::changed(&mut checked, deploy::last_file(seeds), &env),
        public_name: deploy::env::public_name(),
    });
    let exposed = checked.valid.as_ref().map(|(config, _)| {
        let (proxied, name) = (deploy::env::proxied(), deploy::env::public_name());
        ExposedDoc::of(config, proxied, name.is_some())
    });
    let path = path.display().to_string();
    ConfigCheckDoc {
        exposed,
        ..ConfigCheckDoc::new(path, checked, around, strict, kinds, setup, install)
    }
}

/// The reference of `event`: an event id or an address, never an author. The reason of a refusal never holds the
/// input: it can be a secret key (docs/spec/security.md#output).
fn event_reference(text: &str) -> Result<bigbrotr_core::nip19::Input, Failure> {
    use bigbrotr_core::nip19::{Input, decode};
    let refuse = |reason: String| {
        Failure::usage(
            "the event reference is not valid".into(),
            reason,
            vec!["write the event as hex, note1…, nevent1…, naddr1… or kind:pubkey:d".into()],
        )
    };
    match decode(text.trim()) {
        Ok(Input::Author(_)) => Err(refuse(
            "an author reference names no event: bigbrotr author takes it (v0.4)".into(),
        )),
        Ok(input) => Ok(input),
        Err(bad) => Err(refuse(format!("the reference is refused: {bad}"))),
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

/// What the store commands whose `Facts` carry the file of `-c` take from it (`doctor`, `backup run`, `backup verify`;
/// docs/spec/deploy.md#backup): `of_store`, and for `doctor` whether a public serve has a proxy in front. Without a
/// checked file `backup verify` refuses and `doctor` shows no
/// guards. `seeds` is `Seeds::load`; a test gives its own list, because it cannot set `BIGBROTR_SEEDS` and this build
/// may ship none.
fn with_file(
    mut cmd: StoreCmd,
    global: &Global,
    seeds: impl FnOnce() -> Option<Result<config::seeds::Seeds, String>>,
) -> StoreCmd {
    use bigbrotr_store::ops::OpsCmd;
    use bigbrotr_store::ops::backup::BackupCmd;
    if let StoreCmd::Ops(OpsCmd::Doctor { facts, .. }) = &mut cmd {
        facts.setup = Some(config::setup_gaps(deploy::env::variable).0);
        facts.file = deploy::file(&global.config).map(Box::new);
    }
    let (StoreCmd::Ops(OpsCmd::Doctor { facts, .. })
    | StoreCmd::Ops(OpsCmd::Backup(BackupCmd::Run { facts, .. }))
    | StoreCmd::Ops(OpsCmd::Backup(BackupCmd::Verify { facts, .. }))) = &mut cmd
    else {
        return cmd;
    };
    let checked = config::check(&global.config, date::today(), seeds());
    facts.public_without_proxy = checked.valid.as_ref().is_some_and(|(config, _)| {
        config::serve::public_without_proxy(&config.serve, deploy::env::proxied())
    });
    facts.config = of_store(checked);
    cmd
}

/// What the store takes from the file of `-c`: the `disk_free_min` that collect's governor runs with, read by the same
/// check, and the ClickHouse share. `None`: the file was not read or did not pass its check.
fn file_of_store(
    global: &Global,
    seeds: Option<Result<config::seeds::Seeds, String>>,
) -> Option<bigbrotr_store::ops::Checked> {
    of_store(config::check(&global.config, date::today(), seeds))
}

fn of_store(checked: config::Checked) -> Option<bigbrotr_store::ops::Checked> {
    checked.valid.map(|(c, d)| bigbrotr_store::ops::Checked {
        disk_free_min: c.disk_free_min.of_store(),
        clickhouse_share: d.split.clickhouse,
    })
}

/// What the user step of `migrate` sets the reader limits from (docs/spec/flow.md#reader-limits): the ClickHouse share
/// of the file of `-c` and the cores that `config env` gives ClickHouse. `migrate` starts from its keys as every role:
/// `Err` is the exit code of one that does not start. `None` for every other command.
fn machine(cmd: &StoreCmd, global: &Global, out: &Out) -> Result<Option<Machine>, u8> {
    if !matches!(cmd, StoreCmd::Migrate(m) if !m.dry_run) {
        return Ok(None);
    }
    let (file, today) = (&global.config, date::today());
    let config = config::for_role(file, Service::Migrate, today, None)
        .map_err(|errors| config::refused(file, &errors).print(out))?
        .config;
    Ok(config.memory.map(|memory| Machine {
        clickhouse_share: config::Split::of(memory, config.helpers()).clickhouse,
        cores: config::Cpus::of(config.cores.of(machine::cores())).of_clickhouse(),
    }))
}

/// A database command: the engines from `BIGBROTR_CLICKHOUSE_URL` and `BIGBROTR_POSTGRES_URL`, never from the file
/// (docs/spec/config.md#tables). After its migrations, `migrate` runs the user step (docs/spec/deploy.md#secrets):
/// each SQL user of `USERS` takes its password from `ch_<user>` of `BIGBROTR_SECRETS_DIR`, at every start but
/// `--dry-run`, which writes nothing. The step is here, not in `migrations::migrate`: the test kit runs that for every
/// test database, and SQL users are global on the shared engine (docs/spec/code.md#isolation).
fn store(cmd: StoreCmd, global: &Global, out: &Out) -> u8 {
    let users = matches!(&cmd, StoreCmd::Migrate(m) if !m.dry_run);
    let machine = match machine(&cmd, global, out) {
        Ok(machine) => machine,
        Err(code) => return code,
    };
    let dry_run = matches!(&cmd, StoreCmd::Migrate(m) if m.dry_run);
    let config = dry_run.then(|| config::changes(&global.config, date::today()));
    let user = match &cmd {
        StoreCmd::Sql(_) => User::Reader,
        StoreCmd::Migrate(_) | StoreCmd::Ops(_) => User::Admin,
    };
    let ((ch, pg), runtime) = match engines_and_runtime(user, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    // Every error of the command is a `UserError::Engine`; only the user step gives a `UserError::Secret`.
    let report = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await.map_err(UserError::Engine)?;
        if users {
            whole(&store).await.map_err(UserError::Engine)?;
        }
        let report = match cmd {
            StoreCmd::Ops(cmd) => {
                let begin = &mut |plan: &Plan| out.step(|style| render::plan::begin(plan, style));
                cmd.run_with(&store, begin).await.map(Report::Ops)
            }
            cmd => cmd.run(&store).await,
        }
        .map_err(UserError::Engine)?;
        if users {
            set_users(&store, &Facts::default().secrets, &USERS, machine).await?;
        }
        Ok(report)
    });
    match report {
        Ok(Report::Migrate(store)) => {
            let doc = doc::MigrateDoc { store, config };
            out.document(&doc, |style| render::migrate::migrate(&doc, style))
        }
        Ok(Report::Ops(report)) => match out.document(&report, |style| render::ops(&report, style))
        {
            0 => report.exit_code(),
            failed => failed,
        },
        Ok(Report::Sql(answer)) => match runtime.block_on(render::sql::print(answer, out)) {
            Ok(code) => code,
            Err(e) => Failure::store(&e).print(out),
        },
        Err(UserError::Engine(e)) => Failure::store(&e).print(out),
        // A file that is missing or breaks the file rules: a retry without a change fails again, exit 2. The text
        // names the path and the rule, never a byte of the file (`secret::read_secret`). It claims nothing about the
        // users: the migrations of this run may have created one, or set the password of `reader`, with the password
        // of the engine URL (docs/spec/code.md#isolation).
        Err(e @ UserError::Secret { .. }) => Failure::config(
            "a secret file of the user step cannot be used".into(),
            format!("{e}; the migrations ran, and the user step set no password"),
            vec![
                "write the secret file (one line, the password; owned by the uid that runs bigbrotr, mode 0600), \
                 then run bigbrotr migrate again"
                    .into(),
            ],
        )
        .print(out),
    }
}

/// `backup list`: the command of the store once a page (docs/spec/cli.md#backup).
fn backup_list(from: Option<&str>, page: &Page, facts: &Facts, out: &Out) -> u8 {
    fn listed(report: &OpsReport) -> Option<&ListDoc> {
        match report {
            OpsReport::Backup(backup::Report::List(doc)) => Some(doc),
            _ => None,
        }
    }
    with_store(User::Admin, out, async |store| {
        out.pages(
            page,
            async |cursor| {
                let page = Page {
                    cursor: cursor.map(str::to_owned),
                    ..page.clone()
                };
                let (from, facts) = (from.map(str::to_owned), facts.clone());
                OpsCmd::Backup(BackupCmd::List { from, page, facts })
                    .run(&store)
                    .await
                    .map_err(|e| Failure::store(&e))
            },
            |report| listed(report)?.next.as_ref(),
            |report, style, listing| {
                listed(report)
                    .map_or_else(String::new, |doc| render::backup::list(doc, style, listing))
            },
        )
        .await
    })
    .unwrap_or_else(|code| code)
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

/// What the file of `-c` gives, checked as `config check` checks it. `Err` is the exit code after the problem, whose
/// title ends with `without`: what the command cannot do without the file.
fn derived(global: &Global, out: &Out, without: &str) -> Result<config::Derived, u8> {
    checked_file(global, out, without).map(|(_, derived)| derived)
}

/// `derived`, and the file itself.
fn checked_file(
    global: &Global,
    out: &Out,
    without: &str,
) -> Result<(config::Config, config::Derived), u8> {
    let seeds = config::seeds::Seeds::load();
    let checked = config::check(&global.config, date::today(), seeds);
    match checked.valid {
        Some(file) => Ok(file),
        None => Err(file_error(global, &checked.errors, without).print(out)),
    }
}

/// The failure of a command that a file with `errors` stops; `without`: what it cannot do.
fn file_error(global: &Global, errors: &[config::Finding], without: &str) -> Failure {
    let file = global.config.display();
    Failure::config(
        format!("{file} has an error, so {without}"),
        errors
            .first()
            .map_or_else(String::new, |f| f.message.clone()),
        vec![format!("bigbrotr config check -c {file}")],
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
        Ok((None, None)) => "BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL",
        Err(refused) => return Err(Failure::from(refused).print(out)),
    };
    Err(Failure::new(
        Class::Usage,
        ProblemType::EngineUrl,
        format!("{missing} not set"),
        "the engine addresses come from the environment, never from bigbrotr.toml".into(),
        vec![
            "set BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL (docs/spec/deploy.md#compose)"
                .into(),
        ],
    )
    .print(out))
}

/// `BIGBROTR_POSTGRES_URL` with its login, for a command that reads PostgreSQL alone; `why` says what it reads there.
fn postgres_url(why: &str) -> Result<String, Failure> {
    login::postgres(&env)?.ok_or_else(|| {
        Failure::new(
            Class::Usage,
            ProblemType::EngineUrl,
            "BIGBROTR_POSTGRES_URL not set".into(),
            format!("{why}; the address comes from the environment"),
            vec!["set BIGBROTR_POSTGRES_URL (docs/spec/deploy.md#compose)".into()],
        )
    })
}

/// The async runtime of a command that talks to the engines or the relays.
fn runtime(out: &Out) -> Result<tokio::runtime::Runtime, u8> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            Failure::internal("the async runtime does not start".into(), e.to_string()).print(out)
        })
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
            work(store).await
        })
        .map_err(|failure| failure.print(out))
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
    let (kind, title, fix): (_, String, _) = match e {
        Error::Url { .. } => (
            ProblemType::EngineUrl,
            "an engine URL cannot be read".into(),
            "check BIGBROTR_CLICKHOUSE_URL and BIGBROTR_POSTGRES_URL",
        ),
        // A refused login is not an engine that does not answer: the fix is the URL or the secret file, not the engine.
        Error::ClickHouse { source, .. } if clickhouse_refused(&source.to_string()) => (
            ProblemType::StoreUnavailable,
            "ClickHouse refused the login".into(),
            "check the user and password in BIGBROTR_CLICKHOUSE_URL; when it names no user, the password in secrets/ch_<user>",
        ),
        // The user logs in but lacks a grant that a migration gives (found in #1180).
        Error::ClickHouse { source, .. } if clickhouse_denied(&source.to_string()) => (
            ProblemType::StorePrivilege,
            format!(
                "the ClickHouse user lacks {}",
                missing_grant(&source.to_string())
            ),
            "bigbrotr migrate",
        ),
        Error::Postgres { .. } if postgres_refused(e) => (
            ProblemType::StoreUnavailable,
            "PostgreSQL refused the login".into(),
            "check the user and password in BIGBROTR_POSTGRES_URL; when it has no password, the one in secrets/pg_bigbrotr",
        ),
        // The engine answered, so no way forward looks at its container (docs/spec/cli.md#errors).
        Error::ClickHouse { source, .. } if clickhouse_answered(&source.to_string()) => {
            return clickhouse_refusal(e, &source.to_string());
        }
        Error::ClickHouse { .. } => (
            ProblemType::StoreUnavailable,
            "ClickHouse does not answer".into(),
            "docker compose ps clickhouse",
        ),
        Error::ChainHeld { form, .. } => {
            return ProblemDoc::new(
                ProblemType::StoreUnavailable,
                "an insert of an earlier process still runs in ClickHouse".into(),
                e.to_string(),
                vec![
                    format!(
                        "docker compose exec clickhouse clickhouse-client --user admin --ask-password -q \"SELECT user, \
                         elapsed, query_kind FROM system.processes WHERE startsWith(query_id, '{form}:')\""
                    ),
                    "run the same command again when that query has ended".into(),
                ],
            );
        }
        Error::Postgres { source, .. } if postgres_unreadable(&source.to_string()) => (
            ProblemType::Internal,
            "PostgreSQL holds a row that this binary cannot read".into(),
            "bigbrotr backup list",
        ),
        Error::Postgres { .. } if postgres_answered(e) => (
            ProblemType::StoreUnavailable,
            "PostgreSQL refused a statement".into(),
            "bigbrotr doctor",
        ),
        Error::Postgres { .. } | Error::Timeout { .. } => (
            ProblemType::StoreUnavailable,
            "PostgreSQL does not answer".into(),
            "docker compose ps postgres",
        ),
        Error::CollectLocked => (
            ProblemType::CollectLocked,
            "another collect holds this database".into(),
            "docker compose ps collect",
        ),
        // Compose starts collect again, and that start loads a new dedupe map (docs/spec/collect.md#collect-fence).
        Error::CollectFenced => (
            ProblemType::CollectFenced,
            "collect lost its lock session while a prune or another collect changed the database"
                .into(),
            "docker compose ps collect",
        ),
        Error::CensusLocked => (
            ProblemType::CensusLocked,
            "another census holds this database".into(),
            "docker compose ps census",
        ),
        // The same `import` again goes on from the checkpoint of its job row (docs/spec/collect.md#prune-pause, step 3).
        Error::Import { .. } => (
            ProblemType::ImportStopped,
            "the import writes nothing more".into(),
            "run the same import again: it writes only missing rows",
        ),
        Error::EpochInFlight { .. } => (
            ProblemType::EpochInFlight,
            "an epoch of collect is still in flight".into(),
            "run bigbrotr doctor again; if the same epoch stays in flight: docker compose logs collect --tail 50",
        ),
        Error::NoRelay { .. } => (
            ProblemType::Internal,
            "an epoch cites a relay that the registry does not hold".into(),
            "bigbrotr doctor",
        ),
        Error::NoOkFinalRow { .. } => (
            ProblemType::Internal,
            "an epoch holds a transition or a retention row without the ok final row of its session".into(),
            "docker compose logs collect --tail 50",
        ),
        Error::ProvenanceOffRow { .. } => (
            ProblemType::Internal,
            "an epoch with provenance off holds sightings or samples".into(),
            "docker compose logs collect --tail 50",
        ),
        Error::Behind { .. } => (
            ProblemType::SchemaMismatch,
            "the schema is older than this binary".into(),
            "bigbrotr migrate",
        ),
        Error::Changed { .. } | Error::Newer { .. } => (
            ProblemType::SchemaMismatch,
            "the schema does not match this binary".into(),
            "bigbrotr doctor",
        ),
        Error::BackupRefused { reason, .. } if reason == NOT_ITS_CURSOR => {
            return *Failure::cursor().problem;
        }
        Error::NoBackupTarget => {
            return ProblemDoc::new(
                ProblemType::NoBackupTarget,
                "no backup target is set".into(),
                e.to_string(),
                vec![
                    "set BIGBROTR_BACKUP_URL in .env: a folder of another disk (file:///backup) or a bucket (s3://…)"
                        .into(),
                    APPLY.into(),
                ],
            );
        }
        Error::BackupRefused { fix, .. } => (
            ProblemType::BackupRefused,
            "the backup was refused".into(),
            fix.as_str(),
        ),
        Error::BackupFailed { fix, .. } => (
            ProblemType::BackupFailed,
            "the backup did not end".into(),
            fix.as_str(),
        ),
        Error::BackupNotFound { fix, .. } => {
            return ProblemDoc::not_found(
                Sought::Backup,
                "no such backup".into(),
                e.to_string(),
                vec![fix.clone()],
            );
        }
        Error::PruneRefused { fix, .. } => (
            ProblemType::PruneRefused,
            "prune refused".into(),
            fix.as_str(),
        ),
        Error::PruneRunning { .. } => (
            ProblemType::PruneRunning,
            "another prune runs on this database".into(),
            "bigbrotr doctor",
        ),
        Error::PruneNoRoom { fix, .. } => (
            ProblemType::PruneNoRoom,
            "the disk has no room for this prune".into(),
            fix.as_str(),
        ),
        Error::PruneIndexIncomplete { fix, .. } => (
            ProblemType::IndexIncomplete,
            "the prune cannot find the event now: the index is incomplete".into(),
            fix.as_str(),
        ),
        Error::CollectNotStopped { fix, .. } => (
            ProblemType::CollectNotStopped,
            "a writer of the record did not stop for the prune".into(),
            fix.as_str(),
        ),
        Error::SchemaHeld { .. } => (
            ProblemType::SchemaLocked,
            "the old roles still hold the schema lock".into(),
            "docker compose up -d again in a few minutes",
        ),
        Error::MigrateRefused { fix, .. } => (
            ProblemType::MigrateRefused,
            "migrate refused".into(),
            fix.as_str(),
        ),
        Error::SqlFailed { fix, .. } => (
            ProblemType::SqlFailed,
            "the statement failed".into(),
            fix.as_str(),
        ),
        Error::SqlRefused { fix, .. } => {
            (ProblemType::SqlRefused, "sql refused".into(), fix.as_str())
        }
        Error::SqlOutFailed { fix, .. } => (
            ProblemType::SqlOutFailed,
            "the rows could not be written to the file of --out".into(),
            fix.as_str(),
        ),
        Error::Interrupted { fix, .. } => (
            ProblemType::Interrupted,
            "the command was interrupted".into(),
            fix.as_str(),
        ),
    };
    let fix = fix.lines().map(str::to_owned).collect();
    ProblemDoc::new(kind, title, e.to_string(), fix)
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

/// ClickHouse read the statement and gave an error of its own; an answer without it comes from something between.
fn clickhouse_answered(text: &str) -> bool {
    text.contains("DB::Exception")
}

/// The problem of a statement that ClickHouse refused: over a memory limit the same statement can pass later; a table
/// that is gone comes back from a backup only.
fn clickhouse_refusal(e: &Error, text: &str) -> ProblemDoc {
    let (title, fix): (&str, &[&str]) = if text.contains("(MEMORY_LIMIT_EXCEEDED)") {
        (
            "ClickHouse refused a statement: over its memory limit",
            &[
                "run the same command again: other reads share the limit",
                "bigbrotr status collect",
            ],
        )
    } else if text.contains("(UNKNOWN_TABLE)") {
        (
            "a table of the record is missing in ClickHouse",
            &["bigbrotr doctor", "bigbrotr backup list"],
        )
    } else {
        ("ClickHouse refused a statement", &["bigbrotr doctor"])
    };
    let fix = fix.iter().map(|&f| f.to_owned()).collect();
    ProblemDoc::new(
        ProblemType::StoreUnavailable,
        title.into(),
        e.to_string(),
        fix,
    )
}

/// PostgreSQL answered with an error of its own, and it is not stopping or starting (SQLSTATE 57P01 to 57P03).
fn postgres_answered(e: &Error) -> bool {
    matches!(e, Error::Postgres { source, .. }
        if source.as_db_error().is_some_and(|d| !d.code().code().starts_with("57P0")))
}

/// The client's texts for a value that is no value of its type, as a torn row of `epoch_journal` gives.
fn postgres_unreadable(text: &str) -> bool {
    text.starts_with("error deserializing column") || text.starts_with("invalid column")
}

/// The ClickHouse error names of a refused login: `AUTHENTICATION_FAILED` (516), `REQUIRED_PASSWORD` (194).
fn clickhouse_refused(text: &str) -> bool {
    text.contains("(AUTHENTICATION_FAILED)") || text.contains("(REQUIRED_PASSWORD)")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: each class of failure exits with its code, and "cannot answer" is never "not found": an
    // `index-incomplete` problem exits 1, a `not-found` problem 4. Source of truth: the table of
    // docs/spec/cli.md#exit-codes and its line "with an incomplete id index a command never says not found";
    // docs/spec/api.md#errors for the types and statuses.
    #[test]
    fn failure_classes() {
        let incomplete = Failure::index_incomplete("id_index 62 %".into(), Vec::new());
        assert_eq!(exit_code(incomplete.class), 1);
        assert_eq!(incomplete.problem.kind, "/docs/problems#index-incomplete");
        assert_eq!(incomplete.problem.status, 503);
        let missing =
            Failure::not_found(Sought::Event, "no event".into(), String::new(), Vec::new());
        assert_eq!(exit_code(missing.class), 4);
        assert_eq!(missing.problem.kind, "/docs/problems#not-found");
        assert_eq!(missing.problem.status, 404);
        assert_eq!(exit_code(Failure::unbuilt("x").class), 2);
        assert_eq!(
            exit_code(Failure::usage(String::new(), String::new(), Vec::new()).class),
            2
        );
        assert_eq!(exit_code(Class::Check), 3);
    }

    // Property: a census that finds the census lock taken exits 1 with the problem `census-locked`, as a second collect
    // exits with `collect-locked`. Source of truth: the problem, title, status and fix that issue #1740 writes, and
    // docs/spec/census.md#life-cycle ("exits with code 1 if the lock is taken").
    #[test]
    fn census_locked_problem() {
        let e = Error::CensusLocked;
        let p = store_problem(&e);
        assert_eq!(
            (
                p.kind.as_str(),
                p.title.as_str(),
                p.status,
                p.detail.as_str()
            ),
            (
                "/docs/problems#census-locked",
                "another census holds this database",
                503,
                "another census holds this database"
            )
        );
        assert_eq!(p.fix, ["docker compose ps census"]);
        assert_eq!(store_exit(&e), 1);
    }

    // Property: each failure that a crate or this binary builds exits with the code that the table of the problem types
    // gives its type. Source of truth: the columns `type`, `status` and `exit` of the CLI table of
    // docs/spec/api.md#errors, read from the file.
    #[test]
    fn exit_of_each_type_is_the_table() {
        use bigbrotr_jobs::io::{Error as Io, Name};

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
                after: 1,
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
            Error::BackupFailed {
                detail: text(),
                fix: text(),
            },
            Error::PruneRefused {
                reason: text(),
                fix: text(),
            },
            Error::PruneRunning { detail: text() },
            Error::PruneNoRoom {
                detail: text(),
                fix: text(),
            },
            Error::CollectNotStopped {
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
            Error::NoOkFinalRow {
                table: "transitions",
                session: 1,
            },
            Error::ProvenanceOffRow {
                table: "samples",
                rows: 1,
            },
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
        for name in [Name::Export, Name::Import] {
            let e = Io::Refused {
                reason: text(),
                fix: text(),
            };
            failures.push(Failure::exit(e.problem(name), e.exit_code()));
        }
        failures.push(Failure::usage(text(), text(), Vec::new()));
        failures.push(Failure::config(text(), text(), Vec::new()));
        failures.push(Failure::internal(text(), text()));
        failures.push(Failure::unbuilt("x"));
        let mut seen = 0;
        for f in &failures {
            let kind = f.problem.kind.trim_start_matches("/docs/problems#");
            let row = rows
                .iter()
                .find(|r| r[1].split(", ").any(|t| t == format!("`{kind}`")))
                .unwrap_or_else(|| panic!("{kind} has no row"));
            assert_eq!(row[2], f.problem.status.to_string(), "{kind}");
            let exit = exit_code(f.class);
            assert!(exits(row[3]).contains(&exit), "{kind}: {exit}, {}", row[3]);
            seen += 1;
        }
        assert_eq!(seen, 32);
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

    // Property: a statement that ClickHouse refused, or an insert of an earlier process that still runs, is never
    // "does not answer" and sends nobody to the container; the engine's text stays the detail. Source of truth: the
    // error texts of ClickHouse 26.8 (codes 241, 60 and 47); docs/spec/cli.md#errors ("no way forward looks at the
    // container").
    #[test]
    fn refused_statement_is_no_outage() {
        let refusal = |text: &str| clickhouse_refusal(&Error::CollectLocked, text);
        for (text, title) in [
            (
                "bad response: Code: 241. DB::Exception: Query memory limit exceeded. (MEMORY_LIMIT_EXCEEDED)",
                "ClickHouse refused a statement: over its memory limit",
            ),
            (
                "bad response: Code: 60. DB::Exception: Unknown table 'bb.events'. (UNKNOWN_TABLE)",
                "a table of the record is missing in ClickHouse",
            ),
            (
                "bad response: Code: 47. DB::Exception: Unknown identifier `x`. (UNKNOWN_IDENTIFIER)",
                "ClickHouse refused a statement",
            ),
        ] {
            assert!(clickhouse_answered(text), "{text}");
            let p = refusal(text);
            assert_eq!((p.title.as_str(), p.status), (title, 503));
            assert!(!p.fix.is_empty());
            assert!(!p.fix.iter().any(|f| f.contains("docker")), "{:?}", p.fix);
        }
        assert!(!clickhouse_answered(
            "network error: client error (Connect)"
        ));

        let held = Error::ChainHeld {
            table: "events",
            form: "chain",
        };
        let p = store_problem(&held);
        assert_eq!(
            p.title,
            "an insert of an earlier process still runs in ClickHouse"
        );
        assert!(p.fix[0].contains("system.processes WHERE startsWith(query_id, 'chain:')"));
        assert!(!p.fix.iter().any(|f| f.contains("compose ps")));
        assert_eq!(store_exit(&held), 1);
    }

    // Property: a `prune --id` whose event the index can hide is `index-incomplete` with exit 1, as a retry later can
    // succeed, never `prune-refused` (2: a retry fails again) nor `prune-no-room` (free space changes nothing), and its
    // text and its fix are those of the store. Source of truth: docs/spec/cli.md#exit-codes and #prune,
    // docs/spec/api.md#errors.
    #[test]
    fn prune_waits_for_the_index_problem() {
        let e = Error::PruneIndexIncomplete {
            detail: "the event is still stored".into(),
            fix: "bigbrotr rebuild id_index".into(),
        };
        let p = store_problem(&e);
        assert_eq!(p.kind, "/docs/problems#index-incomplete");
        assert_eq!((p.status, store_exit(&e)), (503, 1));
        assert_eq!(p.detail, "the event is still stored");
        assert_eq!(p.fix, ["bigbrotr rebuild id_index"]);
    }

    /// The `Facts` of `bigbrotr -c <file> backup <command>` as `run` gives them to the store, with the header and first
    /// line of `config/tracer-seeds.txt` as the seed list.
    fn backup_facts(file: &std::path::Path, command: &str) -> bigbrotr_store::ops::Facts {
        use bigbrotr_store::ops::backup::BackupCmd;
        let args = ["bigbrotr", "-c", file.to_str().unwrap(), "backup", command];
        let cli = Cli::try_parse_from(args).unwrap();
        let Command::Store(cmd) = cli.command else {
            panic!("{args:?} is not a store command");
        };
        let seeds = || {
            Some(config::seeds::parse(
                "# date: 2026-12-14\n# network_rate: 3000000\n# relays_per_event: 9.69\nwss://nos.lol  # 0.178 1\n",
            ))
        };
        match with_file(cmd, &cli.global, seeds) {
            StoreCmd::Ops(OpsCmd::Backup(
                BackupCmd::Run { facts, .. } | BackupCmd::Verify { facts, .. },
            )) => facts,
            other => panic!("{args:?} gave {other:?}"),
        }
    }

    // Property (#1785): `backup run` gets `disk_free_min` of the file of `-c` (or `BIGBROTR_CONFIG`, the same argument)
    // as `backup verify` does: "200GB" gives 200 × 10^9 bytes; no file and a file with a malformed value give none, and
    // `Facts::disk_free_min` then refuses with exit 2 and names the key. The `-c` of each parse wins over a
    // `BIGBROTR_CONFIG` of the test process. Source of truth: the files written here, docs/spec/config.md#resources
    // ("`GB` = 10^9 bytes", "A bare number is an error"), its row `"6GB"` of the shares (ClickHouse 2.39 GB), and the
    // exit 2 of a refusal in docs/spec/cli.md#exit-codes.
    #[test]
    fn backup_run_takes_disk_free_min_of_the_file() {
        use bigbrotr_store::disk::DiskFreeMin;
        let example = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../config/example.toml"
        ))
        .unwrap();
        let path = |case: &str| {
            std::env::temp_dir().join(format!("bigbrotr-check-{}-{case}.toml", std::process::id()))
        };
        let write = |case: &str, value: &str| {
            let text = example.replacen(
                "memory = \"6GB\"",
                &format!("memory = \"6GB\"\ndisk_free_min = {value}"),
                1,
            );
            assert_ne!(text, example, "the example has no memory = \"6GB\" line");
            std::fs::write(path(case), text).unwrap();
            path(case)
        };
        let sized = write("sized", "\"200GB\"");
        let bare = write("bare", "\"200\"");
        for (file, want) in [
            (path("missing"), None),
            (sized.clone(), Some(DiskFreeMin::Bytes(200_000_000_000))),
            (bare.clone(), None),
        ] {
            for command in ["run", "verify"] {
                let facts = backup_facts(&file, command);
                assert_eq!(
                    facts.config.as_ref().map(|c| c.disk_free_min),
                    want,
                    "backup {command} -c {file:?}"
                );
                if let Some(checked) = &facts.config {
                    assert_eq!((checked.clickhouse_share + 5_000_000) / 10_000_000, 239);
                }
                if want.is_none() {
                    let refused = facts.config(&format!("backup {command}")).unwrap_err();
                    assert_eq!(store_exit(&refused), 2, "{refused}");
                    assert!(refused.to_string().contains("disk_free_min"), "{refused}");
                }
            }
        }
        std::fs::remove_file(sized).unwrap();
        std::fs::remove_file(bare).unwrap();
    }

    // Property (#2217): `migrate` gives the user step the ClickHouse share of `memory` in the file of `-c` and the cores
    // that `config env` gives ClickHouse. With no file, or one that has an error for it, as no `memory`, it does not
    // start: exit 2, as every role. A key of another service is not its business, so a wrong one changes nothing.
    // `--dry-run` writes nothing and reads no file. Source of truth: the shares of docs/spec/config.md#shares, 62 % of
    // memory less 2 GiB: (6 × 10^9 − 2,147,483,648) × 0.62 = 2,388,560,138, and 13,548,560,138 for 24 GB, by hand; the
    // cores of docs/spec/config.md#cores; the files written here.
    #[test]
    fn migrate_takes_the_clickhouse_share_of_the_file() {
        let file = |case: &str, text: &str| {
            let name = format!("bigbrotr-share-{}-{case}.toml", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        let share = |path: &std::path::Path, args: &[&str]| {
            let command = ["bigbrotr", "-c", path.to_str().unwrap(), "migrate"];
            let cli = Cli::try_parse_from(command.iter().chain(args)).unwrap();
            let Command::Store(cmd) = cli.command else {
                panic!("migrate is not a store command");
            };
            machine(&cmd, &cli.global, &Out::new(&cli.global))
        };
        let relays = "[collect]\nrelays = [\"wss://relay.example.com\"]\n";
        // "auto" is every core but one, and ClickHouse has three quarters of them, which it rounds up.
        let machine_cores =
            u64::try_from(std::thread::available_parallelism().unwrap().get()).unwrap();
        let cores = (3 * (machine_cores - 1).max(1)).div_ceil(4);
        for (case, text, want) in [
            (
                "6gb",
                format!("{relays}[resources]\nmemory = \"6GB\"\n"),
                Ok(2_388_560_138),
            ),
            (
                "24gb",
                format!("{relays}[resources]\nmemory = \"24GB\"\n"),
                Ok(13_548_560_138),
            ),
            (
                "own",
                "[resources]\nmemory = \"6GB\"\n".to_owned(),
                Ok(2_388_560_138),
            ),
            (
                "small",
                "[resources]\nmemory = \"5GB\"\n".to_owned(),
                Err(2),
            ),
            ("none", relays.to_owned(), Err(2)),
            (
                "unknown",
                format!("{relays}relay = 1\n[resources]\nmemory = \"6GB\"\n"),
                Err(2),
            ),
            (
                "syntax",
                "[resources\nmemory = \"6GB\"\n".to_owned(),
                Err(2),
            ),
            (
                "since",
                "[collect]\nsince = 5\n[resources]\nmemory = \"6GB\"\n".to_owned(),
                Ok(2_388_560_138),
            ),
        ] {
            let path = file(case, &text);
            let want = want.map(|clickhouse_share| {
                Some(Machine {
                    clickhouse_share,
                    cores,
                })
            });
            assert_eq!(share(&path, &[]), want, "{case}");
            assert_eq!(share(&path, &["--dry-run"]), Ok(None), "{case} --dry-run");
            std::fs::remove_file(path).unwrap();
        }
        let missing = std::env::temp_dir().join("bigbrotr-share-missing.toml");
        assert_eq!(share(&missing, &[]), Err(2));
        assert_eq!(share(&missing, &["--dry-run"]), Ok(None));
    }
}
