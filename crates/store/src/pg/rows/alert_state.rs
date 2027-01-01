//! `alert_state`: one row per alert rule, written by maintain when it changes (docs/spec/flow.md#alerts). maintain
//! evaluates the rules; this keeps their state. `crates/bigbrotr` holds no PostgreSQL client
//! (docs/spec/code.md#dependency-rules, rule 7), so it reads and writes the rows through the doors of `Coordination`.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::{get, text_enum};
use crate::coordination::Coordination;
use crate::pg::Again;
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
    /// The engine counter that the rule compared: `InsertRejected` keeps the column `rejected` of the `governor` row
    /// here, so an insert refused while maintain restarts still fires it (docs/spec/flow.md#status).
    pub last_count: Option<i64>,
}

/// Writes `a` as the row of its rule: a new row, or every column of the row that has it.
pub async fn put(c: &impl GenericClient, a: &Alert) -> Result<(), Error> {
    c.execute(
        "INSERT INTO alert_state \
           (alert, severity, state, since, value, resolved_at, notified_at, notify_error, last_count) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT (alert) DO UPDATE SET severity = EXCLUDED.severity, state = EXCLUDED.state, \
           since = EXCLUDED.since, value = EXCLUDED.value, resolved_at = EXCLUDED.resolved_at, \
           notified_at = EXCLUDED.notified_at, notify_error = EXCLUDED.notify_error, last_count = EXCLUDED.last_count",
        &[
            &a.alert,
            &a.severity.as_str(),
            &a.state.as_str(),
            &a.since,
            &a.value,
            &a.resolved_at,
            &a.notified_at,
            &a.notify_error,
            &a.last_count,
        ],
    )
    .await
    .map_err(pg_error("put an alert state"))?;
    Ok(())
}

/// Every row, by rule name in byte order.
pub async fn list(c: &impl GenericClient) -> Result<Vec<Alert>, Error> {
    let at = "read the alert state";
    let rows = c
        .query(
            "SELECT alert, severity, state, since, value, resolved_at, notified_at, notify_error, last_count \
             FROM alert_state ORDER BY alert COLLATE \"C\"",
            &[],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(Alert {
                alert: get(r, 0, at)?,
                severity: get(r, 1, at)?,
                state: get(r, 2, at)?,
                since: get(r, 3, at)?,
                value: get(r, 4, at)?,
                resolved_at: get(r, 5, at)?,
                notified_at: get(r, 6, at)?,
                notify_error: get(r, 7, at)?,
                last_count: get(r, 8, at)?,
            })
        })
        .collect()
}

impl Coordination {
    /// Every `alert_state` row, by rule name in byte order, in one statement: the rows of one committed tick of
    /// maintain.
    pub async fn alerts(&self) -> Result<Vec<Alert>, Error> {
        self.run(Again::Always, |c| async move {
            let rows = list(&c).await;
            (c, rows)
        })
        .await
    }

    /// Writes the rows that one tick of maintain changed in one transaction: a reader sees all of them or none. Each row is the whole row of its rule, so a call whose answer was lost runs again whole.
    pub async fn put_alerts(&self, alerts: &[Alert]) -> Result<(), Error> {
        self.run(Again::Always, |mut c| async move {
            let written = async {
                let at = "write the alert state of a tick";
                let tx = c.transaction().await.map_err(pg_error(at))?;
                for a in alerts {
                    put(&tx, a).await?;
                }
                tx.commit().await.map_err(pg_error(at))
            }
            .await;
            (c, written)
        })
        .await
    }
}
