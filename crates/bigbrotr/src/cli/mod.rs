//! The command tree, the global options and the one output type (docs/spec/cli.md#rules, #output): data on stdout,
//! logs on stderr; with `--json` one document on stdout, a `bigbrotr.problem/1` for a failed command.

use std::borrow::Cow;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use bigbrotr_census::CensusCmd;
use bigbrotr_core::csv;
use bigbrotr_core::doc::ProblemDoc;

use crate::export::ExportArgs;
use crate::import::ImportArgs;
use crate::remove::{RemoveArgs, RemovedArgs};
use bigbrotr_serve::ServeCmd;
use bigbrotr_serve::place::{Form, Screen};
use bigbrotr_store::StoreCmd;
use bigbrotr_store::ops::OpsCmd;
use bigbrotr_store::ops::page::Page;
use bigbrotr_store::ops::progress::{ascii_terminal, dumb_terminal};
use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use schemars::JsonSchema;
use serde::Serialize;

use crate::caller;
use crate::init::InitArgs;
use crate::install::apply::ApplyArgs;
use crate::keep::KeepArgs;
use crate::places::{PlaceCmd, RelayArgs};
use crate::render::form::Listing;
use crate::render::screen::WIDTH;
use crate::render::{self, mark::Mark};
use crate::settings::show::SettingsArgs;

pub(crate) mod args;
mod fail;
pub(crate) mod help;
mod reference;

pub(crate) use args::{
    BackupArgs, BackupCmd, KeyCmd, NewKey, RebuildArgs, RelayAddArgs, RelayAliasArgs,
    RelayBlockArgs, RelayDiscoverArgs, RelayListArgs, RelayShowArgs, RelaySyncArgs, RestoreArgs,
    Shell, TokenCmd, UpgradeArgs,
};
pub(crate) use fail::{
    Action, COPY_FOLDER, COPY_OR_GIVE, Class, Confirm, Failure, LIVE_COMES_FIRST, out_of_sight,
};
pub(crate) use reference::{relay_named, relay_reference};

#[derive(Parser, Debug)]
#[command(name = "bigbrotr", version = bigbrotr_net::VERSION, about = help::ABOUT)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub(crate) global: Global,
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(clap::Args, Debug)]
pub(crate) struct Global {
    /// The file with the settings; default: bigbrotr.toml of this folder
    #[arg(
        short,
        long,
        global = true,
        value_name = "FILE",
        env = "BIGBROTR_CONFIG"
    )]
    config: Option<PathBuf>,
    /// Print one JSON document on stdout
    #[arg(long, global = true)]
    pub(crate) json: bool,
    /// Print only the result; on stderr only errors
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    pub(crate) quiet: bool,
    /// More detail on stderr; -vv adds each read of ClickHouse
    #[arg(short, long, global = true, action = ArgAction::Count)]
    pub(crate) verbose: u8,
    /// auto, always or never; NO_COLOR is respected
    #[arg(
        long,
        global = true,
        value_enum,
        value_name = "WHEN",
        hide_possible_values = true,
        default_value_t = Color::Auto
    )]
    pub(crate) color: Color,
}

impl Global {
    /// The settings that the services run on: those of the last `apply`, else those of this folder.
    pub(crate) fn running(&self) -> PathBuf {
        let applied = || Some(PathBuf::from(crate::install::RUNNING)).filter(|file| file.exists());
        self.config
            .clone()
            .or_else(applied)
            .unwrap_or_else(|| self.own())
    }

    /// Whether `-c` or the environment names the file, as in every service.
    pub(crate) fn names_a_file(&self) -> bool {
        self.config.is_some()
    }

    /// The file that a person changes.
    pub(crate) fn own(&self) -> PathBuf {
        self.config
            .clone()
            .unwrap_or_else(|| PathBuf::from(crate::install::FILE))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Color {
    Auto,
    Always,
    Never,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
    #[command(flatten)]
    Store(StoreCmd),
    #[command(flatten)]
    Census(CensusCmd),
    /// The events of a question as lines on standard output, or --to a folder the tables as Parquet
    Export(ExportArgs),
    /// Bring files of signed events into the record
    Import(ImportArgs),
    /// Take a pubkey, an event or an import out of the record, and keep it out
    Remove(RemoveArgs),
    /// What was removed, and how far each removal is
    Removed(RemovedArgs),
    /// Read the relays and write the record
    Collect,
    /// Backups, alerts, statistics, repairs, and what is kept
    Maintain,
    #[command(flatten)]
    Serve(ServeCmd),
    /// Make an installation in this folder: two questions, and good defaults
    Init(InitArgs),
    /// What it is set to, and what that takes of this computer; with a name, what a setting does
    Settings(SettingsArgs),
    /// Use bigbrotr.toml: check it, make the files of the services, and start again what reads a change
    Apply(ApplyArgs),
    /// What the record keeps, and the yes to what a smaller [keep] would remove
    Keep(KeepArgs),
    /// Rebuild one derived table from the record
    Rebuild(RebuildArgs),
    /// What is saved of this installation, and a backup now
    Backup(BackupArgs),
    /// Bring an installation back from its backup; with no installation named, show those of the target
    Restore(RestoreArgs),
    /// Show the next release, or move this installation to it
    Upgrade(UpgradeArgs),
    /// The keys of this installation: public names and files, never a secret
    Key {
        #[command(subcommand)]
        cmd: Option<KeyCmd>,
    },
    /// Send a test notice to your alert targets, and say why one is off
    Notify,
    /// Print the login link of the pages; it holds a secret
    LoginLink {
        /// The name of a token of the tokens file; default: ops
        #[arg(long, value_name = "NAME")]
        token: Option<String>,
    },
    /// The tokens that open the pages and the API: name, quota and scope, never a secret
    Token {
        #[command(subcommand)]
        cmd: Option<TokenCmd>,
    },
    /// Print shell completions (bash, zsh, fish)
    #[command(after_help = "Install:
  bash  bigbrotr completions bash \\
          > ~/.local/share/bash-completion/completions/bigbrotr
  zsh   bigbrotr completions zsh > ~/.zfunc/_bigbrotr
        in ~/.zshrc, before compinit: fpath+=~/.zfunc
  fish  bigbrotr completions fish > ~/.config/fish/completions/bigbrotr.fish")]
    Completions {
        /// The shell
        #[arg(value_enum)]
        shell: Shell,
    },
    /// Now: what each role does, and whether something is wrong
    Status(StatusArgs),
    /// Exit 0 when the installation, or one role, is ready
    ///
    /// With a role it is the Compose healthcheck. With none, the one call of a script or of cron: ready while the
    /// verdict of `status` is ok or warn.
    Health {
        /// The role to check; with none, the installation
        #[arg(value_enum)]
        role: Option<Role>,
    },
    /// One relay, and what this installation does with a relay
    Relay(RelayArgs),
    #[command(flatten)]
    Place(PlaceCmd),
    /// The references that come from the code
    #[command(subcommand)]
    Schema(SchemaCmd),
    /// Stay up: Compose runs it in the service reader
    Wait,
}

impl Command {
    /// It shows texts that strangers wrote: a name of a relay, a content.
    pub(crate) fn shows_strangers(&self) -> bool {
        match self {
            Command::Place(place) => place.shows_strangers(),
            command => matches!(command, Command::Relay(_)),
        }
    }

    /// The words of a command that a way forward can name, with no option; empty for the others.
    pub(crate) fn words(&self) -> String {
        match self {
            Command::Store(StoreCmd::Ops(OpsCmd::Doctor { .. })) => "doctor".to_owned(),
            Command::Status(StatusArgs { part: None, .. }) => "status".to_owned(),
            Command::Status(StatusArgs {
                part: Some(part), ..
            }) => format!("status {}", part.name()),
            _ => String::new(),
        }
    }

    /// The role that it runs, `None` for a command: a role runs until a signal and logs from `info`, a command from
    /// `warn` (docs/spec/code.md#roles).
    pub(crate) fn role(&self) -> Option<&'static str> {
        match self {
            Command::Collect => Some("collect"),
            Command::Census(CensusCmd::Census) => Some("census"),
            Command::Maintain => Some("maintain"),
            Command::Serve(ServeCmd::Serve) => Some("serve"),
            _ => None,
        }
    }
}

/// The roles with endpoints, which `health` checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum Role {
    Collect,
    Census,
    Maintain,
    Serve,
}

impl Role {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Role::Collect => "collect",
            Role::Census => "census",
            Role::Maintain => "maintain",
            Role::Serve => "serve",
        }
    }
}

/// `status` (docs/spec/cli.md#status): the first screen, or the detail of one part of it.
#[derive(clap::Args, Debug)]
#[command(subcommand_value_name = "PART", subcommand_help_heading = "Parts")]
pub(crate) struct StatusArgs {
    /// Redraw every 2 s
    #[arg(long, global = true)]
    pub(crate) watch: bool,
    #[command(subcommand)]
    pub(crate) part: Option<StatusPart>,
}

/// The parts of `status` (docs/spec/cli.md#status, "Parts").
#[derive(Clone, Copy, Subcommand, Debug, PartialEq, Eq)]
pub(crate) enum StatusPart {
    /// Whether collect keeps up, and what limits it
    Collect,
    /// How far history is, and why it is slow
    History,
    /// The relays that are not read live now, each with its reason
    Relays,
    /// How many relays are up, and what the census does
    Census,
    /// The free space, what stops when it is low, and how to get more
    Disk,
}

impl StatusPart {
    fn name(self) -> &'static str {
        match self {
            StatusPart::Collect => "collect",
            StatusPart::History => "history",
            StatusPart::Relays => "relays",
            StatusPart::Census => "census",
            StatusPart::Disk => "disk",
        }
    }
}

/// The relay commands (docs/spec/cli.md#relay).
#[derive(Subcommand, Debug)]
pub(crate) enum RelayCmd {
    /// The relays of the registry
    List(RelayListArgs),
    /// Everything known about one relay
    Show(RelayShowArgs),
    /// Add URLs as candidates and run their first validation now
    Add(RelayAddArgs),
    /// Make an address an alias of a relay, or a relay of its own again
    Alias(RelayAliasArgs),
    /// Stop collecting and checking a relay; its past rows stay
    Block(RelayBlockArgs),
    /// Give a blocked relay the state that it had, and ask it again now
    Unblock {
        /// A URL, a host (read as wss://) or a relay number
        relay: String,
    },
    /// Test one relay now: its class, nip77, paged or live
    Check {
        /// A URL, a host (read as wss://) or a relay number
        relay: String,
    },
    /// Queue one history window of one relay as a job that collect runs
    Sync(RelaySyncArgs),
    /// Print the canonical form of URLs under URL rules v1; writes nothing
    Normalize {
        /// The relay URLs
        #[arg(required = true)]
        urls: Vec<String>,
    },
    /// Find the relay URLs of the stored events and add the new ones as candidates
    Discover(RelayDiscoverArgs),
}

#[derive(Subcommand, Debug)]
pub(crate) enum SchemaCmd {
    /// Print the JSON Schema of a document, or the name of every document
    Json {
        /// The document, as status or settings; default: print every name
        name: Option<String>,
        /// The words after the first one of a name written with spaces, for the refusal that gives the name with dots.
        #[arg(hide = true)]
        rest: Vec<String>,
    },
    /// Print the reference of the metrics, as Markdown
    Metrics,
    /// Print the reference of the bb.* views, as Markdown
    Docs,
    /// Print every alert rule: severity, condition, what it says, its fix and its page; as Markdown
    Alerts,
    /// Print the OpenAPI 3.1 document of the HTTP API: what serve gives at /openapi.json
    Openapi,
    /// Print what the API of one release has, changed or lost against an earlier one, as Markdown
    Changes {
        /// The file that schema openapi of the earlier release printed
        older: PathBuf,
        /// The file of the later one
        newer: PathBuf,
    },
}

/// How text for people looks here: a terminal gets aligned columns and symbols, a pipe tab-separated words.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Style {
    pub(crate) tty: bool,
    pub(crate) color: bool,
    pub(crate) quiet: bool,
    /// `-v`: the parts of a screen that name what is inside the program (docs/spec/cli.md#first-screen, rule 5).
    pub(crate) detail: bool,
    /// The columns of the terminal. Only a table takes more than 80 of them (docs/spec/cli.md#first-screen, rule 1).
    pub(crate) width: usize,
}

impl Style {
    /// `✓` on a terminal, `ok` in a pipe.
    pub(crate) fn ok(&self) -> String {
        Mark::Done.show(self)
    }

    /// `✗` on a terminal, `error:` in a pipe: a check that failed (docs/spec/cli.md#output).
    pub(crate) fn fail(&self) -> String {
        Mark::Refused.show(self)
    }

    /// `!` on a terminal, `warning:` in a pipe: a value past its threshold.
    pub(crate) fn attention(&self) -> String {
        Mark::Attention.show(self)
    }

    pub(crate) fn error(&self) -> String {
        self.colored("error:", "31")
    }

    /// The color goes on the word only, never on the sentence.
    fn colored(&self, word: &str, color: &str) -> String {
        if self.tty && self.color {
            format!("\x1b[{color}m{word}\x1b[0m")
        } else {
            word.to_owned()
        }
    }
}

/// The one output type: every byte that a command prints passes here.
pub(crate) struct Out {
    json: bool,
    /// Text for people in ASCII only (docs/spec/cli.md#output).
    ascii: bool,
    /// A redraw clears this terminal first; a pipe and a dumb terminal take each screen after the one before.
    clears: bool,
    style: Style,
    stderr_style: Style,
    /// The document holds texts of strangers, which stay as they are: only the ways forward are commands.
    strangers: bool,
    /// The command that runs, as a way forward names it: `bigbrotr doctor`.
    runs: String,
    /// `kept`: what the command prints on stdout goes here, and what it prints on stderr goes nowhere.
    kept: Option<Mutex<String>>,
}

impl Out {
    /// The JSON output of a command that runs inside another one (`report`), for `taken`.
    pub(crate) fn kept() -> Out {
        let plain = || Style {
            tty: false,
            color: false,
            quiet: true,
            detail: false,
            width: 80,
        };
        Out {
            json: true,
            ascii: false,
            clears: false,
            style: plain(),
            stderr_style: plain(),
            strangers: false,
            runs: String::new(),
            kept: Some(Mutex::default()),
        }
    }

    /// What a `kept` output holds; empty for another one.
    pub(crate) fn taken(self) -> String {
        let kept = self.kept.unwrap_or_default();
        kept.into_inner().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn new(global: &Global) -> Out {
        let env = |name: &str| std::env::var(name).ok();
        let dumb = dumb_terminal(&env);
        // A dumb terminal shows the bytes of a color sequence as text.
        let colored = |tty: bool| match global.color {
            Color::Always => true,
            Color::Never => false,
            Color::Auto => tty && !no_color() && !dumb,
        };
        let (out_tty, err_tty) = (caller::stdout_is_terminal(), caller::stderr_is_terminal());
        let size = rustix::termios::tcgetwinsize(std::io::stdout()).ok();
        let width = terminal_width(&env, size.map(|s| s.ws_col));
        Out {
            json: global.json,
            ascii: ascii_terminal(&env),
            clears: out_tty && !dumb,
            style: Style {
                tty: out_tty,
                color: colored(out_tty),
                quiet: global.quiet,
                detail: global.verbose > 0,
                width,
            },
            stderr_style: Style {
                tty: err_tty,
                color: colored(err_tty),
                quiet: global.quiet,
                detail: global.verbose > 0,
                width,
            },
            strangers: false,
            runs: String::new(),
            kept: None,
        }
    }

    /// This output, for the command `words`, with no option.
    pub(crate) fn of_command(self, words: &str) -> Out {
        let runs = format!("bigbrotr {words}");
        Out { runs, ..self }
    }

    /// This output, for a command that shows what strangers wrote.
    pub(crate) fn of_strangers(self, strangers: bool) -> Out {
        Out { strangers, ..self }
    }

    /// The result of a command: its JSON document with `--json`, else its text, rendered from the same document.
    pub(crate) fn document<T: Serialize>(
        &self,
        doc: &T,
        text: impl FnOnce(&Style) -> String,
    ) -> u8 {
        match self.result(doc, text) {
            Ok(result) => self.stdout(&result),
            Err(code) => code,
        }
    }

    /// The same result again (`status --watch`), in the place of the last one on a terminal. `Err` is the exit code:
    /// 0 when the reader closed the pipe.
    pub(crate) fn redraw<T: Serialize>(
        &self,
        doc: &T,
        text: impl FnOnce(&Style) -> String,
    ) -> Result<(), u8> {
        let clear = if self.clears && !self.json {
            "\x1b[H\x1b[2J"
        } else {
            ""
        };
        let result = self.result(doc, text)?;
        self.write(&format!("{clear}{result}"))
            .map_err(|e| closed(&e))
    }

    /// `Err` is the exit code of a document that is no JSON.
    fn result<T: Serialize>(
        &self,
        doc: &T,
        text: impl FnOnce(&Style) -> String,
    ) -> Result<String, u8> {
        if !self.json {
            let text = text(&self.style);
            return Ok(if self.strangers {
                self.shown(text)
            } else {
                self.people(text)
            });
        }
        json_line(doc).map_err(|e| {
            self.stderr(&format!(
                "{} the document cannot be written as JSON: {e}\n",
                self.stderr_style.error()
            ));
            1
        })
    }

    /// Text for people, each command with the name that the person typed.
    fn people(&self, text: String) -> String {
        self.shown(caller::named(&text).into_owned())
    }

    /// Text as this terminal shows it: ASCII when it wants ASCII.
    fn shown(&self, text: String) -> String {
        if self.ascii {
            render::ascii(&text)
        } else {
            text
        }
    }

    /// A line of a command that runs long, printed when its step ends (docs/spec/cli.md#output, "one line per
    /// phase"): text for people only, so nothing with `--json`, whose stdout holds one document, or with `-q`, which
    /// prints the result only.
    pub(crate) fn step(&self, text: impl FnOnce(&Style) -> String) {
        if !self.json && !self.style.quiet {
            self.stdout(&self.people(text(&self.style)));
        }
    }

    /// `--json`: stdout holds one JSON document.
    pub(crate) fn json(&self) -> bool {
        self.json
    }

    /// The style of stdout.
    pub(crate) fn style(&self) -> &Style {
        &self.style
    }

    /// One part of a result that is printed as it comes (`sql`, docs/spec/cli.md#sql), so no command holds a result
    /// of any size: text for people in the ASCII form when the terminal wants it, JSON as it is (`sql` writes each
    /// character of a row outside printable ASCII as its JSON escape, so the part holds no hidden character). `Err`
    /// when stdout takes no more; a closed pipe (`| head`) is `BrokenPipe`.
    pub(crate) fn part(&self, text: &str) -> std::io::Result<()> {
        let text = if self.json {
            Cow::Borrowed(text)
        } else {
            Cow::Owned(self.shown(text.to_owned()))
        };
        self.write(&text)
    }

    /// A list (docs/spec/cli.md#output), as text or with `--json` as one document a line. Where the whole of it is no
    /// text, `none` says so on stderr, from its last page: no answer at all looks like a fault. An empty one: another
    /// line has said why.
    pub(crate) async fn pages<D: Serialize>(
        &self,
        page: &Page,
        none: impl Fn(&D) -> String,
        read: impl AsyncFnMut(Option<&str>) -> Result<D, Failure>,
        next: impl Fn(&D) -> Option<&String>,
        text: impl Fn(&D, &Style, &mut Listing) -> String,
    ) -> Result<u8, Failure> {
        let mut listing = Listing::new(page);
        let mut is_empty = true;
        self.walk(page, read, next, |doc, more| {
            if self.json {
                return json_line(doc);
            }
            listing.more = more;
            let text = self.people(text(doc, &self.style, &mut listing));
            is_empty &= text.is_empty();
            if is_empty && !more && !self.style.quiet {
                let none = none(doc);
                if !none.is_empty() {
                    self.line(&none);
                }
            }
            Ok(text)
        })
        .await
    }

    /// A list as one CSV file (`--format csv`, docs/spec/api.md#res-stats): one header and a row per item. A file that is
    /// not the whole list says so on stderr.
    pub(crate) async fn csv<D: Serialize + JsonSchema>(
        &self,
        page: &Page,
        read: impl AsyncFnMut(Option<&str>) -> Result<D, Failure>,
        next: impl Fn(&D) -> Option<&String>,
    ) -> Result<u8, Failure> {
        let mut file = None;
        let after = &next;
        self.walk(page, read, &next, |doc, more| {
            let (items, header) = match file.take() {
                Some(items) => (items, String::new()),
                None => {
                    let items = csv::Items::of(doc)?;
                    let header = items.header();
                    (items, header)
                }
            };
            let (rows, n) = items.rows(doc)?;
            if let (false, false, Some(cursor)) = (more || page.all, self.style.quiet, after(doc)) {
                self.line(&format!(
                    "more: {n} rows printed; next page: --cursor {cursor}"
                ));
            }
            file = Some(items);
            let text = header + &rows;
            // A file has the bytes of each value; on a terminal the texts of strangers are inert.
            Ok(if self.style.tty {
                let lines = text.split_terminator("\r\n");
                lines
                    .map(|line| render::inert::inert(line) + "\n")
                    .collect()
            } else {
                text
            })
        })
        .await
    }

    /// The page that `page` names or, with `--all`, page after page until `next` is null or the cursor of the request
    /// again, the end of the data of a walk by arrival (docs/spec/api.md#arrival), each printed as it is read, so the
    /// memory holds one page. `text` gets each page and whether another one follows it. A page that fails ends the walk
    /// with its problem after the pages before it.
    async fn walk<D>(
        &self,
        page: &Page,
        mut read: impl AsyncFnMut(Option<&str>) -> Result<D, Failure>,
        next: impl Fn(&D) -> Option<&String>,
        mut text: impl FnMut(&D, bool) -> Result<String, serde_json::Error>,
    ) -> Result<u8, Failure> {
        let mut cursor = page.cursor.clone();
        loop {
            let doc = read(cursor.as_deref()).await?;
            let asked = cursor.take();
            cursor = next(&doc)
                .filter(|next| page.all && asked.as_ref() != Some(*next))
                .cloned();
            let text = text(&doc, cursor.is_some()).map_err(|e| {
                Failure::internal("a page cannot be written as JSON".into(), e.to_string())
            })?;
            match self.write(&text) {
                Ok(()) if cursor.is_some() => {}
                Ok(()) => return Ok(0),
                // A closed pipe (`| head`) is the reader's choice: no further page is read.
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(0),
                Err(_) => return Ok(1),
            }
        }
    }

    /// The terminal as the printer of the pages takes it; `all`: every row.
    pub(crate) fn screen(&self, all: bool) -> Screen {
        Screen {
            width: self.style.width,
            color: self.style.color,
            ascii: self.ascii,
            all,
        }
    }

    /// An answer of a place, `again` in the place of the last one. The printer of the pages has made the text of strangers
    /// safe; the JSON and a file get the same here, a file only on a terminal. `Err` is the exit code when stdout takes no
    /// more: 0 when the reader closed the pipe.
    pub(crate) fn place(&self, text: &str, form: Form, again: bool) -> Result<(), u8> {
        let json = || {
            let lines = text.lines();
            lines
                .map(|line| render::inert::inert_json(line) + "\n")
                .collect()
        };
        let text = match form {
            // the signed event
            Form::Screen(_) if text.starts_with('{') => json(),
            Form::Json | Form::Lines => json(),
            Form::Rows(_) if self.style.tty => {
                let lines = text.split_terminator("\r\n");
                lines
                    .map(|line| render::inert::inert(line) + "\n")
                    .collect()
            }
            Form::Screen(_) | Form::More(_) | Form::Rows(_) => text.to_owned(),
        };
        let clear = if again && self.clears && !self.json {
            "\x1b[H\x1b[2J"
        } else {
            ""
        };
        self.write(&format!("{clear}{text}"))
            .map_err(|e| closed(&e))
    }

    /// Text that is the result as it is (a JSON Schema).
    pub(crate) fn raw(&self, text: &str) -> u8 {
        self.stdout(text)
    }

    /// A failed command: the text for people on stderr, with `--json` the problem document on stdout too. The command
    /// itself is no way forward from its own failure. Returns `exit`, the code of docs/spec/cli.md#exit-codes.
    pub(crate) fn problem(&self, problem: &ProblemDoc, exit: u8) -> u8 {
        let mut problem = problem.clone();
        problem.fix.retain(|fix| *fix != self.runs);
        let problem = &problem;
        self.stderr(&self.people(render::problem(problem, &self.stderr_style)));
        if self.json
            && let Ok(line) = json_line(problem)
        {
            self.stdout(&line);
        }
        exit
    }

    /// A question on a terminal (docs/spec/cli.md#rules): `text`, rendered with the marks of stderr, then `prompt` on
    /// stderr, so stdout keeps only the result; the answer is one line of stdin, `None` at its end.
    pub(crate) fn ask(&self, text: impl FnOnce(&Style) -> String, prompt: &str) -> Option<String> {
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(self.people(text(&self.stderr_style)).as_bytes());
        answer(prompt, &mut std::io::stdin().lock(), &mut err)
    }

    /// A role that a person started on a terminal says what it is and how it ends, before its first log line.
    pub(crate) fn role(&self, role: &str) {
        if self.stderr_style.tty && !self.stderr_style.quiet {
            self.line(&format!(
                "this runs the {role} role until Ctrl-C; in an installation Compose runs it"
            ));
        }
    }

    /// One line on stderr and no document: the reason of `health` (docs/spec/cli.md#short-commands).
    pub(crate) fn line(&self, text: &str) {
        self.stderr(&self.people(format!("{text}\n")));
    }

    fn stdout(&self, text: &str) -> u8 {
        self.write(text).map_or_else(|e| closed(&e), |()| 0)
    }

    fn write(&self, text: &str) -> std::io::Result<()> {
        match &self.kept {
            Some(kept) => {
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                kept.push_str(text);
                Ok(())
            }
            None => write(text),
        }
    }

    fn stderr(&self, text: &str) {
        if self.kept.is_none() {
            let _ = std::io::stderr().lock().write_all(text.as_bytes());
        }
    }
}

fn write(text: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes()).and_then(|()| out.flush())
}

/// The exit code when stdout takes no more. A closed pipe (`| head`) is the reader's choice: nothing more to say.
fn closed(e: &std::io::Error) -> u8 {
    u8::from(e.kind() != std::io::ErrorKind::BrokenPipe)
}

/// The help or the version, printed before a command is known.
pub(crate) fn own_text(text: &str) -> u8 {
    let env = |name: &str| std::env::var(name).ok();
    let text = caller::named(text);
    let done = if ascii_terminal(&env) {
        write(&render::ascii(&text))
    } else {
        write(&text)
    };
    done.map_or_else(|e| closed(&e), |()| 0)
}

/// The longest answer read: every name that a question asks for (a month, a host, a URL) is shorter.
const ANSWER_BYTES: u64 = 1024;

/// `prompt` on `output`, then one line of `input` without the spaces around it; `None` at the end of the input, on a
/// read error or on bytes that are not UTF-8. A line of `ANSWER_BYTES` or more keeps its spaces, so its start is no
/// name either.
fn answer(prompt: &str, input: &mut impl BufRead, output: &mut impl Write) -> Option<String> {
    let _ = output
        .write_all(prompt.as_bytes())
        .and_then(|()| output.flush());
    let mut line = String::new();
    match input.take(ANSWER_BYTES).read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) if u64::try_from(line.len()).unwrap_or(u64::MAX) >= ANSWER_BYTES => Some(line),
        Ok(_) => Some(line.trim().to_owned()),
    }
}

/// A usage error under `--json`: clap wrote the text on stderr, so only the document goes out, before `Out` exists.
pub(crate) fn usage_doc(problem: &ProblemDoc) {
    if let Ok(line) = json_line(problem) {
        let _ = write(&line);
    }
}

/// `doc` as one line of JSON for stdout. Its strings can hold the bytes of strangers (content, a NIP-11 field, an
/// engine error that quotes a value), and `serde_json` escapes the C0 controls only: every other hidden character is
/// written as its `\u` escape, the same value for a JSON reader and no byte that a terminal does not show as itself
/// (docs/spec/security.md#output).
pub(crate) fn json_line<T: Serialize>(doc: &T) -> serde_json::Result<String> {
    serde_json::to_string(doc).map(|json| format!("{}\n", render::inert::inert_json(&json)))
}

/// The columns of a terminal of `size` columns: `COLUMNS` when it is a number, else the size, else 80. A narrower one
/// counts as 80, the width that every screen is laid out for.
pub(crate) fn terminal_width(env: &impl Fn(&str) -> Option<String>, size: Option<u16>) -> usize {
    env("COLUMNS")
        .and_then(|v| v.parse().ok())
        .filter(|&columns| columns > 0)
        .or(size.map(usize::from))
        .map_or(WIDTH, |columns: usize| columns.max(WIDTH))
}

/// NO_COLOR set and not empty (no-color.org).
pub(crate) fn no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

#[cfg(test)]
mod fixes;

#[cfg(test)]
mod tests {
    use super::*;

    // Property: the prompt goes out before the read, the answer is the first line without its line end and the spaces
    // around it, and an empty input or bytes that are not UTF-8 give no answer. Source of truth: the dialog of
    // the prompt, read by hand.
    #[test]
    fn answer_reads_one_line() {
        let mut shown = Vec::new();
        let got = answer(
            "Type the month to confirm: ",
            &mut &b" 2025-01\r\nmore\n"[..],
            &mut shown,
        );
        assert_eq!(got.as_deref(), Some("2025-01"));
        assert_eq!(shown, b"Type the month to confirm: ");
        assert_eq!(answer("", &mut &b""[..], &mut Vec::new()), None);
        assert_eq!(answer("", &mut &b"\xff\xfe\n"[..], &mut Vec::new()), None);
        // A line longer than any name is cut, never read whole.
        let long = vec![b'1'; 10_000];
        let got = answer("", &mut &long[..], &mut Vec::new()).unwrap();
        assert_eq!(got.len(), 1024);
        // The spaces after a name hide nothing: what follows them is part of the answer.
        let hidden = format!("2025-01{}2025-02\n", " ".repeat(2_000));
        let got = answer("", &mut hidden.as_bytes(), &mut Vec::new()).unwrap();
        assert_ne!(got, "2025-01");
    }

    // Property: a document whose strings, a value and a key, hold every C0 and C1 control, DEL, and each bidirectional
    // and invisible character is one line of JSON with none of them raw but its last line feed, and reads back as the
    // same document. Source of truth: the lists of docs/spec/security.md#output, the C0 and C1 ranges of ECMA-48, and
    // RFC 8259 section 7 (a `\u` escape is the same character).
    #[test]
    fn json_line_is_inert() {
        let hidden: Vec<char> = (0u32..0x20)
            .chain(0x7f..0xa0)
            .chain(0x200b..=0x200f)
            .chain(0x202a..=0x202e)
            .chain(0x2066..=0x2069)
            .chain([0x061c, 0x2028, 0x2029, 0x2060, 0xfeff])
            .filter_map(char::from_u32)
            .collect();
        let hostile = format!(
            "{}attic \u{202e}exe.txt \u{1b}[2J\u{9b}31m",
            hidden.iter().collect::<String>()
        );
        let mut doc = serde_json::Map::new();
        doc.insert("detail".into(), hostile.clone().into());
        doc.insert(hostile.clone(), vec![hostile].into());
        let doc = serde_json::Value::Object(doc);
        let line = json_line(&doc).unwrap();
        let body = line.strip_suffix('\n').unwrap();
        assert!(!body.chars().any(|c| hidden.contains(&c)), "{body:?}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap(),
            doc
        );
    }
}
