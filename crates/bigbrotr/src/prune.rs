//! `bigbrotr prune` from the binary (docs/spec/cli.md#prune): the facts of the file of `-c` that the refusals of
//! docs/spec/config.md#prune read go to the store with the form: `since` of `[collect]` resolved today, whether
//! `provenance = "all"`, and the level at which `[collect.kinds]` stores each kind of `--kinds`. On a terminal without
//! `--confirm` the plan of a dry run comes first, then the object of the form is asked (the month, the import number, the
//! kinds, the word `marked`, the npub or the id), and the end prints only the result; in a script `--confirm=<name>` is
//! the answer.

use std::io::IsTerminal;

use bigbrotr_store::Store;
use bigbrotr_store::ops::OpsCmd;
use bigbrotr_store::ops::prune::{Action, Args, History};

use crate::cli::{self, Failure, Global, Out};
use crate::config::{Config, Window};
use crate::login::User;
use crate::render;

pub(crate) fn command(mut args: Args, global: &Global, out: &Out) -> u8 {
    match crate::checked_file(
        global,
        out,
        "prune cannot tell what collect would store again",
    ) {
        Ok((config, derived)) => file_facts(&mut args, &config, derived.asks),
        Err(code) => return code,
    }
    let ((ch, pg), runtime) = match crate::engines_and_runtime(User::Admin, out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let ask = !args.dry_run && args.confirm.is_none() && std::io::stdin().is_terminal();
    let ran = runtime.block_on(async {
        let failed = |e| Failure::store(&e);
        let store = Store::connect(&ch, &pg).await.map_err(failed)?;
        let folder = crate::machine::disk_folder();
        let store = store.with_disk(folder.as_deref()).await.map_err(failed)?;
        if ask {
            let form = args.action().map_err(failed)?;
            let plan = Args {
                dry_run: true,
                confirm: None,
                since: args.since,
                ..args.clone()
            };
            let plan = OpsCmd::Prune(plan).run(&store).await.map_err(failed)?;
            let name = args.name();
            question(&form, &name, |action| {
                action.ask(out, |style| render::prune_plan(&plan, style))
            })?;
            args.confirm = Some(name);
        }
        OpsCmd::Prune(args).run(&store).await.map_err(failed)
    });
    match ran {
        Ok(report) => {
            let text = if ask {
                render::prune_result
            } else {
                render::ops
            };
            match out.document(&report, |style| text(&report, style)) {
                0 => report.exit_code(),
                failed => failed,
            }
        }
        Err(failure) => failure.print(out),
    }
}

/// The facts of the file that the store reads for its refusals, set on `args` for every form: what history `asks`
/// for, whether collect writes sightings, and the level of each kind of `--kinds` by the precedence of
/// docs/spec/config.md#kinds.
fn file_facts(args: &mut Args, config: &Config, asks: Window) {
    args.since = Some(history(asks));
    args.sightings = Some(config.provenance);
    args.stores = args.kinds.as_ref().map(|list| {
        list.kinds()
            .iter()
            .map(|k| config.kinds.level(*k))
            .collect()
    });
}

/// `Config::asks` as the store reads it: a day as its first second. A day before 1970 asks for every
/// month that a prune can drop, as second 0 does.
fn history(asks: Window) -> History {
    match asks {
        Window::All => History::All,
        Window::LiveOnly => History::LiveOnly,
        Window::From(day) => History::From(u64::try_from(day.days() * 86_400).unwrap_or(0)),
    }
}

/// `ask` with the question of a terminal: the object of `form`, whose name is `name`.
fn question<T>(form: &Action, name: &str, ask: impl FnOnce(&cli::Action<'_>) -> T) -> T {
    let object = form.object();
    let asks = match form {
        // The one name that is not in the command as a value.
        Action::Marked(_) => format!("the {object} {name}"),
        _ => format!("the {object}"),
    };
    ask(&cli::Action {
        title: "prune",
        effect: "deletes",
        command: &format!("bigbrotr prune {}", form.flags()),
        name,
        also: None,
        asks: &asks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::date::Date;

    // Property: `since` resolved today reaches the store as the first second of its day; "all" and "none" keep their
    // meaning, and a day before 1970 asks from second 0. Source of truth: docs/spec/config.md#time-window and
    // `date -u -d 2025-01-01 +%s` = 1735689600 of GNU coreutils.
    #[test]
    fn since_as_the_store_reads_it() {
        assert_eq!(history(Window::All), History::All);
        assert_eq!(history(Window::LiveOnly), History::LiveOnly);
        let day = Date::parse_day("2025-01-01").map(Window::From).unwrap();
        assert_eq!(history(day), History::From(1_735_689_600));
        let old = Date::parse_day("1969-12-31").map(Window::From).unwrap();
        assert_eq!(history(old), History::From(0));
    }

    #[derive(clap::Parser)]
    struct Prune {
        #[command(flatten)]
        args: Args,
    }

    // Property: the question names the object of the form and the answer it waits for is the name of the form: the
    // month of `--before` and of `--provenance`, the number of `--import`, the kinds of `--kinds` as typed, also beside
    // `--before`, the word `marked`, the npub of an author given in hex, the id of `--id`; a wrong name and the end of
    // the input are refused with the whole command of the form. Source of truth: docs/spec/cli.md#prune ("Type the
    // month to confirm: 2025-01", "Type the import number to confirm: 2", "Type the kinds to confirm: 4"; name: the
    // month, the import number, the kinds as typed, the npub or the id), #rules (a way forward is a whole command) and
    // the key pair of the NIP-19 text (hex 3bf0c63f… is npub180cvv07t…).
    #[test]
    fn the_question_names_the_object() {
        let hex = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
        let npub = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
        for (line, object, name) in [
            (vec!["--before", "2025-01"], "month", "2025-01"),
            (
                vec!["--provenance", "--before", "2025-01"],
                "month",
                "2025-01",
            ),
            (vec!["--import", "2"], "import number", "2"),
            (vec!["--kinds", "4", "--to", "lean"], "kinds", "4"),
            (
                vec!["--kinds", "1059,4,30000-30001", "--before", "2025-01"],
                "kinds",
                "1059,4,30000-30001",
            ),
            (vec!["--marked", "--to", "meta"], "word marked", "marked"),
            (vec!["--author", hex], "npub", npub),
            (vec!["--id", hex], "id", hex),
        ] {
            let mut args = <Prune as clap::Parser>::try_parse_from(
                std::iter::once("prune").chain(line.clone()),
            )
            .unwrap()
            .args;
            args.since = Some(History::LiveOnly);
            args.stores = args
                .kinds
                .as_ref()
                .map(|list| vec![bigbrotr_core::Level::Lean; list.kinds().len()]);
            let form = args.action().unwrap();
            question(&form, &args.name(), |action| {
                assert_eq!(action.asks, format!("the {object}"), "{line:?}");
                let given = action.confirm(Some(name));
                assert_eq!(given.ok(), Some(cli::Confirm::Given), "{line:?}");
                let problem = action.confirm(Some("no name")).unwrap_err().problem;
                // The command names an author by the npub, as the question does.
                let flags = line.join(" ").replace(hex, name);
                let command = [format!("bigbrotr prune {flags} --confirm={name}")];
                assert_eq!(problem.fix, command, "{line:?}");
                assert!(action.answered(Some(name)).is_ok(), "{line:?}");
                // The end of the input is no answer.
                let problem = action.answered(None).unwrap_err().problem;
                let title = format!("prune needs the {object} to go on");
                assert_eq!((problem.title, &problem.fix[..]), (title, &command[..]));
            });
        }
    }
}
