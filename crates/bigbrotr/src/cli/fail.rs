//! A failed command: its class, which `main` maps to the exit code, and its `bigbrotr.problem/1` document
//! (docs/spec/cli.md#exit-codes, docs/spec/code.md#errors).

use std::io::IsTerminal;
use std::path::Path;

use bigbrotr_core::doc::{ProblemDoc, ProblemType, Sought, quoted};
use bigbrotr_core::nip19::{Input, decode};
use bigbrotr_core::shell_word;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_query::ReadError;

use crate::render::inert::inert_line;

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
    /// Ctrl-C.
    Interrupted,
}

impl Class {
    /// The class of the exit code that a crate under the binary gives its error.
    fn of(exit: u8) -> Class {
        match exit {
            2 => Class::Usage,
            3 => Class::Check,
            4 => Class::NotFound,
            130 => Class::Interrupted,
            _ => Class::Runtime,
        }
    }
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

    /// An error of the store: its problem and the class of its exit code.
    pub(crate) fn store(e: &bigbrotr_store::Error) -> Failure {
        Failure::exit(e.problem(), e.exit_code())
    }

    /// An error of the query core.
    pub(crate) fn read(e: &ReadError) -> Failure {
        match e {
            ReadError::Store(e) if !e.is_busy() => Failure::store(e),
            ReadError::NoRelay { url } => Failure::no_relay(url),
            ReadError::RelayWaits { url } => {
                let said = e.problem();
                let fix = vec![format!("bigbrotr relay check {}", shell_word(url.as_str()))];
                Failure::not_found(Sought::Relay, said.title, said.detail, fix)
            }
            e => Failure::exit(e.problem(), e.exit_code()),
        }
    }

    /// With the command that finds what a refused field wants: a pubkey by a name, a kind by its words, an event by the words
    /// that stand in the place of a filter (the field with no name). `given`: the fields as they were typed.
    pub(crate) fn finds<'a>(mut self, given: impl Iterator<Item = (&'a str, &'a str)>) -> Failure {
        let refused = &self.problem.errors;
        let is_refused = |name: &str| refused.iter().any(|error| error.field == name);
        let pubkeys = given.filter(|(name, _)| ["author", "key", ""].contains(name));
        let pubkeys = pubkeys.filter(|(name, _)| is_refused(name));
        let mut pubkeys = pubkeys.flat_map(|(_, value)| value.split(','));
        // a secret key is repeated nowhere
        let name = pubkeys.find(|text| {
            quoted(text).is_some() && !matches!(decode(text), Ok(Input::Author(_) | Input::Hex(_)))
        });
        let pubkey = name.map(|name| format!("bigbrotr search {}", shell_word(name)));
        let kind = is_refused("kind").then(|| "bigbrotr kinds".to_owned());
        self.problem.fix.extend(pubkey.into_iter().chain(kind));
        self
    }

    /// What the place `word` answers instead, in the words of a terminal.
    pub(crate) fn place(mut problem: ProblemDoc, word: &str) -> Failure {
        let exit = match problem.status {
            400 => 2,
            404 => 4,
            _ => 1,
        };
        // the ways on of a request
        problem
            .fix
            .retain(|fix| !fix.contains("/v1") && !fix.contains("Retry-After"));
        if exit == 2 && problem.errors.is_empty() {
            problem.fix.push(format!("bigbrotr {word} --help"));
        }
        if exit == 4 && word == "relay" {
            problem.fix.push("bigbrotr relays".to_owned());
        }
        Failure::exit(problem, exit)
    }

    /// An error whose crate gives its problem and its exit code.
    pub(crate) fn exit(problem: ProblemDoc, exit: u8) -> Failure {
        Failure {
            class: Class::of(exit),
            problem: Box::new(problem),
        }
    }

    /// The registry does not hold `url`.
    pub(crate) fn no_relay(url: &RelayUrl) -> Failure {
        Failure::not_found(
            Sought::Relay,
            "not found: no relay with this URL in the registry".into(),
            format!("{} is no relay of the registry", inert_line(url.as_str())),
            vec![format!("bigbrotr relay add {}", shell_word(url.as_str()))],
        )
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
}

/// What an import and an export say while they wait.
pub(crate) const LIVE_COMES_FIRST: &str =
    "waits: collecting or the merges of ClickHouse are late, and come first";

/// The way forward for what is on the host and not in the install folder: a file, which a command also reads as `-`, and
/// a folder.
pub(crate) const COPY_OR_GIVE: &str = "copy the file into it, or give it on standard input (-)";
pub(crate) const COPY_FOLDER: &str = "copy the folder into it";

/// Why `path` is not found when it is on the host: the `cli` service sees the install folder alone
/// (docs/spec/cli.md#rules). `None` for a path that is there, and outside the service, where every path is in sight.
pub(crate) fn out_of_sight(in_service: bool, path: &Path, forward: &str) -> Option<String> {
    (in_service && !path.exists()).then(|| {
        format!("this command runs in a container that sees only the install folder: {forward}")
    })
}

/// A text that the URL rules refuse: `why` names the rule, never the input.
pub(super) fn bad_url(why: &str, fix: &str) -> Failure {
    Failure::new(
        Class::Usage,
        ProblemType::RelayUrl,
        "the relay URL is not valid".into(),
        format!("URL rules v1: {why}"),
        vec![fix.into()],
    )
}

/// An action that deletes data, changes what is collected or changes the identity: it goes on only with the name of its
/// object (docs/spec/cli.md#rules).
pub(crate) struct Action<'a> {
    /// The command in a sentence: `relay block`.
    pub(crate) title: &'a str,
    /// What it does, after its title: `changes what is collected`.
    pub(crate) effect: &'a str,
    /// The whole command without its confirmation: `bigbrotr relay block wss://nos.lol`.
    pub(crate) command: &'a str,
    /// The name of the object.
    pub(crate) name: &'a str,
    /// A second name that the object has: the URL of a relay beside its host.
    pub(crate) also: Option<&'a str>,
    /// What a person types: `the host`.
    pub(crate) asks: &'a str,
}

/// What the confirmation of an action allows (docs/spec/cli.md#rules).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Confirm {
    /// `--confirm=<name>` named the object: go on.
    Given,
    /// No flag, on a terminal: the caller asks for the name, and checks the answer with `confirm` again.
    Ask,
}

impl Action<'_> {
    /// The confirmation `given`: it must name the object. Without it, outside a terminal, the command stops and prints
    /// the whole command that goes on; on a terminal it is `Ask`, never a consent.
    pub(crate) fn confirm(&self, given: Option<&str>) -> Result<Confirm, Failure> {
        self.confirm_on(given, std::io::stdin().is_terminal())
    }

    /// `confirm` with stdin a terminal or not.
    fn confirm_on(&self, given: Option<&str>, terminal: bool) -> Result<Confirm, Failure> {
        let Action { title, effect, .. } = self;
        match given {
            Some(given) if given == self.name || self.also == Some(given) => Ok(Confirm::Given),
            Some(_) => Err(self.refused(
                format!("the confirmation of {title} does not name the object"),
                format!("{title} {effect}; nothing was changed"),
            )),
            None if terminal => Ok(Confirm::Ask),
            None => Err(self.refused(
                format!("{title} {effect} and needs a confirmation"),
                "nothing was changed; not on a terminal, so run:".into(),
            )),
        }
    }

    /// Prints `question` on stderr and reads the name typed after `Type the host to confirm: `. An answer that is not a
    /// name of the object, or the end of the input, refuses: nothing is changed. No text repeats the answer.
    pub(crate) fn ask(
        &self,
        out: &crate::cli::Out,
        question: impl FnOnce(&crate::cli::Style) -> String,
    ) -> Result<(), Failure> {
        let answer = out.ask(question, &format!("Type {} to confirm: ", self.asks));
        self.answered(answer.as_deref())
    }

    /// What the typed `answer` allows; `None` is the end of the input.
    pub(crate) fn answered(&self, answer: Option<&str>) -> Result<(), Failure> {
        match answer {
            Some(answer) => self.confirm_on(Some(answer), true).map(|_| ()),
            None => Err(self.refused(
                format!("{} needs {} to go on", self.title, self.asks),
                "the input ended before an answer; nothing was changed".into(),
            )),
        }
    }

    /// The way forward is the whole command, so that a person can copy it (docs/spec/cli.md#rules).
    fn refused(&self, title: String, detail: String) -> Failure {
        let command = format!(
            "{} --confirm={}",
            self.command,
            bigbrotr_core::shell_word(self.name)
        );
        Failure::usage(title, detail, vec![command])
    }
}

#[cfg(test)]
mod texts {
    use super::*;

    // Property: a path that is not found in the `cli` service gets the line that says why, with standard input as a way
    // where a command reads it; a path that is there and a run outside the service get none. Source of truth:
    // docs/spec/cli.md#rules. (In the service itself: `deploy::cli`.)
    #[test]
    fn path_outside_the_install_folder() {
        let line = "this command runs in a container that sees only the install folder: copy the folder into it";
        let gone = Path::new("/nonexistent");
        let said = |in_service, path, forward| out_of_sight(in_service, path, forward);
        assert_eq!(said(true, gone, COPY_FOLDER).as_deref(), Some(line));
        let or = said(true, gone, COPY_OR_GIVE).unwrap_or_default();
        assert!(or.ends_with("or give it on standard input (-)"), "{or}");
        assert_eq!(said(true, Path::new("/"), COPY_FOLDER), None);
        assert_eq!(said(false, gone, COPY_FOLDER), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a name given and equal goes on, the host or the URL; a name given and different refuses on a terminal
    // too; no name asks on a terminal and refuses elsewhere; each refusal gives the whole command: no path gives
    // consent without the name. Source of truth: docs/spec/cli.md#rules ("asks for the object name on a terminal and
    // `--confirm=<name>` in a script", "a way forward is a whole command") and #relay ("`--confirm` takes the host or
    // the canonical URL of the relay").
    #[test]
    fn confirm_never_consents_without_the_name() {
        let action = Action {
            title: "relay block",
            effect: "changes what is collected",
            command: "bigbrotr relay block wss://h.example",
            name: "h.example",
            also: Some("wss://h.example"),
            asks: "the host",
        };
        let whole = ["bigbrotr relay block wss://h.example --confirm=h.example"];
        for terminal in [false, true] {
            for name in ["h.example", "wss://h.example"] {
                let given = action.confirm_on(Some(name), terminal);
                assert_eq!(given.ok(), Some(Confirm::Given));
            }
            for other in ["other.example", "", "h.example ", "ws://h.example"] {
                let wrong = action.confirm_on(Some(other), terminal).unwrap_err();
                assert_eq!(wrong.class, Class::Usage);
                assert_eq!(wrong.problem.fix, whole);
            }
        }
        assert_eq!(action.confirm_on(None, true).ok(), Some(Confirm::Ask));
        let script = action.confirm_on(None, false).unwrap_err();
        assert_eq!(script.class, Class::Usage);
        assert_eq!(script.problem.fix, whole);
    }
}
