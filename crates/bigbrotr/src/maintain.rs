//! The role `maintain` (docs/spec/cli.md#maintain). At its start, before its first job, it finishes each prune or keep
//! action that stopped in the middle (docs/spec/data.md#prune-restart); its jobs are the work of #625.

use bigbrotr_core::doc::ProblemDoc;
use bigbrotr_store::ops::prune;
use bigbrotr_store::{Error, Store};

use crate::cli::Out;

pub(crate) fn role(out: &Out) -> u8 {
    let ((ch, pg), runtime) =
        match crate::engines(out).and_then(|urls| Ok((urls, crate::runtime(out)?))) {
            Ok(ready) => ready,
            Err(code) => return code,
        };
    let started = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        start(&store).await
    });
    match started {
        Ok(()) => out.problem(
            &ProblemDoc::new(
                "unbuilt",
                "bigbrotr maintain runs only its start in this build".into(),
                501,
                "it finished every prune that had stopped in the middle; its jobs are not in this build yet".into(),
                vec!["bigbrotr --version".into()],
            ),
            1,
        ),
        Err(e) => out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    }
}

/// The work before the first job: each `running` action of `prune_log` runs its next steps to `done`. An action that
/// still runs in another process is that process's to end, so maintain goes on.
pub(crate) async fn start(store: &Store) -> Result<(), Error> {
    match prune::finish_running(store).await {
        Ok(_) => Ok(()),
        Err(Error::PruneRunning { .. }) => {
            tracing::info!("a prune runs in another process: maintain leaves it to that process");
            Ok(())
        }
        Err(e) => Err(e),
    }
}
