//! `removal`, what a person removed and the copies of what the engine lost, and `rules_version`, the number that rises in the
//! transaction of each change of it, of `keep_rule` and of `not_read`. A writer takes its number of `open_epoch` first and reads
//! the version then; `ask` holds the lock of these numbers while it writes. So each writer either sees the rule, or has a number
//! that is at or below `Removal::epoch`.

use std::error::Error as StdError;
use std::num::NonZeroU16;
use std::time::SystemTime;

use bigbrotr_core::PubKey;
use tokio_postgres::types::{FromSql, Type};
use tokio_postgres::{Client, GenericClient, Row};

use super::{get, text_enum};
use crate::dedupe::fallback::{self, Key as EventKey};
use crate::pg::lock::Key;
use crate::{Error, pg_error};

text_enum! {
    /// The word of `removal.what`.
    Kind {
        Pubkey = "pubkey",
        Event = "event",
        Import = "import",
        Lost = "lost",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum What {
    Pubkey(PubKey),
    Event(EventKey),
    Import(NonZeroU16),
    /// The copies in this partition whose event the engine lost: nobody removed it, and it may come in again.
    Lost(u32),
}

impl What {
    fn of(kind: Kind, target: &[u8]) -> Option<What> {
        Some(match kind {
            Kind::Pubkey => What::Pubkey(PubKey(target.try_into().ok()?)),
            Kind::Event => What::Event(*fallback::unpacked(target).first()?),
            Kind::Import => What::Import(NonZeroU16::new(u16::from_le_bytes(
                target.try_into().ok()?,
            ))?),
            Kind::Lost => What::Lost(u32::from_le_bytes(target.try_into().ok()?)),
        })
    }

    fn kind(&self) -> Kind {
        match self {
            What::Pubkey(_) => Kind::Pubkey,
            What::Event(_) => Kind::Event,
            What::Import(_) => Kind::Import,
            What::Lost(_) => Kind::Lost,
        }
    }

    fn target(&self) -> Vec<u8> {
        match self {
            What::Pubkey(pubkey) => pubkey.0.to_vec(),
            What::Event(key) => fallback::packed(&[*key]),
            What::Import(run) => run.get().to_le_bytes().to_vec(),
            What::Lost(month) => month.to_le_bytes().to_vec(),
        }
    }
}

/// A row of `removal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub id: i32,
    pub what: What,
    pub asked_at: SystemTime,
    /// The highest epoch number when it began: what is on its way under no rule of it is at or below it.
    pub epoch: i64,
    /// The version that says it. Of an import that lost its copies: the one from which on nobody calls their events known. Of
    /// what the engine lost: from `deletes_at` on the one under which its copies go.
    pub rules: i64,
    pub copies_gone_at: Option<SystemTime>,
    pub deletes_at: Option<SystemTime>,
    pub done_at: Option<SystemTime>,
    pub allowed_at: Option<SystemTime>,
}

impl Removal {
    /// It keeps events out: nobody took it back.
    pub fn stands(&self) -> bool {
        self.allowed_at.is_none()
    }
}

const COLUMNS: &str =
    "id, what, target, asked_at, epoch, rules, copies_gone_at, deletes_at, done_at, allowed_at";

/// The highest number that anybody took.
pub(crate) const HIGHEST: &str =
    "greatest(0, (SELECT max(epoch) FROM batch), (SELECT max(epoch) FROM open_epoch))";

struct Target(Vec<u8>);

impl<'a> FromSql<'a> for Target {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Target, Box<dyn StdError + Sync + Send>> {
        Ok(Target(<&[u8] as FromSql>::from_sql(ty, raw)?.to_vec()))
    }

    fn accepts(ty: &Type) -> bool {
        <&[u8] as FromSql>::accepts(ty)
    }
}

fn decode(row: &Row, at: &str) -> Result<Removal, Error> {
    let (kind, Target(target)) = (get(row, 1, at)?, get(row, 2, at)?);
    let what = What::of(kind, &target).ok_or_else(|| Error::KeepRule {
        reason: format!("a stored removal of {} names none", kind.as_str()),
    })?;
    Ok(Removal {
        id: get(row, 0, at)?,
        what,
        asked_at: get(row, 3, at)?,
        epoch: get(row, 4, at)?,
        rules: get(row, 5, at)?,
        copies_gone_at: get(row, 6, at)?,
        deletes_at: get(row, 7, at)?,
        done_at: get(row, 8, at)?,
        allowed_at: get(row, 9, at)?,
    })
}

/// Every removal, the oldest first.
pub async fn all(c: &impl GenericClient) -> Result<Vec<Removal>, Error> {
    let at = "read the removals";
    let sql = format!("SELECT {COLUMNS} FROM removal ORDER BY id");
    let rows = c.query(&sql, &[]).await.map_err(pg_error(at))?;
    rows.iter().map(|row| decode(row, at)).collect()
}

/// The number of the rules now.
pub async fn version(c: &impl GenericClient) -> Result<i64, Error> {
    let at = "read the version of the rules";
    let sql = "SELECT version FROM rules_version WHERE id = 1";
    get(&c.query_one(sql, &[]).await.map_err(pg_error(at))?, 0, at)
}

/// Raises the version, in the transaction of what changed, and gives the new one.
pub(crate) async fn raise(c: &impl GenericClient) -> Result<i64, Error> {
    let at = "raise the version of the rules";
    let sql = "UPDATE rules_version SET version = version + 1 WHERE id = 1 RETURNING version";
    get(&c.query_one(sql, &[]).await.map_err(pg_error(at))?, 0, at)
}

/// Whether events left the record, by name or by the rule of what is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gone {
    /// None ever, so the record has as many as were counted when they came.
    Nothing,
    /// Some, and no index names one of them.
    Before,
    /// Some go now: until the end an index can name one that is gone.
    Now,
}

/// Of an import that is undone its events go only from `deletes_at` on.
pub(crate) async fn gone(c: &impl GenericClient) -> Result<Gone, Error> {
    let at = "read whether events left the record";
    let sql = "SELECT EXISTS (SELECT 1 FROM keep_rule WHERE taking IS NOT NULL) \
                   OR EXISTS (SELECT 1 FROM removal WHERE done_at IS NULL AND (what NOT IN ('import', 'lost') OR deletes_at IS NOT NULL)), \
                 EXISTS (SELECT 1 FROM keep_rule WHERE has_taken) \
                   OR EXISTS (SELECT 1 FROM removal WHERE what <> 'import')";
    let row = c.query_one(sql, &[]).await.map_err(pg_error(at))?;
    Ok(match (get(&row, 0, at)?, get(&row, 1, at)?) {
        (true, _) => Gone::Now,
        (false, true) => Gone::Before,
        (false, false) => Gone::Nothing,
    })
}

/// Writes the rule that `what` is removed, and gives its row: the one that stands already when it was asked before.
pub async fn ask(c: &mut Client, what: What, now: SystemTime) -> Result<Removal, Error> {
    let at = "write a removal";
    let (kind, target) = (what.kind().as_str(), what.target());
    let tx = c.transaction().await.map_err(pg_error(at))?;
    hold_numbers(&tx, at).await?;
    let sql = format!(
        "SELECT {COLUMNS} FROM removal WHERE what = $1 AND target = $2 AND allowed_at IS NULL"
    );
    let old = tx.query_opt(&sql, &[&kind, &target]).await;
    if let Some(row) = old.map_err(pg_error(at))? {
        return decode(&row, at);
    }
    let rules = raise(&tx).await?;
    let sql = format!(
        "INSERT INTO removal (what, target, asked_at, epoch, rules) VALUES ($1, $2, $3, {HIGHEST}, $4) RETURNING {COLUMNS}"
    );
    let row = tx.query_one(&sql, &[&kind, &target, &now, &rules]).await;
    let removal = decode(&row.map_err(pg_error(at))?, at)?;
    tx.commit().await.map_err(pg_error(at))?;
    Ok(removal)
}

/// No writer takes a number until the transaction ends.
async fn hold_numbers(tx: &impl GenericClient, at: &str) -> Result<(), Error> {
    let sql = format!("SELECT pg_advisory_xact_lock({})", Key::EPOCH_NUMBER.sql());
    tx.execute(&sql, &[]).await.map(drop).map_err(pg_error(at))
}

/// Writes that the copies go whose event the engine lost in each of these partitions, also when some went before.
pub(crate) async fn events_lost(
    c: &mut Client,
    months: &[u32],
    now: SystemTime,
) -> Result<(), Error> {
    let at = "write that events were lost";
    let tx = c.transaction().await.map_err(pg_error(at))?;
    for month in months {
        let target = What::Lost(*month).target();
        let sql = "INSERT INTO removal (what, target, asked_at, epoch, rules) VALUES ('lost', $1, $2, 0, 0) \
                   ON CONFLICT (what, target) WHERE allowed_at IS NULL DO UPDATE SET asked_at = excluded.asked_at RETURNING id";
        let row = tx.query_one(sql, &[&target, &now]).await;
        let row = row.map_err(pg_error(at))?;
        begin_again(&tx, Some(get(&row, 0, at)?)).await?;
    }
    tx.commit().await.map_err(pg_error(at))
}

/// Whether copies of lost events go now: the collect that runs began after the loss, or none runs.
pub(crate) async fn lone_copies_go(c: &impl GenericClient) -> Result<bool, Error> {
    let at = "read whether copies of lost events go";
    let sql = "SELECT EXISTS (SELECT 1 FROM removal WHERE what = 'lost' AND done_at IS NULL \
                 AND (deletes_at IS NOT NULL OR rules <= (SELECT max(rules) FROM collect_start)))";
    get(&c.query_one(sql, &[]).await.map_err(pg_error(at))?, 0, at)
}

/// The copies of lost events go from now on, under a number of their own: the counts can have gone past the one of before.
pub(crate) async fn takes(c: &impl GenericClient, id: i32, now: SystemTime) -> Result<(), Error> {
    let sql = "WITH raised AS (UPDATE rules_version SET version = version + 1 WHERE id = 1 RETURNING version) \
               UPDATE removal SET deletes_at = $2, rules = raised.version FROM raised WHERE id = $1 AND deletes_at IS NULL";
    let done = c.execute(sql, &[&id, &now]).await;
    done.map(drop)
        .map_err(pg_error("write that the copies of lost events go"))
}

/// Begins removals again, in a transaction of the caller: `id`, or with `None` each one that stands. Something of them came
/// in again: it was on its way, or a copy brought it back. Each gets a number of its own for what it takes now, as the
/// counting can have gone past the old one.
pub(crate) async fn begin_again(tx: &impl GenericClient, id: Option<i32>) -> Result<(), Error> {
    let at = "begin a removal again";
    hold_numbers(tx, at).await?;
    let sql = format!(
        "WITH again AS (SELECT id, row_number() OVER (ORDER BY id) AS n FROM removal \
                        WHERE allowed_at IS NULL AND id = coalesce($1, id)), \
              raised AS (UPDATE rules_version SET version = version + (SELECT count(*) FROM again) WHERE id = 1 \
                         RETURNING version) \
         UPDATE removal AS r SET done_at = NULL, deletes_at = NULL, copies_gone_at = NULL, epoch = {HIGHEST}, \
           rules = raised.version + 1 - again.n FROM again, raised WHERE r.id = again.id"
    );
    let done = tx.execute(&sql, &[&id]).await;
    done.map(drop).map_err(pg_error(at))
}

/// Writes that the copies of an import are gone: who begins to judge from this version on, or under a number above this
/// epoch, calls none of their events known.
pub(crate) async fn copies_are_gone(c: &mut Client, id: i32, now: SystemTime) -> Result<(), Error> {
    let at = "write that the copies of an import are gone";
    let tx = c.transaction().await.map_err(pg_error(at))?;
    hold_numbers(&tx, at).await?;
    let rules = raise(&tx).await?;
    let sql = format!(
        "UPDATE removal SET rules = $2, epoch = {HIGHEST}, copies_gone_at = $3 WHERE id = $1"
    );
    tx.execute(&sql, &[&id, &rules, &now])
        .await
        .map_err(pg_error(at))?;
    tx.commit().await.map_err(pg_error(at))
}

/// From here to its end the tray keeps its days: what act B puts back it takes from there.
pub(crate) async fn deletes(c: &impl GenericClient, id: i32, now: SystemTime) -> Result<(), Error> {
    let sql = "UPDATE removal SET deletes_at = coalesce(deletes_at, $2) WHERE id = $1";
    let done = c.execute(sql, &[&id, &now]).await;
    done.map(drop)
        .map_err(pg_error("write that a removal deletes its events"))
}

pub(crate) async fn done(c: &impl GenericClient, id: i32, now: SystemTime) -> Result<(), Error> {
    let sql = "UPDATE removal SET copies_gone_at = coalesce(copies_gone_at, $2), done_at = $2 WHERE id = $1";
    let done = c.execute(sql, &[&id, &now]).await;
    done.map(drop)
        .map_err(pg_error("write that a removal is done"))
}

/// Takes the removal `id` back: its events may come in again. `false`: there is none that stands and is done, as one that is
/// half way goes to its end first. Copies of lost events are never taken back: no rule keeps these events out.
pub async fn allow(c: &mut Client, id: i32, now: SystemTime) -> Result<bool, Error> {
    let at = "take a removal back";
    let tx = c.transaction().await.map_err(pg_error(at))?;
    let sql = "UPDATE removal SET allowed_at = $2 WHERE id = $1 AND allowed_at IS NULL AND done_at IS NOT NULL \
               AND what <> 'lost'";
    let changed = tx.execute(sql, &[&id, &now]).await.map_err(pg_error(at))?;
    if changed > 0 {
        raise(&tx).await?;
    }
    tx.commit().await.map_err(pg_error(at))?;
    Ok(changed > 0)
}

/// Whether the import `run` is undone: it writes no more.
pub(crate) async fn is_undone(c: &impl GenericClient, run: NonZeroU16) -> Result<bool, Error> {
    let at = "read whether an import is undone";
    let sql = "SELECT EXISTS (SELECT 1 FROM removal WHERE what = 'import' AND target = $1 AND allowed_at IS NULL)";
    let target = What::Import(run).target();
    get(
        &c.query_one(sql, &[&target]).await.map_err(pg_error(at))?,
        0,
        at,
    )
}

/// The highest number under which a removal took copies out, 0 with none; `None` while one takes some, as a read can then
/// find half of it. The copies of lost events can wait for weeks, and the counts do not wait with them.
pub async fn last_taken(c: &impl GenericClient) -> Result<Option<u64>, Error> {
    let at = "read the last removal";
    let sql = "SELECT coalesce(max(rules), 0), count(*) FILTER (WHERE copies_gone_at IS NULL \
                 AND (what <> 'lost' OR deletes_at IS NOT NULL)) FROM removal";
    let row = c.query_one(sql, &[]).await.map_err(pg_error(at))?;
    let (last, at_work): (i64, i64) = (get(&row, 0, at)?, get(&row, 1, at)?);
    Ok((at_work == 0).then(|| u64::try_from(last).unwrap_or(0)))
}
