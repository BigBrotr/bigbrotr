//! The readiness of maintain (docs/spec/deploy.md#monitoring): both engines answer now, and a tick that both answered
//! ended in the last 30 s, as maintain wrote it into its status row.

use bigbrotr_store::Store;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};

use crate::collect::cause;
use crate::date::now_ms;
use crate::render::form::thousands;

/// The key in `fields` of the status row: the end of the last tick that both engines answered, Unix ms.
pub(super) const ANSWERED: &str = "answered_ms";
/// The oldest end of such a tick that is still ready, as an age in ms.
const READY_MS: i64 = 30_000;

/// The check of `/readyz` and `bigbrotr health maintain`: `Err` is the line that says why maintain is not ready. Each
/// check connects anew, so an engine that went away shows at once.
pub(crate) async fn readiness(ch: &str, pg: &str) -> Result<(), String> {
    let read = async {
        Store::connect(ch, pg).await?;
        Coordination::connect(pg).await?.role_statuses().await
    };
    let rows = read.await.map_err(|e| {
        format!(
            "maintain is not ready: {}: {}",
            crate::store_problem(&e).title,
            cause(&e)
        )
    })?;
    let row = rows.iter().find(|r| r.role == Role::Maintain);
    ready(row, now_ms()).map_err(|why| format!("maintain is not ready: {why}"))
}

/// The rule on the status row of maintain at `now_ms`, a time of the same clock.
fn ready(row: Option<&RoleStatus>, now_ms: i64) -> Result<(), String> {
    if row.is_some_and(|r| r.state == State::Stopped) {
        return Err("it is stopped".into());
    }
    let answered = row.and_then(|r| r.fields.get(ANSWERED)?.as_i64());
    let Some(answered_ms) = answered else {
        return Err("no tick that both engines answered has ended yet".into());
    };
    let age = now_ms.saturating_sub(answered_ms);
    if age <= READY_MS {
        return Ok(());
    }
    Err(format!(
        "the last tick that both engines answered ended {} ms ago, over {} ms",
        thousands(age.unsigned_abs()),
        thousands(READY_MS.unsigned_abs())
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;
    use crate::status::tests::{NOW, at};

    // Property: a tick that ended 30,000 ms ago is ready and one 30,001 ms ago is not, with its age in the line; no
    // row, a row before the end of a first tick, a time that is no number and a clean stop are not ready. Source of
    // truth: docs/spec/deploy.md#monitoring ("a tick that both engines answered ended in the last 30 s").
    #[test]
    fn ready_for_30_s() {
        let row = |state, answered| RoleStatus {
            role: Role::Maintain,
            at: at(NOW),
            state,
            since: at(NOW),
            fields: json!({ "next": [], ANSWERED: answered })
                .as_object()
                .unwrap()
                .clone(),
        };
        let judged = |state, answered| ready(Some(&row(state, answered)), NOW);
        assert_eq!(judged(State::Running, json!(NOW - 30_000)), Ok(()));
        assert_eq!(judged(State::Idle, json!(NOW)), Ok(()));
        assert_eq!(
            judged(State::Idle, json!(NOW - 30_001)).unwrap_err(),
            "the last tick that both engines answered ended 30,001 ms ago, over 30,000 ms"
        );
        assert_eq!(
            judged(State::Stopped, json!(NOW)).unwrap_err(),
            "it is stopped"
        );
        for none in [
            ready(None, NOW),
            judged(State::Running, json!(null)),
            judged(State::Idle, json!("1")),
        ] {
            let why = "no tick that both engines answered has ended yet";
            assert_eq!(none.unwrap_err(), why);
        }
    }
}
