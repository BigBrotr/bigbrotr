//! `bigbrotr restore` on a terminal without `--confirm` (docs/spec/cli.md#backup): the plan of a dry run, then the
//! backup id is asked, and the end prints only the result. The restore makes every check of the plan again, so a row
//! written between the question and the answer refuses it. In a script `--confirm=<id>` is the answer, which the store
//! checks. After a restore into a folder of `init --restore` the file of the backup is `bigbrotr.toml`.

use std::io::IsTerminal;
use std::path::Path;

use bigbrotr_core::shell_word;
use bigbrotr_store::ops::restore::{self, Args};
use bigbrotr_store::ops::{OpsCmd, OpsReport};
use bigbrotr_store::{Store, StoreCmd};

use crate::cli::{Action, Failure, Global, Out};
use crate::init::files::PLACEHOLDER;
use crate::login::User;
use crate::render;

pub(crate) fn command(args: Box<Args>, global: &Global, out: &Out) -> u8 {
    if args.dry_run {
        return crate::store(StoreCmd::Ops(OpsCmd::Restore(args)), global, out);
    }
    let asks = args.confirm.is_none() && std::io::stdin().is_terminal();
    let restored = crate::with_store(User::Admin, out, async |store| match asks {
        true => asked(args, &store, out).await,
        false => OpsCmd::Restore(args)
            .run_with(&store, &mut |plan| {
                out.step(|style| render::plan::begin(plan, style));
            })
            .await
            .map_err(|e| Failure::store(&e)),
    });
    let mut report = match restored {
        Ok(report) => report,
        Err(code) => return code,
    };
    let placed = match &mut report {
        OpsReport::Restore(doc) => placed(&mut doc.config),
        _ => Ok(()),
    };
    let printed = out.document(&report, |style| render::ops(&report, style));
    let code = match printed {
        0 => report.exit_code(),
        failed => failed,
    };
    match placed {
        Ok(()) => code,
        // The code of the restore says more: some of its events are bad.
        Err(failure) => match (code, failure.print(out)) {
            (0, failed) => failed,
            _ => code,
        },
    }
}

/// In a folder of `init --restore` the file of the backup, `restored`, takes the place of the placeholder, and
/// `config env` follows it. In every other folder the operator compares the two files first.
fn placed(restored: &mut Option<String>) -> Result<(), Failure> {
    let here = Path::new(FILE);
    let Some(from) = restored.as_deref().filter(|_| is_placeholder(here)) else {
        return Ok(());
    };
    std::fs::rename(from, here).map_err(|e| {
        Failure::config(
            format!("{from} cannot take the place of {FILE}"),
            e.to_string(),
            vec![format!("mv {} {FILE}", shell_word(from))],
        )
    })?;
    *restored = Some(FILE.to_owned());
    crate::deploy::write(here).map(|_| ())
}

const FILE: &str = "bigbrotr.toml";

fn is_placeholder(file: &Path) -> bool {
    std::fs::read_to_string(file).is_ok_and(|text| text.lines().next() == Some(PLACEHOLDER))
}

/// The restore of `args` once its plan is confirmed. A refusal of the plan comes before the question.
async fn asked(mut args: Box<Args>, store: &Store, out: &Out) -> Result<OpsReport, Failure> {
    let failed = |e| Failure::store(&e);
    let from = args.from.as_deref();
    let target = restore::target(&args.facts, from).map_err(failed)?;
    let plan = restore::plan(store, &target, &args.id, from)
        .await
        .map_err(failed)?;
    let from = args
        .from
        .as_ref()
        .map_or_else(String::new, |url| format!(" --from {}", shell_word(url)));
    let action = Action {
        title: "restore",
        effect: "writes a backup into empty engines",
        command: &format!("bigbrotr restore {}{from}", args.id),
        name: &plan.id,
        also: None,
        asks: "the backup id",
    };
    action.ask(out, |style| render::plan::restore(&plan, style))?;
    args.confirm = Some(plan.id);
    // The plan stands above the question already.
    OpsCmd::Restore(args)
        .run_with(store, &mut |_| {})
        .await
        .map_err(failed)
}
