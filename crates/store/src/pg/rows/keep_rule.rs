//! `keep_rule`, one row: the rule in force with its floors, the wish that waits beside it, and with a size of disk the
//! months that go next. Each statement that changes what is kept raises `rules_version` with it, so no writer goes on by
//! the old rule.

use std::time::SystemTime;

use bigbrotr_core::keep::Keep;
use bigbrotr_core::time::Partition;
use bigbrotr_core::unix_ms;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, GenericClient};

use super::{get, json, removal};
use crate::upkeep::floor::{Floors, Said};
use crate::{Error, pg_error};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InForce {
    pub keep: Keep,
    pub floors: Floors,
    pub wish: Option<Wish>,
    /// With a size: the months that go next.
    pub said: Option<Said>,
}

/// What the file asks for and nobody has said yes to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wish {
    pub keep: Keep,
    /// The word that says yes to exactly this change of this rule.
    pub code: String,
}

/// `None`: no role has started yet with a file.
pub async fn read(c: &impl GenericClient) -> Result<Option<InForce>, Error> {
    let at = "read the rule of what is kept";
    let sql =
        "SELECT in_force, floor, text_floor, wish, wish_code, next_month, said_at FROM keep_rule";
    let Some(row) = c.query_opt(sql, &[]).await.map_err(pg_error(at))? else {
        return Ok(None);
    };
    let keep = |value: Value| {
        serde_json::from_value(value).map_err(|e| Error::KeepRule {
            reason: format!("the stored one cannot be read: {e}"),
        })
    };
    let wish = json(&row, 3, at)?.map(keep).transpose()?;
    let code: Option<String> = get(&row, 4, at)?;
    let next: Option<i32> = get(&row, 5, at)?;
    let floor = |n| Ok::<_, Error>(u64::try_from(get::<i64>(&row, n, at)?).unwrap_or(0));
    let said_at: Option<SystemTime> = get(&row, 6, at)?;
    Ok(Some(InForce {
        keep: keep(json(&row, 0, at)?.unwrap_or_default())?,
        floors: Floors {
            events: floor(1)?,
            text: floor(2)?,
        },
        wish: wish.zip(code).map(|(keep, code)| Wish { keep, code }),
        said: next
            .and_then(|month| Partition::new(u32::try_from(month).ok()?))
            .zip(said_at)
            .map(|(to, at)| Said {
                to,
                at_ms: unix_ms(at),
            }),
    }))
}

/// As the column holds it: the same keep gives the same text.
pub fn text(keep: &Keep) -> String {
    serde_json::json!(keep).to_string()
}

/// The first rule of the installation; one that is there stays.
pub async fn first(c: &impl GenericClient, keep: &Keep, floors: Floors) -> Result<bool, Error> {
    let sql = "INSERT INTO keep_rule (id, in_force, floor, text_floor) VALUES (1, $1::text::jsonb, $2, $3) \
               ON CONFLICT DO NOTHING RETURNING true AS moved";
    let (events, text_from) = (int(floors.events), int(floors.text));
    change(c, sql, &[&text(keep), &events, &text_from]).await
}

/// Puts `wish` beside the rule `keep`, or takes the one that is there away; `false`: `keep` is no longer the rule.
pub async fn wishes(
    c: &impl GenericClient,
    keep: &Keep,
    wish: Option<&Wish>,
) -> Result<bool, Error> {
    let sql = "UPDATE keep_rule SET wish = $2::text::jsonb, wish_code = $3 WHERE in_force = $1::text::jsonb";
    let (wished, code) = (wish.map(|w| text(&w.keep)), wish.map(|w| &w.code));
    let rows = c.execute(sql, &[&text(keep), &wished, &code]).await;
    Ok(rows.map_err(pg_error("write the wish of the file"))? == 1)
}

/// The wish with `code` is in force from now on, with `floors`; `false`: no wish has this code any more. What an old rule
/// took can come in again under a wider one: so the tables that count it are made again (`counts`, names of jobs), and the
/// indexes (`indexes`) when the old one stopped before it took out the rows of what is gone.
pub async fn yes(
    c: &impl GenericClient,
    code: &str,
    floors: Floors,
    counts: &[String],
    indexes: &[String],
) -> Result<bool, Error> {
    let sql = "UPDATE keep_rule SET in_force = wish, wish = NULL, wish_code = NULL, floor = $2, text_floor = $3, \
                 taking = NULL, next_month = NULL, said_at = NULL \
                 WHERE wish_code = $1 RETURNING true AS moved, old.taking IS NOT NULL AS stopped), \
               queued AS (INSERT INTO job (name, state) \
                 SELECT name, 'queued' FROM unnest($4::text[]) AS of (name), changed \
                 UNION ALL SELECT name, 'queued' FROM unnest($5::text[]) AS of (name), changed WHERE stopped \
                 ON CONFLICT (name) WHERE state = 'queued' DO NOTHING";
    let (events, text_from) = (int(floors.events), int(floors.text));
    change(c, sql, &[&code, &events, &text_from, &counts, &indexes]).await
}

/// Whether it is written already that the rule of `version` takes events out.
pub(crate) async fn is_taking(c: &impl GenericClient, version: i64) -> Result<bool, Error> {
    let at = "read whether events go";
    let sql = "SELECT EXISTS (SELECT 1 FROM keep_rule WHERE taking = $1)";
    let row = c.query_one(sql, &[&version]).await.map_err(pg_error(at))?;
    get(&row, 0, at)
}

/// Writes that the rule of `version` takes events out of the record from now on. `false`: another one is in force since.
pub(crate) async fn takes(c: &mut Client, version: i64) -> Result<bool, Error> {
    let at = "write that events go";
    let tx = c.transaction().await.map_err(pg_error(at))?;
    // Who changes the rule holds this row: after it the version is the one of the rule that is in force.
    let held = tx.execute("SELECT 1 FROM keep_rule FOR UPDATE", &[]).await;
    held.map_err(pg_error(at))?;
    if removal::version(&tx).await? != version {
        return Ok(false);
    }
    let sql = "UPDATE keep_rule SET has_taken = true, taking = $1";
    tx.execute(sql, &[&version]).await.map_err(pg_error(at))?;
    tx.commit().await.map_err(pg_error(at))?;
    Ok(true)
}

/// Writes that no index names an event any more that the rule took.
pub(crate) async fn has_taken(c: &impl GenericClient) -> Result<(), Error> {
    let sql = "UPDATE keep_rule SET taking = NULL WHERE taking IS NOT NULL";
    let rows = c.execute(sql, &[]).await;
    rows.map(drop)
        .map_err(pg_error("write that no more events go"))
}

/// What the night found for the rule `keep`: its floors, and the months that go next for its size. Whether the floors are
/// others than before; of a rule that is no longer in force nothing is written.
pub async fn night(
    c: &impl GenericClient,
    keep: &Keep,
    floors: Floors,
    said: Option<Said>,
) -> Result<bool, Error> {
    let sql = "UPDATE keep_rule SET floor = $2, text_floor = $3, next_month = $4, \
               said_at = to_timestamp($5::bigint / 1000.0) WHERE in_force = $1::text::jsonb \
               RETURNING (old.floor, old.text_floor) <> (new.floor, new.text_floor) AS moved";
    let (events, text_from) = (int(floors.events), int(floors.text));
    let next = said.and_then(|said| i32::try_from(said.to.value()).ok());
    let at = said.map(|said| said.at_ms);
    change(c, sql, &[&text(keep), &events, &text_from, &next, &at]).await
}

/// Runs `sql`, which says in `moved` whether another rule is in force after it; the answer too.
async fn change(
    c: &impl GenericClient,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
) -> Result<bool, Error> {
    let sql = format!(
        "WITH changed AS ({sql}) \
         UPDATE rules_version SET version = version + 1 WHERE EXISTS (SELECT 1 FROM changed WHERE moved)"
    );
    let rows = c.execute(&sql, params).await;
    Ok(rows.map_err(pg_error("change the rule of what is kept"))? == 1)
}

fn int(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}
