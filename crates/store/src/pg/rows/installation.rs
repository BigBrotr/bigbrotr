//! `installation`: the one row with the id of this record, which names its folder at the target of the backups: random, no
//! secret, and nothing in it says whose installation it is. And what of it is saved.

use std::time::SystemTime;

use bigbrotr_core::time::Date;
use schemars::JsonSchema;
use serde::Serialize;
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
/// backup, which can still run. `had`: the night that comes back, and how many events the record had then, when it says it.
pub async fn renew(
    c: &impl GenericClient,
    database: Option<&str>,
    (night, had): (Date, Option<u64>),
) -> Result<(), Error> {
    let night = i32::try_from(night.days()).unwrap_or(i32::MAX);
    c.execute(
        "INSERT INTO installation (one, database, night, had) VALUES (true, $1::text::uuid, $2, $3) \
         ON CONFLICT (one) DO UPDATE SET id = gen_random_uuid(), database = EXCLUDED.database, night = EXCLUDED.night, \
           had = EXCLUDED.had, came = NULL, saved_at = NULL, target_at = NULL, ended_at = NULL",
        &[&database, &night, &had.map(number)],
    )
    .await
    .map(drop)
    .map_err(pg_error("write a new id of the installation"))
}

/// The restore has ended, and brought so many events back.
pub async fn came(c: &impl GenericClient, events: u64) -> Result<(), Error> {
    let sql = "UPDATE installation SET came = $1 WHERE one";
    c.execute(sql, &[&number(events)])
        .await
        .map(drop)
        .map_err(pg_error("write what came back"))
}

/// What a restore brought back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Restored {
    /// The night that came back.
    pub night: Date,
    /// The events that the old installation had then; null: its backup does not say it.
    pub events: Option<u64>,
    /// Those that came back; null while the restore goes on.
    pub came: Option<u64>,
}

/// The restore that made this record; `None`: none did.
pub async fn restored(c: &impl GenericClient) -> Result<Option<Restored>, Error> {
    let at = "read what came back";
    let sql = "SELECT night, had, came FROM installation WHERE one";
    let row = c.query_one(sql, &[]).await.map_err(pg_error(at))?;
    let events = |n: Option<i64>| n.and_then(|n| u64::try_from(n).ok());
    let night: Option<i32> = get(&row, 0, at)?;
    let (had, came) = (events(get(&row, 1, at)?), events(get(&row, 2, at)?));
    Ok(night.map(|night| Restored {
        night: Date::from_days(night.into()),
        events: had,
        came,
    }))
}

fn number(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The tables are made, and the record is in `database`, unless it has one already.
pub async fn made(c: &impl GenericClient, database: &str) -> Result<(), Error> {
    let sql = "UPDATE installation SET database = $1::text::uuid WHERE one AND database IS NULL";
    c.execute(sql, &[&database])
        .await
        .map(drop)
        .map_err(pg_error("write which database has the record"))
}

/// The database of ClickHouse that has this record, by the id that the engine gave it; `None`: `migrate` has not ended yet.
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

/// When the last backup ended; `None`: none has yet.
pub async fn ended_at(c: &impl GenericClient) -> Result<Option<SystemTime>, Error> {
    let at = "read the last backup";
    let row = c
        .query_one("SELECT ended_at FROM installation WHERE one", &[])
        .await
        .map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// The state of `at` is saved.
pub async fn saved(c: &impl GenericClient, at: SystemTime) -> Result<(), Error> {
    let sql = "UPDATE installation SET saved_at = $1 WHERE one";
    c.execute(sql, &[&at])
        .await
        .map(drop)
        .map_err(pg_error("write the last state that was saved"))
}

/// What the copies hold of the events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held {
    /// The events that are stored.
    pub events: u64,
    /// Those of them that are in the copies.
    pub held: u64,
    /// All that was stored before is in them.
    pub to: SystemTime,
}

/// A backup that left nothing unsaved that was due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backup {
    pub at: SystemTime,
    pub held: Held,
}

/// A backup has ended.
pub async fn ended(c: &impl GenericClient, backup: Backup) -> Result<(), Error> {
    let Held { events, held, to } = backup.held;
    c.execute(
        "UPDATE installation SET ended_at = $1, events = $2, held = $3, held_to = $4 WHERE one",
        &[&backup.at, &number(events), &number(held), &to],
    )
    .await
    .map(drop)
    .map_err(pg_error("write the last backup"))
}

/// Lets go of the target: the next state goes to whichever one is named.
pub async fn new_target(c: &impl GenericClient) -> Result<(), Error> {
    c.execute(
        "UPDATE installation SET saved_at = NULL, target_at = NULL, ended_at = NULL WHERE one",
        &[],
    )
    .await
    .map(drop)
    .map_err(pg_error("let go of the target of the backups"))
}

/// When the last backup ended, or without one the first time that maintain saw a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastSaved {
    Backup(SystemTime),
    Target(SystemTime),
}

/// What `status` says of the copies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Copies {
    /// The last backup; `None`: none has ended yet.
    pub last: Option<Backup>,
    /// The copies that the restore that goes on has brought back; `None`: none goes on.
    pub back: Option<u64>,
}

impl Coordination {
    pub async fn copies(&self) -> Result<Copies, Error> {
        let at = "read what is saved";
        self.run(Again::Always, |c| async move {
            let sql = "SELECT (SELECT count(*) - 1 FROM restoring HAVING count(*) > 0), ended_at, events, held, held_to \
                       FROM installation WHERE one";
            let row = c.query_one(sql, &[]).await.map_err(pg_error(at));
            let copies = row.and_then(|row| {
                let number = |n: i64| u64::try_from(n).unwrap_or(0);
                let back: Option<i64> = get(&row, 0, at)?;
                let ended: Option<SystemTime> = get(&row, 1, at)?;
                let last = match ended {
                    Some(ended) => Some(Backup {
                        at: ended,
                        held: Held {
                            events: number(get(&row, 2, at)?),
                            held: number(get(&row, 3, at)?),
                            to: get(&row, 4, at)?,
                        },
                    }),
                    None => None,
                };
                Ok(Copies {
                    last,
                    back: back.map(number),
                })
            });
            (c, copies)
        })
        .await
    }

    /// What `BackupLate` reads, at each tick of a maintain that has a target.
    pub async fn last_saved(&self, now: SystemTime) -> Result<LastSaved, Error> {
        let at = "read when the last backup ended";
        self.run(Again::Always, |c| async move {
            let sql = "SELECT ended_at, target_at FROM installation WHERE one";
            let row = c.query_one(sql, &[]).await.map_err(pg_error(at));
            let times = row.and_then(|row| Ok((get(&row, 0, at)?, get(&row, 1, at)?)));
            let last = match times {
                Err(e) => Err(e),
                Ok((Some(ended), _)) => Ok(LastSaved::Backup(ended)),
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
