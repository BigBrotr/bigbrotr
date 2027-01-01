//! `bigbrotr init`: makes an installation in the folder where it runs. It asks which relays to read and how much to keep,
//! and shows what each answer takes on this computer; every other setting has a good default. It writes over nothing, and
//! a run that fails leaves nothing behind.

use std::io::IsTerminal;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use bigbrotr_core::doc::every_key_required;
use bigbrotr_core::keep::{Events, Since};
use schemars::JsonSchema;
use serde::Serialize;

use crate::cli::{Failure, Out, Style};
use crate::install::apply::{Ready, found};
use crate::install::{FILE, SECRETS, user};
use crate::render::form::{about_bytes, size as bytes, thousands};
use crate::render::screen::Screen;
use crate::settings::events;
use crate::settings::forecast::Forecast;
use crate::settings::seeds::{PPM, Seeds};
use crate::settings::show::{Machine, Plan};
use crate::settings::table::Row;
use crate::settings::value::{QuietHour, quoted};
use crate::settings::{APPLY, File, Finding, Settings, row, rows, write};

/// The first line of the file that `init --restore` writes: `bigbrotr restore` puts the one of the backup in its place,
/// and only what this file sets stays (`of_this_machine`).
const PLACEHOLDER: &str = "# This folder waits for its restore: bigbrotr restore puts the settings of the backup here. \
                           What this file sets stays.";
/// Behind a value of that file that ends with the restore; then `, then` and the one that a person gave, if any.
const UNTIL: &str = " # until the restore";
const THEN: &str = ", then ";

/// The relays of the second answer to the first question.
const BEST: usize = 100;
/// The column of a text after its label.
const AT: usize = 16;

// The answers are text, and not parsed values: clap repeats a refused value, and a URL can hold a password.
#[derive(clap::Args, Clone, Debug, Default)]
pub(crate) struct InitArgs {
    /// Which relays: discovered, none, or a number, as 100, for those that carry the most
    #[arg(long, value_name = "WHICH", conflicts_with = "relay")]
    relays: Option<String>,
    /// Only this relay; repeat it for more than one
    #[arg(long, value_name = "URL")]
    relay: Vec<String>,
    /// How much to keep: all, new, a time as 18mo, a day as 2024-01-01, or a size as 500GB
    #[arg(long, value_name = "EVENTS")]
    keep: Option<String>,
    /// The folder of the data; default: ./data
    #[arg(long, value_name = "FOLDER")]
    data: Option<String>,
    /// Where a copy goes each night: file:///<folder> or s3://<bucket>/<folder>
    #[arg(long, value_name = "URL")]
    backup: Option<String>,
    /// Any setting, as keep.text_max=16KiB; repeat it for more than one
    #[arg(long, value_name = "NAME=VALUE")]
    set: Vec<String>,
    /// Make the folder for a restore of the copies at this place. It asks nothing: each setting that no flag gives
    /// comes from the backup
    #[arg(long, value_name = "URL")]
    restore: Option<String>,
    /// Ask nothing: what has no flag gets its default
    #[arg(long)]
    yes: bool,
    /// Start nothing afterwards
    #[arg(long)]
    no_start: bool,
}

/// `bigbrotr.init/1`: what `init` made.
#[derive(Serialize, JsonSchema)]
#[schemars(transform = every_key_required)]
pub(crate) struct InitDoc {
    format: Format,
    ok: bool,
    files: Vec<String>,
    folders: Vec<String>,
    /// What the settings become on this machine.
    plan: Plan,
    /// The commands to run now, in their order.
    then: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
enum Format {
    #[serde(rename = "bigbrotr.init/1")]
    V1,
}

/// The settings that a person gave, each as the file has it.
#[derive(Clone, Debug, Default)]
struct Answers(Vec<(String, String)>);

impl Answers {
    fn set(&mut self, path: &str, value: String) {
        self.0.retain(|(other, _)| other != path);
        self.0.push((path.to_owned(), value));
    }

    fn has(&self, path: &str) -> bool {
        self.0.iter().any(|(other, _)| other == path)
    }

    /// The answers as a file, read and checked as every other one.
    fn file(&self) -> File {
        let mut tables: Vec<&str> = rows().map(|row| row.table).collect();
        tables.dedup();
        let mut text = String::new();
        for table in tables {
            let of_table = self.0.iter().filter_map(|(path, value)| {
                let row = row(path).filter(|row| row.table == table)?;
                Some(format!("{} = {value}\n", row.name))
            });
            let lines: String = of_table.collect();
            if !lines.is_empty() {
                text.push_str(&format!("[{table}]\n{lines}"));
            }
        }
        File::parse(Path::new(FILE), text)
    }

    /// Until the restore the copies are read at `from`, and no relay is read, as a restore fills an empty record. What a
    /// person gave for these two waits behind them.
    fn waits_for_restore(&mut self, from: &str) -> Result<(), Failure> {
        let given = self.settings()?;
        for (path, value) in [("backup.to", quoted(from)), ("collect.relays", "[]".into())] {
            let then = row(path).filter(|_| self.has(path));
            let then = then.map(|row| format!("{THEN}{}", (row.write)(&given)));
            let until = match (path, &then) {
                // It goes on there.
                ("backup.to", None) => "",
                _ => UNTIL,
            };
            self.set(path, format!("{value}{until}{}", then.unwrap_or_default()));
        }
        Ok(())
    }

    /// The settings, or the refusal with every wrong answer.
    fn settings(&self) -> Result<Settings, Failure> {
        self.file().sound().map_err(|errors| refused(&errors))
    }
}

/// No line: a person gave no file.
fn refused(errors: &[Finding]) -> Failure {
    let lines = errors.iter().map(|error| {
        Finding {
            line: None,
            ..error.clone()
        }
        .to_string()
    });
    let lines: Vec<String> = lines.collect();
    Failure::usage(
        "an answer is not right".to_owned(),
        format!("{}\nnothing was written", lines.join("\n")),
        vec![
            "bigbrotr init --help".to_owned(),
            "bigbrotr settings --all".to_owned(),
        ],
    )
}

/// `text` of a flag as a value of the file: as it is when it is one, else as a text.
fn as_value(text: &str) -> String {
    match toml::from_str::<toml::Table>(&format!("x = {text}")) {
        Ok(table) if table.len() == 1 => text.to_owned(),
        _ => quoted(text),
    }
}

/// What the flags say.
fn given(args: &InitArgs, seeds: &Seeds) -> Result<Answers, Failure> {
    let mut answers = Answers::default();
    for set in &args.set {
        let (path, value) = set.split_once('=').unwrap_or((set, ""));
        let Some(row) = row(path.trim()) else {
            return Err(Failure::usage(
                format!("there is no setting {}", path.trim()),
                "--set takes the table, the name and the value, as keep.events=18mo; nothing was written".to_owned(),
                vec!["bigbrotr settings --all".to_owned()],
            ));
        };
        answers.set(&row.path(), as_value(value.trim()));
    }
    if !args.relay.is_empty() {
        answers.set(
            "collect.relays",
            list(args.relay.iter().map(String::as_str)),
        );
    }
    if let Some(which) = &args.relays {
        let value = which_relays(which, seeds).map_err(|why| wrong("--relays", &why))?;
        answers.set("collect.relays", value);
    }
    for (path, flag) in [
        ("keep.events", &args.keep),
        ("machine.data", &args.data),
        ("backup.to", &args.backup),
    ] {
        if let Some(value) = flag {
            answers.set(path, quoted(value));
        }
    }
    Ok(answers)
}

fn wrong(flag: &str, why: &str) -> Failure {
    Failure::usage(
        format!("{flag} is not right"),
        format!("{why}; nothing was written"),
        vec!["bigbrotr init --help".to_owned()],
    )
}

fn list<'a>(urls: impl Iterator<Item = &'a str>) -> String {
    let urls: Vec<String> = urls.map(quoted).collect();
    format!("[{}]", urls.join(", "))
}

/// The value of `relays` for an answer: `discovered`, `none`, how many of the known ones, or addresses.
fn which_relays(text: &str, seeds: &Seeds) -> Result<String, String> {
    match text.trim() {
        "discovered" => Ok(quoted("discovered")),
        "none" => Ok("[]".to_owned()),
        text if text.bytes().all(|b| b.is_ascii_digit()) => {
            let known = seeds.lines.len();
            match text.parse::<usize>() {
                Ok(n) if (1..=known).contains(&n) => {
                    Ok(list(seeds.lines[..n].iter().map(|line| line.url.as_str())))
                }
                _ => Err(format!(
                    "{} relays are known: write a number from 1 on",
                    thousands(len(known))
                )),
            }
        }
        text if text.contains('.') => {
            let urls = text.split([' ', ',']).filter(|url| !url.is_empty());
            let urls: Vec<String> = urls
                .map(|url| match url.contains("://") {
                    true => url.to_owned(),
                    false => format!("wss://{url}"),
                })
                .collect();
            Ok(list(urls.iter().map(String::as_str)))
        }
        _ => Err("write the addresses, as relay.example.com, how many of the known ones, discovered or none".to_owned()),
    }
}

/// `bigbrotr init`.
pub(crate) fn command(args: &InitArgs, out: &Out) -> Result<u8, Failure> {
    let seeds = Seeds::load()
        .map_err(|why| Failure::internal("the list of known relays is not right".into(), why))?;
    let mut answers = given(args, &seeds)?;
    defaults_of_host(&mut answers, args.restore.is_some());
    if let Some(from) = &args.restore {
        answers.waits_for_restore(from)?;
    }
    let settings = answers.settings()?;
    let found = found(&settings);
    if !found.is_empty() {
        return Err(Failure::usage(
            format!(
                "this folder has an installation or a part of one: {}",
                found.join(", ")
            ),
            "init writes over nothing; to go on with it, or to make another one:".to_owned(),
            vec![
                APPLY.to_owned(),
                "mkdir ../bigbrotr2 && cd ../bigbrotr2".to_owned(),
            ],
        ));
    }
    let machine = Machine::here(&settings.machine.data.0);
    if args.restore.is_none() {
        let asks = !args.yes && std::io::stdin().is_terminal() && !out.json();
        if !args.yes && !asks && !(answers.has("collect.relays") && answers.has("keep.events")) {
            return Err(Failure::usage(
                "init has two questions, and here is no terminal to ask them on".to_owned(),
                "nothing was written".to_owned(),
                vec![
                    "bigbrotr init --yes".to_owned(),
                    "bigbrotr init --help".to_owned(),
                ],
            ));
        }
        let mut questions = Questions {
            out,
            seeds: &seeds,
            machine,
            asks,
        };
        questions.hello();
        questions.relays(&mut answers)?;
        questions.events(&mut answers)?;
    }

    let settings = answers.settings()?;
    let text = match args.restore.is_some() {
        true => format!("{PLACEHOLDER}\n{}", answers.file().text),
        false => write::file(&settings, &["collect.relays", "keep.events"]),
    };
    let needs_login =
        settings.needs_backup_login() && !Path::new(SECRETS).join("backup_credentials").exists();
    let ready = Ready::of(File::parse(Path::new(FILE), text), true)?;
    let written = ready.write(true)?;
    let login =
        "write secrets/backup_credentials, mode 0600, one line: <key id> <secret>".to_owned();
    let then: &[&str] = match args.restore.is_some() {
        true => &["./bigbrotr restore", "./bigbrotr apply"],
        false => &["docker compose up -d", "./bigbrotr login-link"],
    };
    let then = then.iter().map(|command| (*command).to_owned());
    // No service runs as root, so a folder of root is none in which `apply` can write.
    let (uid, gid) = user();
    let is_of_root = std::fs::metadata(".").is_ok_and(|folder| folder.uid() == 0);
    let chown = (is_of_root && uid != 0).then(|| format!("chown {uid}:{gid} ."));
    let doc = InitDoc {
        format: Format::V1,
        ok: true,
        files: written.files,
        folders: written.folders,
        plan: ready.plan,
        then: chown
            .into_iter()
            .chain(needs_login.then_some(login))
            .chain(then)
            .collect(),
    };
    Ok(out.document(&doc, |style| text_of(&doc, args.restore.is_some(), style)))
}

/// The settings of this machine in the file `own` of `init --restore`, each with its value, which the ones of the backup
/// do not replace: where its data is and its name, and what a person gave to `init` or wrote into the file since. The
/// copies go on to `from`, where they were read, unless a person gave another place. `None`: `own` waits for no restore.
pub(crate) fn of_this_machine(
    own: &str,
    from: Option<&str>,
) -> Option<Vec<(&'static Row, String)>> {
    if own.lines().next() != Some(PLACEHOLDER) {
        return None;
    }
    let file = File::parse(Path::new(FILE), own.to_owned());
    let kept = rows().filter_map(|row| {
        let path = row.path();
        let line = file.line_of(&path).and_then(|at| own.lines().nth(at - 1));
        let value = match (line.and_then(|line| line.split_once(UNTIL)), from) {
            (Some((_, then)), _) => then.strip_prefix(THEN)?.to_owned(),
            (None, Some(from)) if path == "backup.to" => quoted(from),
            _ if line.is_some() || ["machine.data", "machine.project"].contains(&path.as_str()) => {
                (row.write)(&file.settings)
            }
            _ => return None,
        };
        Some((row, value))
    });
    Some(kept.collect())
}

/// What the host says, where no flag said it: the name of the folder, and the hour of its night, which a restore brings.
fn defaults_of_host(answers: &mut Answers, restores: bool) {
    let offset = crate::env("TZ").and_then(|offset| QuietHour::at_offset(&offset));
    let offset = offset.filter(|_| !restores);
    if let Some(hour) = offset.filter(|hour| *hour != QuietHour::default())
        && !answers.has("machine.quiet_hour")
    {
        answers.set("machine.quiet_hour", quoted(&hour.to_string()));
    }
    let name = crate::machine::folder_name().map(|name| project_name(&name));
    if let Some(name) = name.filter(|name| name != "bigbrotr" && !name.is_empty())
        && !answers.has("machine.project")
    {
        answers.set("machine.project", quoted(&name));
    }
}

/// The name that Docker Compose gives the project of a folder `folder`.
fn project_name(folder: &str) -> String {
    let holds = |c: &char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(*c);
    let name: String = folder.to_lowercase().chars().filter(holds).collect();
    name.trim_start_matches(['-', '_']).to_owned()
}

struct Questions<'a> {
    out: &'a Out,
    seeds: &'a Seeds,
    machine: Machine,
    /// A person is there; else each question gets its default.
    asks: bool,
}

impl Questions<'_> {
    fn hello(&self) {
        let memory = self
            .machine
            .memory
            .map(|memory| format!("{} of memory", bytes(memory)));
        let free = self
            .machine
            .free
            .map(|free| format!("{} free on the disk", bytes(free)));
        let has = memory
            .into_iter()
            .chain([format!("{} cores", self.machine.cores)])
            .chain(free);
        let has: Vec<String> = has.collect();
        self.out.step(|_| {
            format!(
                "BigBrotr {} observes Nostr.\nThis computer has {}.\n",
                env!("CARGO_PKG_VERSION"),
                has.join(", ")
            )
        });
    }

    /// Asks until `read` takes the answer; an empty one is the default.
    fn ask(
        &self,
        text: &str,
        default: &str,
        read: impl Fn(&str) -> Result<String, String>,
    ) -> Result<String, Failure> {
        let mut text = text.to_owned();
        loop {
            let prompt = format!("? [{default}] ");
            let Some(answer) = self.out.ask(|_| std::mem::take(&mut text), &prompt) else {
                return Err(Failure::usage(
                    "the input ended before an answer".to_owned(),
                    "nothing was written".to_owned(),
                    vec!["bigbrotr init --yes".to_owned()],
                ));
            };
            let answer = match answer.trim() {
                "" => default,
                answer => answer,
            };
            match read(answer) {
                Ok(value) => return Ok(value),
                Err(why) => text = format!("  {why}\n"),
            }
        }
    }

    fn relays(&mut self, answers: &mut Answers) -> Result<(), Failure> {
        if answers.has("collect.relays") {
            return Ok(());
        }
        let known = self.seeds.lines.len();
        if !self.asks {
            return match known {
                0 => Err(wrong("--relay", crate::settings::NO_SEEDS)),
                _ => {
                    answers.set("collect.relays", quoted("discovered"));
                    Ok(())
                }
            };
        }
        let best = BEST.min(known);
        let share = self
            .seeds
            .lines
            .get(best.saturating_sub(1))
            .map_or(0, |line| line.share);
        let text = match known {
            0 => "\n1/2  Which relays? Type their addresses, as relay.example.com.\n".to_owned(),
            _ => format!(
                "\n1/2  Which relays?\n\
                 \x20    1  all: {} known ones to start, and those that it finds\n\
                 \x20    2  the {best} that carry the most: {} % of all events\n\
                 \x20    Or type the addresses of your own, as relay.example.com.\n",
                thousands(len(known)),
                share * 100 / PPM
            ),
        };
        let default = if known == 0 { "" } else { "1" };
        let value = self.ask(&text, default, |answer| {
            let value = match answer {
                "1" if known > 0 => quoted("discovered"),
                "2" if known > 0 => which_relays(&best.to_string(), self.seeds)?,
                "" => return Err("type at least one address".to_owned()),
                other => which_relays(other, self.seeds)?,
            };
            checked(answers, "collect.relays", &value)?;
            Ok(value)
        })?;
        answers.set("collect.relays", value);
        Ok(())
    }

    /// What the relays bring when the record keeps `events`; `None`: nobody knows these relays yet.
    fn forecast(&self, settings: &Settings, events: Events) -> Option<Forecast> {
        let mut settings = settings.clone();
        settings.keep.events = events;
        let (_, fit) = Plan::of(&settings, self.seeds, self.machine).ok()?;
        Forecast::of(&settings, &fit.load, self.seeds, crate::date::today())
    }

    fn events(&mut self, answers: &mut Answers) -> Result<(), Failure> {
        if answers.has("keep.events") {
            return Ok(());
        }
        let settings = answers.settings()?;
        let all = self.forecast(&settings, Events::Since(Since::All));
        let free = self.machine.free;
        let fitting = all
            .as_ref()
            .zip(free)
            .and_then(|(all, free)| all.fitting(free));
        // The first one, also where the disk holds less: what removes events is only ever asked for by a person.
        let mut choices = vec![(Events::Since(Since::All), "all that the relays have")];
        choices.extend(fitting.map(|size| {
            let name = "as much as fits; the oldest months are removed, for good";
            (Events::Size(size), name)
        }));
        let year = "the last 12 months; what is older is removed, for good";
        choices.push((Events::Since(Since::Months(12)), year));
        choices.push((Events::New, "from now on"));
        if !self.asks {
            return Ok(());
        }
        let mut text = "\n2/2  How much of Nostr is kept?\n".to_owned();
        for (n, (events, name)) in choices.iter().enumerate() {
            let name = match events {
                Events::Size(size) => format!("{} on the disk: {name}", bytes(*size)),
                _ => (*name).to_owned(),
            };
            let cost = self.forecast(&settings, *events).map(|f| cost(&f, free));
            let cost = cost
                .map(|cost| format!("\n        {cost}"))
                .unwrap_or_default();
            text.push_str(&format!("     {}  {name}{cost}\n", n + 1));
        }
        text.push_str("     Or type another: 18mo, a day as 2024-01-01, or a size as 500GB.\n");
        let value = self.ask(&text, "1", |answer| {
            let number = answer
                .parse::<usize>()
                .ok()
                .and_then(|n| choices.get(n.checked_sub(1)?));
            let value = number.map_or_else(
                || quoted(answer),
                |(events, _)| quoted(&events::word(*events)),
            );
            checked(answers, "keep.events", &value)?;
            Ok(value)
        })?;
        answers.set("keep.events", value);
        Ok(())
    }
}

/// `value` is right for the setting `path`; `Err`: why not.
fn checked(answers: &Answers, path: &str, value: &str) -> Result<(), String> {
    let mut answers = answers.clone();
    answers.set(path, value.to_owned());
    let errors = answers.file().errors;
    let error = errors.into_iter().find(|error| error.key == path);
    error.map_or(Ok(()), |error| Err(error.message))
}

/// What `forecast` takes of a disk with `free` bytes, in one line.
fn cost(forecast: &Forecast, free: Option<u64>) -> String {
    let past = match forecast.history {
        0 => String::new(),
        history => format!("about {} at once, then ", about_bytes(history)),
    };
    let month = about_bytes(forecast.month);
    let lasts = free.map(|free| match forecast.months(free) {
        None => "more than this disk has".to_owned(),
        Some(u64::MAX) => "it stays inside this disk".to_owned(),
        Some(months) if months >= 24 => format!("this disk is enough for {} years", months / 12),
        Some(months) => format!("this disk is enough for {months} months"),
    });
    match (forecast.most, lasts) {
        (Some(_), Some(lasts)) => lasts,
        (_, Some(lasts)) => format!("{past}{month} a month: {lasts}"),
        (_, None) => format!("{past}{month} a month"),
    }
}

fn len(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn text_of(doc: &InitDoc, restores: bool, style: &Style) -> String {
    let mut screen = Screen::new(style, AT);
    screen.gap();
    let done = match restores {
        true => "this folder is ready for the restore",
        false => "BigBrotr is installed in this folder",
    };
    screen.done(true, done);
    screen.gap();
    doc.plan.say(&mut screen);
    screen.gap();
    screen.row(
        "bigbrotr.toml",
        &[vec![
            "every setting; change one, then ./bigbrotr apply".to_owned(),
        ]],
    );
    screen.row(
        "secrets/",
        &[vec![
            "its keys: keep a copy of identity_key at another place".to_owned(),
        ]],
    );
    screen.row(
        "README.md",
        &[vec!["what stands where, and what you can type".to_owned()]],
    );
    screen.gap();
    for command in &doc.then {
        screen.row("then", &[vec![command.clone()]]);
    }
    screen.end()
}
