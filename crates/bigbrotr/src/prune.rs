//! `bigbrotr prune --before M` from the binary (docs/spec/cli.md#prune): `since` of `[collect]` in the file of `-c`,
//! resolved today, goes to the store, which refuses while history would fetch the months again
//! (docs/spec/config.md#prune). On a terminal without `--confirm` the plan of a dry run comes first, then the month is
//! asked; in a script `--confirm=<month>` is the answer.

use std::io::IsTerminal;

use bigbrotr_store::Store;
use bigbrotr_store::ops::OpsCmd;
use bigbrotr_store::ops::prune::{Args, History};

use crate::cli::{Failure, Global, Out};
use crate::config::Window;
use crate::render;

pub(crate) fn command(mut args: Args, global: &Global, out: &Out) -> u8 {
    match crate::derived(global, out, "prune cannot tell what history asks for") {
        Ok(derived) => args.since = Some(history(derived.since)),
        Err(code) => return code,
    }
    let ((ch, pg), runtime) =
        match crate::engines(out).and_then(|urls| Ok((urls, crate::runtime(out)?))) {
            Ok(ready) => ready,
            Err(code) => return code,
        };
    let ask = !args.dry_run && args.confirm.is_none() && std::io::stdin().is_terminal();
    let ran = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        if ask {
            let plan = Args {
                dry_run: true,
                confirm: None,
                since: args.since,
                ..args
            };
            let plan = OpsCmd::Prune(plan).run(&store).await?;
            let month = args.before.to_string();
            let answer = out.ask(
                |style| render::ops(&plan, style),
                "Type the month to confirm: ",
            );
            match answer {
                Some(answer) => args.confirm = Some(answer),
                None => return Ok(Err(no_answer(&month))),
            }
        }
        OpsCmd::Prune(args).run(&store).await.map(Ok)
    });
    match ran {
        Ok(Ok(report)) => match out.document(&report, |style| render::ops(&report, style)) {
            0 => report.exit_code(),
            failed => failed,
        },
        Ok(Err(failure)) => crate::ended(Err(failure), out),
        Err(e) => out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    }
}

/// What `since` asks history for, as the store reads it: a day as its first second. A day before 1970 asks for every
/// month that a prune can drop, as second 0 does.
fn history(since: Window) -> History {
    match since {
        Window::All => History::All,
        Window::LiveOnly => History::LiveOnly,
        Window::From(day) => History::From(u64::try_from(day.days() * 86_400).unwrap_or(0)),
    }
}

/// The input of the terminal ended before an answer: nothing was changed.
fn no_answer(month: &str) -> Failure {
    Failure::usage(
        "prune needs the month to go on".into(),
        "the input ended before an answer; nothing was changed".into(),
        vec![format!("--confirm={month}")],
    )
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
}
