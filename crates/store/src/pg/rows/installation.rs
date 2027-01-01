//! `installation`: the one row with the id of this record, which names its folder at the target of the backups: random, no
//! secret, and nothing in it says whose installation it is. And when it was saved last.

use std::time::SystemTime;

use tokio_postgres::GenericClient;

use super::get;
use crate::coordination::Coordination;
use crate::pg::Again;
use crate::{Error, pg_error};

/// The id, a UUID in lower case.
pub async fn id(c: &impl GenericClient) -> Result<String, Error> {
    let at = "read the id of the installation";
    let row = c
        .query_one("SELECT id::text FROM installation WHERE one", &[])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// Gives the record a new id, with the `database` that has it: one that was brought back is not the one that wrote the
/// backup, which can still run.
pub async fn renew(c: &impl GenericClient, database: &str) -> Result<(), Error> {
    c.execute(
        "INSERT INTO installation (one, database) VALUES (true, $1::text::uuid) \
         ON CONFLICT (one) DO UPDATE SET id = gen_random_uuid(), database = EXCLUDED.database, \
           saved_at = NULL, target_at = NULL",
        &[&database],
    )
    .await
    .map(drop)
    .map_err(pg_error("write a new id of the installation"))
}

/// The database of ClickHouse that has this record, by the id that the engine gave it; `None`: no state was saved yet.
pub async fn database(c: &impl GenericClient) -> Result<Option<String>, Error> {
    let at = "read which database has the record";
    let row = c
        .query_one("SELECT database::text FROM installation WHERE one", &[])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// When the last state was begun that is saved; `None`: none was, or a person let go of its target.
pub async fn saved_at(c: &impl GenericClient) -> Result<Option<SystemTime>, Error> {
    let at = "read the last state that was saved";
    let row = c
        .query_one("SELECT saved_at FROM installation WHERE one", &[])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// The state of `at` is saved, of the record that `database` has.
pub async fn saved(c: &impl GenericClient, at: SystemTime, database: &str) -> Result<(), Error> {
    let sql = "UPDATE installation SET saved_at = $1, database = $2::text::uuid WHERE one";
    c.execute(sql, &[&at, &database])
        .await
        .map(drop)
        .map_err(pg_error("write the last state that was saved"))
}

/// Lets go of the target: the next state goes to whichever one is named.
pub async fn new_target(c: &impl GenericClient) -> Result<(), Error> {
    c.execute(
        "UPDATE installation SET saved_at = NULL, target_at = NULL WHERE one",
        &[],
    )
    .await
    .map(drop)
    .map_err(pg_error("let go of the target of the backups"))
}

/// Since when the last state is as it is: its time, or without one the first time that maintain saw a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastSaved {
    State(SystemTime),
    Target(SystemTime),
}

/// What `status` says of the copies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Copies {
    /// `saved_at`.
    pub saved: Option<SystemTime>,
    /// The copies that the restore that goes on has brought back; `None`: none goes on.
    pub back: Option<u64>,
}

impl Coordination {
    pub async fn copies(&self) -> Result<Copies, Error> {
        let at = "read what is saved";
        self.run(Again::Always, |c| async move {
            let sql = "SELECT saved_at, (SELECT count(*) - 1 FROM restoring HAVING count(*) > 0) FROM installation WHERE one";
            let row = c.query_one(sql, &[]).await.map_err(pg_error(at));
            let copies = row.and_then(|row| {
                let back: Option<i64> = get(&row, 1, at)?;
                Ok(Copies {
                    saved: get(&row, 0, at)?,
                    back: back.map(|n| u64::try_from(n).unwrap_or(0)),
                })
            });
            (c, copies)
        })
        .await
    }

    /// What `BackupLate` reads, at each tick of a maintain that has a target.
    pub async fn last_saved(&self, now: SystemTime) -> Result<LastSaved, Error> {
        let at = "read when the last state was saved";
        self.run(Again::Always, |c| async move {
            let sql = "SELECT saved_at, target_at FROM installation WHERE one";
            let row = c.query_one(sql, &[]).await.map_err(pg_error(at));
            let times = row.and_then(|row| Ok((get(&row, 0, at)?, get(&row, 1, at)?)));
            let last = match times {
                Err(e) => Err(e),
                Ok((Some(saved), _)) => Ok(LastSaved::State(saved)),
                Ok((None, Some(target))) if target <= now => Ok(LastSaved::Target(target)),
                Ok((None, _)) => {
                    let first = "UPDATE installation SET target_at = $1 WHERE one";
                    // A server on a full disk takes no write: then the first tick after it is the first time.
                    if let Err(e) = c.execute(first, &[&now]).await {
                        tracing::debug!("the first time of the target is not written: {e}");
                    }
                    Ok(LastSaved::Target(now))
                }
            };
            (c, last)
        })
        .await
    }
}
