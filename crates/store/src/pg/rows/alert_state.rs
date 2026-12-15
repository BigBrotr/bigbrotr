//! `alert_state`: one row per alert rule, written by maintain at each tick (docs/spec/flow.md#alerts). maintain
//! evaluates the rules; this keeps their state.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::text_enum;
use crate::{Error, pg_error};

text_enum! {
    Severity {
        Critical = "critical",
        Warn = "warn",
    }
}

text_enum! {
    State {
        Firing = "firing",
        Resolved = "resolved",
    }
}

/// One row. Meanings: docs/spec/data.md#postgresql.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    /// The rule name, e.g. `DiskLow`; `heartbeat` holds the last heartbeat request.
    pub alert: String,
    pub severity: Severity,
    pub state: State,
    pub since: Option<SystemTime>,
    pub value: Option<String>,
    pub resolved_at: Option<SystemTime>,
    pub notified_at: Option<SystemTime>,
    pub notify_error: Option<String>,
}

/// Writes `a` as the row of its rule: a new row, or every column of the row that has it.
pub async fn put(c: &impl GenericClient, a: &Alert) -> Result<(), Error> {
    c.execute(
        "INSERT INTO alert_state (alert, severity, state, since, value, resolved_at, notified_at, notify_error) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (alert) DO UPDATE SET severity = EXCLUDED.severity, state = EXCLUDED.state, \
           since = EXCLUDED.since, value = EXCLUDED.value, resolved_at = EXCLUDED.resolved_at, \
           notified_at = EXCLUDED.notified_at, notify_error = EXCLUDED.notify_error",
        &[
            &a.alert,
            &a.severity.as_str(),
            &a.state.as_str(),
            &a.since,
            &a.value,
            &a.resolved_at,
            &a.notified_at,
            &a.notify_error,
        ],
    )
    .await
    .map_err(pg_error("put an alert state"))?;
    Ok(())
}
