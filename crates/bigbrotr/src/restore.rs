//! `bigbrotr restore` on a terminal without `--confirm` (docs/spec/cli.md#backup): the plan of a dry run, then the
//! backup id is asked, and the end prints only the result. The restore makes every check of the plan again, so a row
//! written between the question and the answer refuses it. In a script `--confirm=<id>` is the answer, which the store
//! checks.

use std::io::IsTerminal;

use bigbrotr_core::shell_word;
use bigbrotr_store::ops::restore::{self, Args};
use bigbrotr_store::ops::{OpsCmd, OpsReport};
use bigbrotr_store::{Store, StoreCmd};

use crate::cli::{Action, Failure, Global, Out};
use crate::login::User;
use crate::render;

pub(crate) fn command(args: Box<Args>, global: &Global, out: &Out) -> u8 {
    if args.dry_run || args.confirm.is_some() || !std::io::stdin().is_terminal() {
        return crate::store(StoreCmd::Ops(OpsCmd::Restore(args)), global, out);
    }
    match crate::with_store(User::Admin, out, async |store| {
        asked(args, &store, out).await
    }) {
        Ok(report) => match out.document(&report, |style| render::ops(&report, style)) {
            0 => report.exit_code(),
            failed => failed,
        },
        Err(code) => code,
    }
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
