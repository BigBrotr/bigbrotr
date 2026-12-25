//! What a role says while ClickHouse refuses a statement of it (docs/spec/flow.md#alerts, `ClickHouseBusy`): a row in
//! PostgreSQL each 10 s, from which maintain names the role. It runs beside the role from before its first statement, so
//! it also tells of a role that waits in its start.

use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::unix_ms;
use bigbrotr_store::client::Refusals;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::governor::Clock;

use crate::heartbeat::ANSWER_WAIT;

/// A wait is told once it is this long (start value): a short one is the work of the places.
const TOLD_AFTER_MS: i64 = 10_000;

/// Tells of the waits of `role` at each tick of `ticks`, on the PostgreSQL at `postgres_url`. It has no session while
/// nothing waits.
pub(crate) async fn tell(
    role: &str,
    refusals: Refusals,
    postgres_url: &str,
    mut ticks: impl Clock,
) {
    let mut session = None;
    while let Some(at) = ticks.tick().await {
        let since = refusals.since_ms();
        let Some(since) = since.filter(|ms| unix_ms(at) - ms >= TOLD_AFTER_MS) else {
            session = None;
            continue;
        };
        let told = async {
            let on = match session.take() {
                Some(on) => on,
                None => Coordination::connect_once(postgres_url).await?,
            };
            let since = UNIX_EPOCH + Duration::from_millis(since.unsigned_abs());
            on.waits_for_clickhouse(role, since, at).await?;
            Ok::<_, bigbrotr_store::Error>(on)
        };
        // A row that is not written is written at the next tick: the log has the wait itself.
        match tokio::time::timeout(ANSWER_WAIT, told).await {
            Ok(Ok(on)) => session = Some(on),
            Ok(Err(e)) => tracing::warn!(error = %e, "the wait for ClickHouse is not told"),
            Err(_) => {
                tracing::warn!("the wait for ClickHouse is not told: PostgreSQL did not answer")
            }
        }
    }
}
