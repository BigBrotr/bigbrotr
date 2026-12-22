//! A failed command: its class, which `main` maps to the exit code, and its `bigbrotr.problem/1` document
//! (docs/spec/cli.md#exit-codes, docs/spec/code.md#errors).

use std::io::IsTerminal;

use bigbrotr_core::doc::{ProblemDoc, ProblemType, Sought};
use bigbrotr_core::url::{RelayUrl, canonical};

/// The class of a failure. `main::exit_code` is the one mapping to a code.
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
        kind: ProblemType,
        title: String,
        detail: String,
        fix: Vec<String>,
    ) -> Failure {
        Failure {
            class,
            problem: Box::new(ProblemDoc::new(kind, title, detail, fix)),
        }
    }

    pub(crate) fn usage(title: String, detail: String, fix: Vec<String>) -> Failure {
        Failure::new(Class::Usage, ProblemType::Usage, title, detail, fix)
    }

    /// A file of `-c` that the command cannot run with: a retry without a change of the file fails again.
    pub(crate) fn config(title: String, detail: String, fix: Vec<String>) -> Failure {
        Failure::new(Class::Usage, ProblemType::Config, title, detail, fix)
    }

    /// A fault of this process or its host (a runtime, a resolver, a port): no fix but the logs.
    pub(crate) fn internal(title: String, detail: String) -> Failure {
        Failure::new(
            Class::Runtime,
            ProblemType::Internal,
            title,
            detail,
            Vec::new(),
        )
    }

    /// Something that the command needs does not answer or is not there yet, so a retry later can succeed: `kind` is
    /// `StoreUnavailable`, `NoStatus` or another type of status 503.
    pub(crate) fn unavailable(
        kind: ProblemType,
        title: String,
        detail: String,
        fix: Vec<String>,
    ) -> Failure {
        Failure::new(Class::Runtime, kind, title, detail, fix)
    }

    /// Prints the problem and gives the exit code of its class.
    pub(crate) fn print(self, out: &crate::cli::Out) -> u8 {
        out.problem(&self.problem, crate::exit_code(self.class))
    }

    /// A command whose arguments this build reads but whose work is not in it yet: nothing done.
    pub(crate) fn unbuilt(command: &str) -> Failure {
        Failure::new(
            Class::Runtime,
            ProblemType::Unbuilt,
            format!("bigbrotr {command} is not in this build"),
            format!(
                "this build reads the arguments of {command} but does not run it yet; nothing was done"
            ),
            vec!["bigbrotr --version".into()],
        )
    }

    /// An error of the store: its problem and the class of its exit code (`main::store_exit`).
    pub(crate) fn store(e: &bigbrotr_store::Error) -> Failure {
        let class = match crate::store_exit(e) {
            2 => Class::Usage,
            3 => Class::Check,
            4 => Class::NotFound,
            _ => Class::Runtime,
        };
        Failure {
            class,
            problem: Box::new(crate::store_problem(e)),
        }
    }

    /// The object is not there and the index is complete (docs/spec/api.md#errors, `not-found`).
    pub(crate) fn not_found(
        what: Sought,
        title: String,
        detail: String,
        fix: Vec<String>,
    ) -> Failure {
        Failure {
            class: Class::NotFound,
            problem: Box::new(ProblemDoc::not_found(what, title, detail, fix)),
        }
    }

    /// A lookup table is being rebuilt, so "not found" cannot be said: a retry later can answer
    /// (docs/spec/api.md#errors, `index-incomplete`; docs/spec/cli.md#exit-codes).
    pub(crate) fn index_incomplete(detail: String, fix: Vec<String>) -> Failure {
        Failure::new(
            Class::Runtime,
            ProblemType::IndexIncomplete,
            "cannot answer now: the id index is being rebuilt".into(),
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
            ProblemType::RelayUrl,
            "the relay URL is not valid".into(),
            format!("URL rules v1: {e}"),
            vec!["write the URL as ws://host or wss://host of a public host".into()],
        )
    })
}

/// What the confirmation of an action allows (docs/spec/cli.md#rules).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Confirm {
    /// `--confirm=<name>` named the object: go on.
    Given,
    /// No flag, on a terminal: the caller asks for the name, and checks the answer with `confirm` again.
    Ask,
}

/// The confirmation of an action that deletes data, changes what is collected or changes the identity
/// (docs/spec/cli.md#rules): `--confirm=<name>` must name the object. Without it, outside a terminal, the command
/// stops and names the flag; on a terminal it is `Ask`, never a consent.
pub(crate) fn confirm(
    command: &str,
    effect: &str,
    name: &str,
    given: Option<&str>,
) -> Result<Confirm, Failure> {
    confirm_on(command, effect, name, given, std::io::stdin().is_terminal())
}

/// `confirm` with stdin a terminal or not.
fn confirm_on(
    command: &str,
    effect: &str,
    name: &str,
    given: Option<&str>,
    terminal: bool,
) -> Result<Confirm, Failure> {
    match given {
        Some(given) if given == name => Ok(Confirm::Given),
        Some(_) => Err(Failure::usage(
            format!("the confirmation of {command} does not name the object"),
            format!("{command} {effect}; nothing was changed"),
            vec![format!("--confirm={name}")],
        )),
        None if terminal => Ok(Confirm::Ask),
        None => Err(Failure::usage(
            format!("{command} {effect} and needs a confirmation"),
            format!("not on a terminal, so add: --confirm={name}"),
            vec![format!("--confirm={name}")],
        )),
    }
}

/// The confirmation of `command` on `name`: `Given` goes on; `Ask` prints `question` on stderr and reads the name
/// typed after `prompt`. An answer that is not the name, or the end of the input, refuses: nothing is changed.
pub(crate) fn confirmed(
    out: &crate::cli::Out,
    (command, effect): (&str, &str),
    name: &str,
    given: Option<&str>,
    question: impl FnOnce(&crate::cli::Style) -> String,
    prompt: &str,
) -> Result<(), Failure> {
    if confirm(command, effect, name, given)? == Confirm::Given {
        return Ok(());
    }
    match out.ask(question, prompt) {
        Some(answer) => confirm_on(command, effect, name, Some(&answer), true).map(|_| ()),
        None => Err(Failure::usage(
            format!("{command} needs the name to go on"),
            "the input ended before an answer; nothing was changed".into(),
            vec![format!("--confirm={name}")],
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a name given and equal goes on; a name given and different refuses on a terminal too; no name asks on
    // a terminal and refuses elsewhere, naming the flag: no path gives consent without the name. Source of truth:
    // docs/spec/cli.md#rules ("asks for the object name on a terminal and `--confirm=<name>` in a script") and the
    // finding on #656 (an `Ok` for both "given" and "not asked yet" lets a handler act without asking).
    #[test]
    fn confirm_never_consents_without_the_name() {
        let c = |given, terminal| {
            confirm_on(
                "relay block",
                "changes what is collected",
                "h.example",
                given,
                terminal,
            )
        };
        for terminal in [false, true] {
            assert_eq!(c(Some("h.example"), terminal).ok(), Some(Confirm::Given));
            let wrong = c(Some("other.example"), terminal).unwrap_err();
            assert_eq!(wrong.class, Class::Usage);
            assert_eq!(wrong.problem.fix, ["--confirm=h.example"]);
        }
        assert_eq!(c(None, true).ok(), Some(Confirm::Ask));
        let script = c(None, false).unwrap_err();
        assert_eq!(script.class, Class::Usage);
        assert!(
            script.problem.detail.contains("--confirm=h.example"),
            "{:?}",
            script.problem
        );
    }
}
