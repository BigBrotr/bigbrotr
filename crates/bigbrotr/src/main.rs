//! The `bigbrotr` binary: parse, dispatch, map errors to exit codes (docs/spec/code.md#workspace).

mod alerts;
mod around;
mod caller;
mod census;
mod cli;
mod collect;
mod config;
mod date;
mod deploy;
mod doc;
mod event;
mod heartbeat;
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
mod question;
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
mod site;
mod status;
mod token;
mod transfer;
#[cfg(test)]
mod turns;
mod upgrade;
mod waits;

use std::process::ExitCode;

use bigbrotr_census::CensusCmd;
use bigbrotr_core::doc::ProblemType;
use bigbrotr_jobs::JobsCmd;
use bigbrotr_serve::ServeCmd;
use bigbrotr_serve::http::changes;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::migrations::reader::{POSTGRES_READER, set_reader};
use bigbrotr_store::migrations::users::{USERS, UserError, set_users};
use bigbrotr_store::migrations::{self, Machine};
use bigbrotr_store::ops::backup::list::ListDoc;
use bigbrotr_store::ops::backup::{self, BackupCmd};
use bigbrotr_store::ops::doctor::{HostProbe, WrongFolder};
use bigbrotr_store::ops::page::Page;
use bigbrotr_store::ops::restore::whole;
use bigbrotr_store::ops::{Facts, OpsCmd, OpsReport, Plan};
use bigbrotr_store::writer::whole_journal;
use bigbrotr_store::{Error, Report, Store, StoreCmd};
use clap::FromArgMatches;
use clap::error::{ContextKind, ContextValue, ErrorKind};

use cli::{
    Class, Cli, Command, ConfigCmd, Failure, Global, NotifyCmd, Out, RelayCmd, Role, SchemaCmd,
};
use config::Service;
use config::exposed::ExposedDoc;
use doc::ConfigCheckDoc;
use login::User;
use machine::probe::{Need, Short};
use render::screen::{WIDTH, words};

fn main() -> ExitCode {
    let read = cli::help::matches();
    let cli = match read.and_then(|m| Cli::from_arg_matches(&m)) {
        Ok(cli) => cli,
        Err(e) => return ExitCode::from(usage(e)),
    };
    logs::init(&cli.global, cli.command.role().is_some());
    caller::follow();
    let out = Out::new(&cli.global)
        .of_strangers(cli.command.shows_strangers())
        .of_citation(cli.command.cites())
        .of_command(&cli.command.words());
    if let Some(role) = cli.command.role() {
        out.role(role);
    }
    ExitCode::from(run(cli.command, &cli.global, &out))
}

/// clap's own text on stderr (help and version on stdout, exit 0); a usage error exits 2 and an unknown question of
/// `stats` 4, with `--json` also as a problem document.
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
/// (`maintain` before `rebuild id_index`): that command. `--compare` where no number stands for it: the questions that
/// have one. A word that is no command of a group (`schema nope`): all the commands of the group; clap names only one
/// that is near to the word.
fn suggest_command(e: &mut clap::Error) {
    let tip = match e.get(ContextKind::InvalidArg) {
        Some(ContextValue::String(word)) => cli::help::command()
            .find_subcommand(word)
            .map(|_| format!("a command of this name exists: 'bigbrotr {word}'"))
            .or_else(|| read::no_question(e).map(|refused| refused.problem.detail)),
        _ if e.kind() == ErrorKind::InvalidSubcommand => {
            relay_of_group(e).or_else(|| commands_of_group(e))
        }
        _ => None,
    };
    if let Some(tip) = tip {
        e.insert(
            ContextKind::Suggested,
            ContextValue::StyledStrs(vec![tip.into()]),
        );
    }
}

/// `bigbrotr relay wss://nos.lol`, as `bigbrotr event <id>` is written: the command that shows the relay.
fn relay_of_group(e: &clap::Error) -> Option<String> {
    let of = |kind| match e.get(kind) {
        Some(ContextValue::String(word)) => Some(word.clone()),
        Some(ContextValue::StyledStr(text)) => Some(text.to_string()),
        _ => None,
    };
    of(ContextKind::Usage).filter(|usage| usage.contains("bigbrotr relay "))?;
    let relay = bigbrotr_core::url::reference(&of(ContextKind::InvalidSubcommand)?).ok()?;
    let relay = bigbrotr_core::shell_word(relay.as_str());
    Some(format!("one relay: 'bigbrotr relay show {relay}'"))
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
    let typed = || {
        let typed = transfer::typed(std::env::args_os().skip(1));
        typed.unwrap_or_else(|_| "bigbrotr".to_owned())
    };
    if let Some(left_out) = config::left_out(&command, &global.config) {
        return left_out.refuses(&typed()).print(out);
    }
    if let Some(left_out) = config::answers_without(&command, &global.config) {
        tracing::warn!("{}: ./{} has it", left_out.says(), typed());
    }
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
        Command::Schema(SchemaCmd::Openapi) => out.raw(&bigbrotr_serve::http::api().openapi()),
        Command::Schema(SchemaCmd::Changes { older, newer }) => {
            match (openapi_of(&older), openapi_of(&newer)) {
                (Ok(older), Ok(newer)) => {
                    out.raw(&changes::tables(&changes::changes(&older, &newer)))
                }
                (Err(e), _) | (_, Err(e)) => e.print(out),
            }
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Prune(args))) => prune::command(args, global, out),
        Command::Store(StoreCmd::Ops(OpsCmd::Restore(args))) => restore::command(args, global, out),
        Command::Store(StoreCmd::Ops(OpsCmd::Backup(BackupCmd::List { from, page, facts }))) => {
            backup_list(from.as_deref(), &page, &facts, out)
        }
        Command::Store(StoreCmd::Ops(OpsCmd::Doctor {
            full,
            strict,
            report: true,
            probe,
            ..
        })) => report::command(full, strict, probe, global, out),
        Command::Store(cmd) => store(
            with_file(cmd, global, config::seeds::Seeds::load),
            global,
            out,
        ),
        Command::Collect => metrics::serving(Role::Collect, out, |handles| {
            collect::role(&global.config, out, handles)
        }),
        Command::Health { role: Some(role) } => metrics::health(role, out),
        Command::Health { role: None } => status::health(global, out),
        Command::Census(CensusCmd::Census) => census::role(global, out),
        Command::Relay(RelayCmd::Check { relay }) => probe::command(&relay, global, out),
        Command::Status(args) => status::command(args, global, out),
        Command::Upgrade(args) => upgrade::command(&args, out),
        Command::Config(ConfigCmd::Env) => ended(deploy::config_env(global, out), out),
        Command::Completions { shell } => ended(deploy::completions(shell, out), out),
        Command::Relay(RelayCmd::Sync(args)) => relay::sync(&args, global, out),
        Command::Event(args) => event::command(&args, global, out),
        Command::Relay(RelayCmd::List(args)) => relay::list(&args, global, out),
        Command::Relay(RelayCmd::Show(args)) => relay::show(&args, global, out),
        Command::Relay(RelayCmd::Add(args)) => relay::add(&args, global, out),
        Command::Relay(RelayCmd::Block(args)) => relay::block(&args, out),
        Command::Relay(RelayCmd::Unblock { relay }) => relay::unblock(&relay, global, out),
        Command::Relay(RelayCmd::Discover(args)) => relay::discover(&args, global, out),
        Command::Relay(RelayCmd::Normalize { urls }) => relay::normalize(&urls, out),
        Command::Key(cmd) => key::command(cmd, global, out),
        Command::Token(cmd) => ended(token::command(&cmd, out), out),
        Command::Open { token } => ended(open::command(token.as_deref(), out), out),
        Command::Notify(NotifyCmd::Test) => alerts::notify::by_hand::command(global, out),
        // #705: the decision and the reload of the relay map.
        Command::Relay(RelayCmd::Alias(args)) => relay::alias(&args, out),
        // #702: the documents of the query core.
        Command::Author(args) => read::author(&args, global, out),
        Command::Coverage(args) => read::coverage(&args, global, out),
        Command::Rank(args) => read::rank(&args, global, out),
        Command::Query(args) => read::query(&args, global, out),
        Command::Meta => read::meta(global, out),
        Command::Kinds(args) => read::kinds(&args, global, out),
        Command::Stats(args) => read::stats(&args, global, out),
        Command::Jobs(JobsCmd::Io(cmd)) => transfer::command(cmd, global, out),
        Command::Maintain => maintain::role(global, out),
        Command::Serve(ServeCmd::Serve) => serve::role(global, out),
        Command::Rebuild(args) => rebuild::command(&args, global, out),
        Command::Wait => ended(caller::wait(out), out),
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
    let (setup, secret_files) = config::setup_gaps(&env, config::rank::ranks(&checked));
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
fn event_reference(text: &str) -> Result<event::Named, Failure> {
    use bigbrotr_core::nip19::{Input, ShortId, decode};
    use event::Named;
    let refuse = |reason: String| {
        Failure::usage(
            "the event reference is not valid".into(),
            reason,
            vec![
                "write the event as hex, its short form c25bcd77…ea93, note1…, nevent1…, naddr1… or kind:pubkey:d"
                    .into(),
            ],
        )
    };
    if let Some(short) = ShortId::read(text.trim()) {
        return Ok(Named::Short(short));
    }
    match decode(text.trim()) {
        Ok(Input::Author(_)) => Err(refuse(
            "an author reference names no event: bigbrotr author takes it".into(),
        )),
        Ok(input) => Ok(Named::Whole(input)),
        Err(bad) => Err(refuse(
            bad.words(text.trim(), bigbrotr_core::nip19::EVENT_FORMS),
        )),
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

/// What the store commands whose `Facts` carry the file of `-c` take from it (`doctor`, `backup run`, `backup verify`;
/// docs/spec/deploy.md#backup-verify): `of_store`, and for `doctor` whether a public serve has a proxy in front.
/// Without a checked file `backup verify` refuses, `backup run` removes no backup for its age and `doctor` shows no
/// guards. `seeds` is `Seeds::load`; a test gives its own list, because it cannot set `BIGBROTR_SEEDS` and this build
/// may ship none.
fn with_file(
    mut cmd: StoreCmd,
    global: &Global,
    seeds: impl FnOnce() -> Option<Result<config::seeds::Seeds, String>>,
) -> StoreCmd {
    use bigbrotr_store::ops::OpsCmd;
    use bigbrotr_store::ops::backup::BackupCmd;
    let doctor = matches!(cmd, StoreCmd::Ops(OpsCmd::Doctor { .. }));
    if let StoreCmd::Ops(OpsCmd::Doctor { facts, .. }) = &mut cmd {
        facts.folders = deploy::wrong_folders(&global.config);
        facts.compose = caller::compose().map(Into::into);
        facts.file = deploy::file(&global.config).map(Box::new);
    }
    let (StoreCmd::Ops(OpsCmd::Doctor { facts, .. })
    | StoreCmd::Ops(OpsCmd::Backup(
        BackupCmd::Run { facts, .. } | BackupCmd::Verify { facts, .. },
    ))) = &mut cmd
    else {
        return cmd;
    };
    let checked = config::check(&global.config, date::today(), seeds());
    if doctor {
        let ranks = config::rank::ranks(&checked);
        facts.setup = Some(config::setup_gaps(deploy::env::variable, ranks).0);
    }
    facts.public_without_proxy = checked.config().is_some_and(|config| {
        config::serve::public_without_proxy(&config.serve, deploy::env::proxied())
    });
    facts.config = of_store(checked).map(Box::new);
    cmd
}

/// What the store takes from the file of `-c`: the `disk_free_min` that collect's governor runs with, read by the same
/// check, the days that a backup is kept, and the ClickHouse share. `None`: the file was not read or did not pass its check.
fn file_of_store(
    global: &Global,
    seeds: Option<Result<config::seeds::Seeds, String>>,
) -> Option<bigbrotr_store::ops::Checked> {
    of_store(config::check(&global.config, date::today(), seeds))
}

fn of_store(checked: config::Checked) -> Option<bigbrotr_store::ops::Checked> {
    let file = checked.sound();
    file.map(|(config, keys)| for_store(&config, &keys))
}

/// The keys that the store works with, of a file that passed its check: for a command and for the jobs of maintain.
fn for_store(config: &config::Config, keys: &config::FromKeys) -> bigbrotr_store::ops::Checked {
    bigbrotr_store::ops::Checked {
        disk_free_min: config.disk_free_min.of_store(),
        backup_days: config.backups,
        clickhouse_share: keys.split.clickhouse,
    }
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
        clickhouse_share: config::Split::of(memory, &config.layout()).clickhouse,
        cores: config::Cpus::of(config.cores.of(machine::cores())).of_clickhouse(),
    }))
}

/// A database command: the engines from `BIGBROTR_CLICKHOUSE_URL` and `BIGBROTR_POSTGRES_URL`, never from the file
/// (docs/spec/config.md#tables). After its migrations, `migrate` runs the user step (docs/spec/deploy.md#secrets):
/// each SQL user of `USERS` takes its password from `ch_<user>` of `BIGBROTR_SECRETS_DIR`, and the PostgreSQL user
/// `reader` its own from `pg_reader`, at every start but `--dry-run`, which writes nothing. The step is here, not in
/// `migrations::migrate`: the test kit runs that for every test database, and SQL users are global on the shared engine
/// (docs/spec/code.md#isolation).
fn store(mut cmd: StoreCmd, global: &Global, out: &Out) -> u8 {
    if let StoreCmd::Migrate(migrate) = &mut cmd {
        migrate.reads = match bigbrotr_jobs::stats::rebuild::reads() {
            Ok(reads) => reads,
            Err(e) => {
                let what = "the steps of the statistics cannot be read";
                return Failure::internal(what.into(), e.to_string()).print(out);
            }
        };
    }
    let users = matches!(&cmd, StoreCmd::Migrate(m) if !m.dry_run);
    let machine = match machine(&cmd, global, out) {
        Ok(machine) => machine,
        Err(code) => return code,
    };
    let wrong_folder = match &cmd {
        StoreCmd::Ops(OpsCmd::Doctor { facts, .. }) => facts.folders.first().cloned(),
        _ => None,
    };
    // `doctor`: whether its warnings count (`--strict`), and whether it measures the host (`--probe`).
    let doctor = match &cmd {
        StoreCmd::Ops(OpsCmd::Doctor { strict, probe, .. }) => Some((*strict, *probe)),
        _ => None,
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
    let to_disk = users || matches!(&cmd, StoreCmd::Ops(OpsCmd::Restore(_)));
    // Every error of the command is a `UserError::Engine`; only the user step gives a `UserError::Secret`.
    let report = runtime.block_on(async {
        // A dead engine is an answer of `doctor`; any other command waits for one that starts again.
        let store = match doctor {
            Some(_) => Store::connect_now(&ch, &pg).await,
            None => Store::connect(&ch, &pg).await,
        };
        let mut store = store.map_err(UserError::Engine)?;
        if to_disk {
            let folder = machine::disk_folder();
            store = store
                .on_disk(folder.as_deref())
                .await
                .map_err(UserError::Engine)?;
        }
        if users {
            whole(&store).await.map_err(UserError::Engine)?;
            whole_journal(&store).await.map_err(UserError::Engine)?;
        }
        let report = match cmd {
            StoreCmd::Ops(cmd) => cmd
                .run_with(&store, &mut |plan| begins(plan, out))
                .await
                .map(Report::Ops),
            cmd => cmd.run(&store).await,
        }
        .map_err(UserError::Engine)?;
        if users {
            let secrets = Facts::default().secrets;
            set_users(&store, &secrets, &USERS, machine).await?;
            set_reader(&store, &secrets, POSTGRES_READER).await?;
        }
        Ok(report)
    });
    match report {
        Ok(Report::Migrate(store)) => {
            let doc = doc::MigrateDoc { store, config };
            out.document(&doc, |style| render::migrate::migrate(&doc, style))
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

/// The probe of `doctor --probe` for the relays of the file of `-c`, with each part of the host that does not carry
/// them. A file with an error, which `doctor` names itself, gives the numbers alone.
fn probed(global: &Global, out: &Out) -> (HostProbe, Vec<Short>) {
    if out.style().tty && !out.style().quiet {
        out.line(machine::probe::RUNS);
    }
    let data = deploy::env::data_folder().unwrap_or_else(|| "./data".to_owned());
    let measured = machine::probe::measure(&data);
    let checked = config::check(&global.config, date::today(), config::seeds::Seeds::load());
    let need = checked
        .valid
        .map(|(config, derived)| Need::of(&config, &derived, machine::cores()));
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
            |_| "no backup is complete".to_owned(),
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

/// The file of `-c`, checked as `config check` checks it, and what its keys give. `Err` is the exit code after the
/// problem, whose title ends with `without`: what the command cannot do without the file. A build with no seed list has
/// the file too: `estimated_file` is for a command that reads what the list gives.
fn checked_file(
    global: &Global,
    out: &Out,
    without: &str,
) -> Result<(config::Config, config::FromKeys), u8> {
    let mut checked = config::check(&global.config, date::today(), config::seeds::Seeds::load());
    let errors = std::mem::take(&mut checked.errors);
    let file = checked.sound();
    file.ok_or_else(|| file_error(global, &errors, without).print(out))
}

/// `checked_file` with what the seed list gives. The file in the container of the census has no `memory`, because that
/// role reads none: a file with no other error than this one goes by the least memory, and one line of the log says it.
fn estimated_file(
    global: &Global,
    out: &Out,
    without: &str,
) -> Result<(config::Config, config::Derived), u8> {
    let seeds = config::seeds::Seeds::load();
    let mut checked = config::check(&global.config, date::today(), seeds.clone());
    let errors = std::mem::take(&mut checked.errors);
    let file = checked.valid.take().or_else(|| {
        let is_without_memory = errors.iter().all(|error| error.rule == config::NO_MEMORY);
        let config = is_without_memory.then(|| checked.readable()).flatten()?;
        let memory = config.layout().smallest();
        let file = global.config.display();
        tracing::warn!(%file, memory, "the file names no memory: the limits of memory are those of the least one");
        let seeds = seeds.and_then(Result::ok);
        let seeds = seeds.unwrap_or_else(config::seeds::Seeds::none);
        let derived = config::Derived::of(&config, memory, date::today(), &seeds);
        Some((config, derived))
    });
    file.ok_or_else(|| file_error(global, &errors, without).print(out))
}

// docs/spec/cli.md#file-with-an-error.
/// The file of a command that only reads the databases, which no error in it stops: the command goes by the keys of the
/// file when each could be read, else by the copy that the last `config env` wrote, on which the installation runs,
/// else by the defaults, and one line of the log names the error.
fn file_to_read(global: &Global) -> (config::Config, config::Derived) {
    let seeds = config::seeds::Seeds::load();
    let mut checked = config::check(&global.config, date::today(), seeds.clone());
    let of_file = checked.readable();
    let (config, by) = match of_file {
        Some(config) => (config, "its other keys"),
        None => match deploy::copy_of(&checked) {
            Some(config) => (config, "the copy that the installation runs on"),
            None => (config::defaults().clone(), "the defaults"),
        },
    };
    if let Some(error) = checked.error() {
        let (file, error) = (global.config.display(), &error.message);
        tracing::warn!(%file, %error, "the file has an error: this answer goes by {by}");
    }
    let memory = config.memory.unwrap_or_else(|| config.layout().smallest());
    let seeds = seeds.and_then(Result::ok);
    let seeds = seeds.unwrap_or_else(config::seeds::Seeds::none);
    let derived = config::Derived::of(&config, memory, date::today(), &seeds);
    (config, derived)
}

/// The failure of a command that a file with `errors` stops; `without`: what it cannot do.
fn file_error(global: &Global, errors: &[config::Finding], without: &str) -> Failure {
    let file = global.config.display();
    Failure::config(
        format!("{file} has an error, so {without}"),
        errors
            .first()
            .map_or_else(String::new, |f| f.message.clone()),
        vec![format!(
            "bigbrotr config check -c {}",
            bigbrotr_core::shell_word(&file.to_string())
        )],
    )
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

/// Why the engines of the environment hold a record that this binary cannot use; `None` also where none answers, and
/// where `migrate` brings it to this binary.
fn refused_record(out: &Out) -> Option<bigbrotr_store::Error> {
    let postgres = login::postgres(&env).ok()??;
    let clickhouse = login::clickhouse_that_counts(&env);
    runtime(out).ok()?.block_on(async {
        let c = Coordination::connect_now(&postgres).await.ok()?;
        let refused = migrations::refused(&c, clickhouse.as_deref()).await;
        refused.filter(|why| !matches!(why, bigbrotr_store::Error::Behind { .. }))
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

/// Prints what a command says before its first step.
fn begins(plan: &Plan, out: &Out) {
    match plan {
        // No part of the result: a pipe and `--json` have the rows and the document alone on stdout.
        Plan::NextMinute(_) | Plan::AfterLive if out.style().quiet => {}
        Plan::NextMinute(_) | Plan::AfterLive => {
            out.line(render::plan::begin(plan, out.style()).trim_end())
        }
        plan => out.step(|style| render::plan::begin(plan, style)),
    }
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

    // Property: `backup run` that waits for the next minute says so in one plain line with the time, the same on a
    // terminal and in a pipe, and stdout does not get it: with `--json` it holds the document alone. Source of truth:
    // docs/spec/cli.md#backup; 1798117260 is 2026-12-24 13:01 UTC.
    #[test]
    fn the_next_minute_is_no_result() {
        let plan = Plan::NextMinute(1_798_117_260);
        for tty in [true, false] {
            let style = cli::Style {
                tty,
                color: tty,
                quiet: false,
                detail: false,
                cite: false,
                width: 80,
            };
            assert_eq!(
                render::plan::begin(&plan, &style),
                "a backup of this minute exists: the next one starts at 13:01 UTC\n"
            );
        }
        let out = Out::kept();
        begins(&plan, &out);
        assert_eq!(out.taken(), "");
    }

    // Property: each class of failure exits with its code, and "cannot answer" is never "not found": an
    // `index-incomplete` problem exits 1, a `not-found` problem 4. Source of truth: the table of
    // docs/spec/cli.md#exit-codes and its line "with an incomplete id index a command never says not found";
    // docs/spec/api.md#errors for the types and statuses.
    #[test]
    fn failure_classes() {
        let incomplete = Failure::read(&ReadError::IndexIncomplete(Incomplete {
            locator: Locator::IdIndex,
            progress: Some(62),
        }));
        assert_eq!(exit_code(incomplete.class), 1);
        assert_eq!(incomplete.problem.kind, "/docs/problems#index-incomplete");
        assert_eq!(incomplete.problem.status, 503);
        let missing =
            Failure::not_found(Sought::Event, "no event".into(), String::new(), Vec::new());
        assert_eq!(exit_code(missing.class), 4);
        assert_eq!(missing.problem.kind, "/docs/problems#not-found");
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
            Error::NotDeleted { table: "events" },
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
            Error::LocatorRows {
                table: "by_time",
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
        assert_eq!(seen, 36);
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

    /// The `Facts` of `bigbrotr -c <file> backup verify` as `run` gives them to the store, with the header and first line
    /// of `config/tracer-seeds.txt` as the seed list.
    fn verify_facts(file: &std::path::Path) -> bigbrotr_store::ops::Facts {
        use bigbrotr_store::ops::backup::BackupCmd;
        let args = ["bigbrotr", "-c", file.to_str().unwrap(), "backup", "verify"];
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
            StoreCmd::Ops(OpsCmd::Backup(BackupCmd::Verify { facts, .. })) => facts,
            other => panic!("{args:?} gave {other:?}"),
        }
    }

    // Property: a command of the backups gets `disk_free_min` and `backups` of the file of `-c` (or `BIGBROTR_CONFIG`, the
    // same argument): "200GB" gives 200 × 10^9 bytes, and "141 days" 141; no file and a file with a malformed value give
    // none, and `Facts::disk_free_min` then refuses with exit 2 and names the key. The `-c` of each parse wins over a
    // `BIGBROTR_CONFIG` of the test process. Source of truth: the files written here, docs/spec/config.md#resources
    // ("`GB` = 10^9 bytes", "A bare number is an error"), its row `"7GB"` of the shares (ClickHouse 4.19 GB), and the
    // exit 2 of a refusal in docs/spec/cli.md#exit-codes.
    #[test]
    fn the_backups_take_the_keys_of_the_file() {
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
                "memory = \"7GB\"",
                &format!("memory = \"7GB\"\nbackups = \"141 days\"\ndisk_free_min = {value}"),
                1,
            );
            assert_ne!(text, example, "the example has no memory = \"7GB\" line");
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
            let facts = verify_facts(&file);
            assert_eq!(
                facts.config.as_ref().map(|c| c.disk_free_min),
                want,
                "{file:?}"
            );
            if let Some(checked) = &facts.config {
                assert_eq!((checked.clickhouse_share + 5_000_000) / 10_000_000, 419);
                assert_eq!(checked.backup_days, 141);
            }
            if want.is_none() {
                let refused = facts.config("backup verify").unwrap_err();
                assert_eq!(refused.exit_code(), 2, "{refused}");
                assert!(refused.to_string().contains("disk_free_min"), "{refused}");
            }
        }
        std::fs::remove_file(sized).unwrap();
        std::fs::remove_file(bare).unwrap();
    }

    // Property: `doctor` gets the setup gap `ranking` from the file of `-c`: there with no `[rank] seeds`, not there
    // with a seed; a file with an error and no file have no such gap, as their error comes first. Source of truth:
    // docs/spec/deploy.md#setup-gaps, the files written here.
    #[test]
    fn doctor_takes_the_ranking_gap_of_the_file() {
        let example = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../config/example.toml"
        ))
        .unwrap();
        let seed = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
        for (case, text, want) in [
            ("off", Some(example.clone()), true),
            (
                "on",
                Some(format!("{example}\n[rank]\nseeds = [\"{seed}\"]\n")),
                false,
            ),
            (
                "bad",
                Some(format!("{example}\n[rank]\nseeds = [1]\n")),
                false,
            ),
            ("missing", None, false),
        ] {
            let name = format!("bigbrotr-ranking-{}-{case}.toml", std::process::id());
            let path = std::env::temp_dir().join(name);
            if let Some(text) = &text {
                std::fs::write(&path, text).unwrap();
            }
            let args = ["bigbrotr", "-c", path.to_str().unwrap(), "doctor"];
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Store(cmd) = cli.command else {
                panic!("{args:?} is not a store command");
            };
            let seeds = || {
                Some(config::seeds::parse(
                    "# date: 2026-12-14\n# network_rate: 3000000\n# relays_per_event: 9.69\nwss://nos.lol  # 0.178 1\n",
                ))
            };
            let StoreCmd::Ops(OpsCmd::Doctor { facts, .. }) = with_file(cmd, &cli.global, seeds)
            else {
                panic!("{args:?} is not doctor");
            };
            let gaps = facts.setup.unwrap();
            let shown = gaps
                .iter()
                .any(|g| g.id == bigbrotr_core::doc::SetupId::Ranking);
            assert_eq!(shown, want, "{case}: {gaps:?}");
            if text.is_some() {
                std::fs::remove_file(path).unwrap();
            }
        }
    }

    // Property (#2217): `migrate` gives the user step the ClickHouse share of `memory` in the file of `-c` and the cores
    // that `config env` gives ClickHouse. With no file, or one that has an error for it, as no `memory`, it does not
    // start: exit 2, as every role. A key of another service is not its business, so a wrong one changes nothing.
    // `--dry-run` writes nothing and reads no file. Source of truth: docs/spec/config.md#shares, 1.25 GiB and 69 % of
    // what `memory` has above the needs of all, 2,866,489,088: 1,342,177,280 + (6 × 10^9 − 2,866,489,088) × 0.69 =
    // 3,504,299,809, by hand; and for 24 GB, where collect has its most for one relay, 24 × 10^9 less those 5,613,380,864
    // and the 738,197,504 of the four other services; the cores of docs/spec/config.md#cores; the files written here.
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
                Ok(3_504_299_809),
            ),
            (
                "24gb",
                format!("{relays}[resources]\nmemory = \"24GB\"\n"),
                Ok(17_648_421_632),
            ),
            (
                "own",
                "[resources]\nmemory = \"6GB\"\n".to_owned(),
                Ok(3_504_299_809),
            ),
            (
                "small",
                "[resources]\nmemory = \"2GB\"\n".to_owned(),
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
                Ok(3_504_299_809),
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
