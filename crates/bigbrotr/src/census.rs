//! The census role, `census status` and `health census` (docs/spec/census.md#life-cycle, docs/spec/cli.md#census):
//! the engines of the environment, the census lock, the metrics port of the role and the exit codes. The loop is
//! `bigbrotr_census::cycle`; the document and the readiness rule are `bigbrotr_census::status`.

use bigbrotr_census::{CensusCmd, cycle, status};
use bigbrotr_store::chain::Wall;
use bigbrotr_store::{Error, Store};

use crate::cli::{Failure, Out, Role};
use crate::collect::{Signals, Stopped};
use crate::date::now_ms;

/// `bigbrotr census` or `bigbrotr census status`.
pub(crate) fn command(cmd: &CensusCmd, out: &Out) -> u8 {
    if cmd.is_role() {
        role(out)
    } else {
        status_command(out)
    }
}

/// `bigbrotr census`: exit 0 after SIGTERM once the last closed round is committed, 130 after SIGINT; 1 when another
/// census holds the database (one line on stderr), when the lock is lost while it runs, or when an engine does not
/// answer. The lock is taken before the metrics port is bound: a second census binds nothing and prints nothing else.
fn role(out: &Out) -> u8 {
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let started = runtime.block_on(async {
        let store = Store::connect(&ch, &pg).await?;
        let held = cycle::start(&store).await?;
        Ok::<_, Error>((store, held))
    });
    let (store, held) = match started {
        Ok(started) => started,
        Err(e @ Error::CensusLocked) => {
            out.line(&format!("error: {e}"));
            return e.exit_code();
        }
        Err(e) => return out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    };
    crate::metrics::serving(Role::Census, out, |handles| {
        runtime.block_on(async {
            let mut signals = match Signals::new() {
                Ok(s) => s,
                Err(e) => {
                    return Failure::internal(
                        "a signal handler does not start".into(),
                        e.to_string(),
                    )
                    .print(out);
                }
            };
            tracing::info!(round = held.first(), "census starts");
            let mut how = None;
            let stop = async { how = Some(signals.next().await) };
            let ended = cycle::run(&store, held, &Wall, &handles.census, stop).await;
            match (ended, how) {
                (Ok(()), Some(Stopped::Interrupt)) => 130,
                (Ok(()), _) => {
                    tracing::info!("census stopped: the last closed round is committed");
                    0
                }
                (Err(e), _) => ended_with(&e, out),
            }
        })
    })
}

/// The exit of a census run that ended by itself.
fn ended_with(e: &bigbrotr_census::Error, out: &Out) -> u8 {
    use bigbrotr_census::Error as E;
    match e {
        E::Store(e) => out.problem(&crate::store_problem(e), crate::store_exit(e)),
        E::LockLost => Failure::unavailable(
            "census-lock-lost",
            "the census lost its lock".into(),
            e.to_string(),
            vec!["docker compose ps census".into()],
        )
        .print(out),
        E::ChainEnded => {
            Failure::internal("the census chain ended".into(), e.to_string()).print(out)
        }
    }
}

/// `bigbrotr census status`: the document `bigbrotr.census.status/1`, or its text.
fn status_command(out: &Out) -> u8 {
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    let read = runtime.block_on(async { Store::connect(&ch, &pg).await?.census_status().await });
    match read {
        Ok(s) => {
            let doc = status::document(&s, &status::Addresses::default(), now_ms());
            out.document(&doc, |style| crate::render::census::status(&doc, style))
        }
        Err(e) => out.problem(&crate::store_problem(&e), crate::store_exit(&e)),
    }
}

/// `bigbrotr health census`: exit 0 when ready, else 1 with one line on stderr. One try: Compose runs it again.
pub(crate) fn health(out: &Out) -> u8 {
    let ((ch, pg), runtime) = match crate::engines_and_runtime(out) {
        Ok(ready) => ready,
        Err(code) => return code,
    };
    match runtime.block_on(readiness(&ch, &pg)) {
        Ok(()) => 0,
        Err(line) => {
            out.line(&line);
            1
        }
    }
}

/// The check of `health census` and of `/readyz` of the role: `Err` is the line that says why the census is not
/// ready. Each check connects anew.
pub(crate) async fn readiness(ch: &str, pg: &str) -> Result<(), String> {
    let store = Store::connect(ch, pg).await.map_err(|e| {
        format!(
            "census is not reachable: {}: {}",
            crate::store_problem(&e).title,
            crate::collect::cause(&e)
        )
    })?;
    let read = store
        .census_status()
        .await
        .map_err(|e| format!("census is not ready: {}", crate::collect::cause(&e)))?;
    status::ready(&read).map_err(|why| format!("census is not ready: {why}"))
}
