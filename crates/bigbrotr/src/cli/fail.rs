//! A failed command: its class, which `main` maps to the exit code, and its `bigbrotr.problem/1` document
//! (docs/spec/cli.md#exit-codes, docs/spec/code.md#errors).

use std::io::IsTerminal;

use bigbrotr_core::doc::ProblemDoc;
use bigbrotr_core::url::{RelayUrl, canonical};

/// The class of a failure. `main::exit_code` is the one mapping to a code.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "Check: relay add (#636) and upgrade (#638) build it"
    )
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    /// A retry later can succeed: an engine that does not answer, an id index being rebuilt.
    Runtime,
    /// A retry without a change fails again.
    Usage,
    /// The check completed and found a problem.
    Check,
    /// The object does not exist, and the index that says so is complete.
    NotFound,
}

/// A failed command: the problem it prints and its class.
#[derive(Debug)]
pub(crate) struct Failure {
    pub(crate) class: Class,
    // Boxed: a `Result` with this error stays small on the happy path.
    pub(crate) problem: Box<ProblemDoc>,
}

impl Failure {
    pub(crate) fn new(
        class: Class,
        name: &'static str,
        title: String,
        status: u16,
        detail: String,
        fix: Vec<String>,
    ) -> Failure {
        Failure {
            class,
            problem: Box::new(ProblemDoc::new(name, title, status, detail, fix)),
        }
    }

    pub(crate) fn usage(title: String, detail: String, fix: Vec<String>) -> Failure {
        Failure::new(Class::Usage, "usage", title, 400, detail, fix)
    }

    /// A file of `-c` that the command cannot run with: a retry without a change of the file fails again.
    pub(crate) fn config(title: String, detail: String, fix: Vec<String>) -> Failure {
        Failure::new(Class::Usage, "config", title, 400, detail, fix)
    }

    /// A fault of this process or its host (a runtime, a resolver, a port): no fix but the logs.
    pub(crate) fn internal(title: String, detail: String) -> Failure {
        Failure::new(Class::Runtime, "internal", title, 500, detail, Vec::new())
    }

    /// Something that the command needs does not answer or is not there yet, so a retry later can succeed: `name` is
    /// the type of docs/spec/api.md#errors (`store-unavailable`, `no-status`, ...).
    pub(crate) fn unavailable(
        name: &'static str,
        title: String,
        detail: String,
        fix: Vec<String>,
    ) -> Failure {
        Failure::new(Class::Runtime, name, title, 503, detail, fix)
    }

    /// Prints the problem and gives the exit code of its class.
    pub(crate) fn print(self, out: &crate::cli::Out) -> u8 {
        out.problem(&self.problem, crate::exit_code(self.class))
    }

    /// A command whose arguments this build reads but whose work is not in it yet: nothing done.
    pub(crate) fn unbuilt(command: &str) -> Failure {
        Failure::new(
            Class::Runtime,
            "unbuilt",
            format!("bigbrotr {command} is not in this build"),
            501,
            format!(
                "this build reads the arguments of {command} but does not run it yet; nothing was done"
            ),
            vec!["bigbrotr --version".into()],
        )
    }

    /// The object is not there and the index is complete (docs/spec/api.md#errors, `not-found`).
    pub(crate) fn not_found(title: String, detail: String, fix: Vec<String>) -> Failure {
        Failure::new(Class::NotFound, "not-found", title, 404, detail, fix)
    }

    /// A lookup table is being rebuilt, so "not found" cannot be said: a retry later can answer
    /// (docs/spec/api.md#errors, `index-incomplete`; docs/spec/cli.md#exit-codes).
    #[cfg_attr(not(test), expect(dead_code, reason = "event (#636) calls it"))]
    pub(crate) fn index_incomplete(detail: String, fix: Vec<String>) -> Failure {
        Failure::new(
            Class::Runtime,
            "index-incomplete",
            "cannot answer now: the id index is being rebuilt".into(),
            503,
            detail,
            fix,
        )
    }
}

/// A relay URL under URL rules v1, or a usage failure that names the rule, never the input.
pub(crate) fn relay_url(input: &str) -> Result<RelayUrl, Failure> {
    canonical(input).map_err(|e| {
        Failure::new(
            Class::Usage,
            "relay-url",
            "the relay URL is not valid".into(),
            400,
            format!("URL rules v1: {e}"),
            vec!["write the URL as ws://host or wss://host of a public host".into()],
        )
    })
}

/// The confirmation of an action that deletes data, changes what is collected or changes the identity
/// (docs/spec/cli.md#rules): `--confirm=<name>` must name the object. Without it, outside a terminal, the command
/// stops and names the flag; on a terminal `Ok` lets the caller ask for the name.
pub(crate) fn confirm(
    command: &str,
    effect: &str,
    name: &str,
    given: Option<&str>,
) -> Result<(), Failure> {
    match given {
        Some(given) if given == name => Ok(()),
        Some(_) => Err(Failure::usage(
            format!("the confirmation of {command} does not name the object"),
            format!("{command} {effect}; nothing was changed"),
            vec![format!("--confirm={name}")],
        )),
        None if std::io::stdin().is_terminal() => Ok(()),
        None => Err(Failure::usage(
            format!("{command} {effect} and needs a confirmation"),
            format!("not on a terminal, so add: --confirm={name}"),
            vec![format!("--confirm={name}")],
        )),
    }
}
