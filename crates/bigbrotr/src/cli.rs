//! The command tree, the global options and the one output type (docs/spec/cli.md#rules, #output): data on stdout,
//! logs on stderr; with `--json` one document on stdout, a `bigbrotr.problem/1` for a failed command.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use bigbrotr_store::StoreCmd;
use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use serde::Serialize;

use crate::doc::{ProblemDoc, ProblemFormat};
use crate::render;

/// Discover, monitor and archive the Nostr network, with provenance, on your own machine.
#[derive(Parser, Debug)]
#[command(name = "bigbrotr", version)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub(crate) global: Global,
    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(clap::Args, Debug)]
pub(crate) struct Global {
    /// The configuration file
    #[arg(
        short,
        long,
        global = true,
        env = "BIGBROTR_CONFIG",
        default_value = "/etc/bigbrotr/bigbrotr.toml"
    )]
    pub(crate) config: PathBuf,
    /// Print one JSON document on stdout
    #[arg(long, global = true)]
    pub(crate) json: bool,
    /// Print only the result; on stderr only errors
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    pub(crate) quiet: bool,
    /// More detail on stderr; -vv adds debug lines
    #[arg(short, long, global = true, action = ArgAction::Count)]
    pub(crate) verbose: u8,
    /// Color of the symbols on a terminal; NO_COLOR is respected
    #[arg(long, global = true, value_enum, default_value_t = Color::Auto)]
    pub(crate) color: Color,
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
    /// check
    #[command(subcommand)]
    Config(ConfigCmd),
    /// json
    #[command(subcommand)]
    Schema(SchemaCmd),
}

#[derive(Subcommand, Debug)]
pub(crate) enum ConfigCmd {
    /// Validate the file and print its effects (docs/spec/config.md#config-check)
    Check {
        /// The file to check; default: the one of -c
        file: Option<PathBuf>,
        /// Treat warnings as errors (exit 3)
        #[arg(long)]
        strict: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum SchemaCmd {
    /// Print the JSON Schema of the --json document of a command
    Json {
        /// The command words, as in `bigbrotr schema json config check`
        #[arg(required = true)]
        command: Vec<String>,
    },
}

/// How text for people looks here: a terminal gets aligned columns and symbols, a pipe tab-separated words.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Style {
    pub(crate) tty: bool,
    pub(crate) color: bool,
    pub(crate) quiet: bool,
}

impl Style {
    /// `✓` on a terminal, `ok` in a pipe.
    pub(crate) fn ok(&self) -> String {
        self.mark("✓", "ok", "32")
    }

    pub(crate) fn error(&self) -> String {
        self.mark("error:", "error:", "31")
    }

    pub(crate) fn warning(&self) -> String {
        self.mark("warning:", "warning:", "33")
    }

    /// The color goes on the symbol only, never on the sentence.
    fn mark(&self, symbol: &str, word: &str, color: &str) -> String {
        match (self.tty, self.color) {
            (true, true) => format!("\x1b[{color}m{symbol}\x1b[0m"),
            (true, false) => symbol.to_owned(),
            (false, _) => word.to_owned(),
        }
    }
}

/// The one output type: every byte that a command prints passes here.
pub(crate) struct Out {
    json: bool,
    style: Style,
    stderr_style: Style,
}

impl Out {
    pub(crate) fn new(global: &Global) -> Out {
        let colored = |tty: bool| match global.color {
            Color::Always => true,
            Color::Never => false,
            Color::Auto => tty && !no_color(),
        };
        let (out_tty, err_tty) = (
            std::io::stdout().is_terminal(),
            std::io::stderr().is_terminal(),
        );
        Out {
            json: global.json,
            style: Style {
                tty: out_tty,
                color: colored(out_tty),
                quiet: global.quiet,
            },
            stderr_style: Style {
                tty: err_tty,
                color: colored(err_tty),
                quiet: global.quiet,
            },
        }
    }

    /// The result of a command: its JSON document with `--json`, else its text, rendered from the same document.
    pub(crate) fn document<T: Serialize>(
        &self,
        doc: &T,
        text: impl FnOnce(&Style) -> String,
    ) -> u8 {
        if self.json {
            match serde_json::to_string(doc) {
                Ok(json) => self.stdout(&format!("{json}\n")),
                Err(e) => {
                    self.stderr(&format!(
                        "{} the document cannot be written as JSON: {e}\n",
                        self.stderr_style.error()
                    ));
                    1
                }
            }
        } else {
            self.stdout(&text(&self.style))
        }
    }

    /// Text that is the result as it is (a JSON Schema).
    pub(crate) fn raw(&self, text: &str) -> u8 {
        self.stdout(text)
    }

    /// A failed command: the text for people on stderr, with `--json` the problem document on stdout too. Returns
    /// `exit`, the code of docs/spec/cli.md#exit-codes.
    pub(crate) fn problem(&self, problem: &Problem, exit: u8) -> u8 {
        self.stderr(&render::problem(problem, &self.stderr_style));
        if self.json {
            let doc = problem.doc();
            if let Ok(json) = serde_json::to_string(&doc) {
                self.stdout(&format!("{json}\n"));
            }
        }
        exit
    }

    fn stdout(&self, text: &str) -> u8 {
        stdout(text)
    }

    fn stderr(&self, text: &str) {
        let _ = std::io::stderr().lock().write_all(text.as_bytes());
    }
}

fn stdout(text: &str) -> u8 {
    let mut out = std::io::stdout().lock();
    // A closed pipe (`| head`) is the reader's choice: nothing more to say.
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => 0,
        Err(_) => 1,
    }
}

/// A usage error under `--json`: clap wrote the text on stderr, so only the document goes out, before `Out` exists.
pub(crate) fn usage_doc(problem: &Problem) {
    if let Ok(json) = serde_json::to_string(&problem.doc()) {
        stdout(&format!("{json}\n"));
    }
}

/// A failed command, before it is a document.
#[derive(Debug)]
pub(crate) struct Problem {
    /// The stable name of the type: `/docs/problems#<name>`.
    pub(crate) name: &'static str,
    pub(crate) title: String,
    pub(crate) status: u16,
    pub(crate) detail: String,
    pub(crate) fix: Vec<String>,
}

impl Problem {
    fn doc(&self) -> ProblemDoc {
        ProblemDoc {
            format: ProblemFormat::V1,
            kind: format!("/docs/problems#{}", self.name),
            title: self.title.clone(),
            status: self.status,
            detail: self.detail.clone(),
            fix: self.fix.clone(),
        }
    }
}

/// NO_COLOR set and not empty (no-color.org).
fn no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

/// Logs on stderr: JSON lines off a terminal, compact text on one (docs/spec/code.md#logs).
pub(crate) fn logs(global: &Global) {
    let level = match (global.quiet, global.verbose) {
        (true, _) => tracing::Level::ERROR,
        (false, 0) => tracing::Level::WARN,
        (false, 1) => tracing::Level::INFO,
        (false, 2) => tracing::Level::DEBUG,
        (false, _) => tracing::Level::TRACE,
    };
    let builder = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(level);
    if std::io::stderr().is_terminal() {
        builder
            .compact()
            .with_ansi(match global.color {
                Color::Always => true,
                Color::Never => false,
                Color::Auto => !no_color(),
            })
            .init();
    } else {
        builder.json().init();
    }
}
