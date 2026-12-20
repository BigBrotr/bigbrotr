//! The readiness of collect (docs/spec/collect.md#start-stop-crash, "Ready"; docs/spec/deploy.md#monitoring): both
//! engines answer and the last epoch was acknowledged in the last 30 s. One check for `bigbrotr health collect` and
//! `/readyz`, with one text. A `batch` row has no time of its acknowledgement, so W stands for it: the admission stage
//! moves W to 1 s before its clock every 500 ms, also with no event, while no report waits (`admit`). W is a time of
//! collect's clock, and the check runs in its container.

use bigbrotr_store::{Error, Store};

use crate::cli::Out;
use crate::date::now_ms;
use crate::render::form::thousands;

/// The oldest W that is still ready, as an age in milliseconds.
const READY_MS: i64 = 30_000;

/// Exit 0 when ready; 1 with one line on stderr when not ready or an engine does not answer. One try: Compose runs
/// the check again.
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

/// The check: `Err` is the line that says why collect is not ready, with each cause under an engine error. Each check
/// connects anew, so an engine that went away and came back is seen at the next check.
pub(crate) async fn readiness(ch: &str, pg: &str) -> Result<(), String> {
    let store = Store::connect(ch, pg).await.map_err(|e| {
        format!(
            "collect is not reachable: {}: {}",
            crate::store_problem(&e).title,
            cause(&e)
        )
    })?;
    // An engine that answers but cannot give W (no schema, no grant) is the cause as the engine says it.
    let w_ms = store
        .w_ms()
        .await
        .map_err(|e| format!("collect is not ready: {}", cause(&e)))?;
    ready(w_ms, now_ms()).map_err(|why| format!("collect is not ready: {why}"))
}

/// The rule: ready when W is at most `READY_MS` before `now_ms`, a time of the same clock.
fn ready(w_ms: Option<i64>, now_ms: i64) -> Result<(), String> {
    let Some(w_ms) = w_ms else {
        return Err("no epoch of collect is acknowledged yet".into());
    };
    let age = now_ms.saturating_sub(w_ms);
    if age <= READY_MS {
        return Ok(());
    }
    Err(format!(
        "W is {} ms old, over {} ms",
        thousands(age.unsigned_abs()),
        thousands(READY_MS.unsigned_abs())
    ))
}

/// The error and each cause under it whose last part its text does not hold yet, on one line: "error connecting to
/// server" alone does not say that the port is closed. The readiness of the census says its causes the same way.
pub(crate) fn cause(e: &Error) -> String {
    let mut text = e.to_string();
    let mut next = std::error::Error::source(e);
    while let Some(source) = next {
        let more = source.to_string();
        if !text.contains(more.rsplit(": ").next().unwrap_or(&more)) {
            text = format!("{text}: {more}");
        }
        next = source.source();
    }
    text.replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: W 30,000 ms before the clock value is ready, 30,001 ms is not, and the line gives the age; no W is
    // not ready.
    // Source of truth: docs/spec/collect.md#start-stop-crash ("acknowledged in the last 30 s"), W standing for the
    // time of the acknowledgement (issue #1221).
    #[test]
    fn health_old_w_is_not_ready() {
        let now = 1_800_000_000_000;
        assert_eq!(ready(Some(now - 30_000), now), Ok(()));
        assert_eq!(ready(Some(now), now), Ok(()));
        assert_eq!(
            ready(Some(now - 30_001), now),
            Err("W is 30,001 ms old, over 30,000 ms".into())
        );
        assert!(ready(None, now).is_err());
    }
}
