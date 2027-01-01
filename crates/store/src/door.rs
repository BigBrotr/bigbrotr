//! The door: every row of the record passes it, to the tray first and then to its table, so a kill leaves a row too many in
//! the tray and never one too few. It knows the rule in force, and it takes out what a person removed (acts A and B).

use std::num::NonZeroU16;
use std::time::SystemTime;

use bigbrotr_core::keep::{Keep, Removed, Rule};
use bigbrotr_core::time::Date;
use bigbrotr_core::{PubKey, clock, unix_ms};

use crate::dedupe::fallback::Key;
use crate::pg::Again;
use crate::pg::rows::{get, keep_rule};
use crate::upkeep::Turn;
use crate::upkeep::floor::Floors;
use crate::{Error, Store, ch_error, pg_error};

/// A row of `removal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    pub id: i32,
    pub what: What,
    pub asked_at: SystemTime,
    pub deletes_at: Option<SystemTime>,
    pub done_at: Option<SystemTime>,
    pub allowed_at: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum What {
    Pubkey(PubKey),
    Event(Key),
    Import(NonZeroU16),
}

/// Where the record lost what it had (`not_read`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotRead {
    /// `created_at`, from the first to before the second.
    pub created: (u64, u64),
    pub kinds: Vec<(u16, u16)>,
    /// The readings that say nothing of it any more: those that ended from the first to before the second.
    pub ended: (SystemTime, SystemTime),
    pub why: &'static str,
}

/// What in the tray does not fit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Misfits {
    /// So many removals, which go on again.
    pub removals: u64,
    /// Rows that the rule in force does not keep.
    pub rule: bool,
}

/// The rule in force, with what was removed, and the `rules_version` that it is of.
pub async fn rule(store: &Store) -> Result<(Rule, i64), Error> {
    store
        .postgres_run(Again::Always, |pg| async move {
            // The version first: what is read after it can only be newer, and then the next look finds another version.
            let at = "read the version of the rules";
            let sql = "SELECT version FROM rules_version WHERE id = 1";
            let version = get(&pg.query_one(sql, &[]).await.map_err(pg_error(at))?, 0, at)?;
            let (keep, floors) = match keep_rule::read(pg).await? {
                Some(rule) => (rule.keep, rule.floors),
                None => (Keep::ALL, Floors::default()),
            };
            let rule = Rule::new(&keep, floors.events, floors.text, Removed::default());
            let rule = rule.map_err(|e| Error::KeepRule {
                reason: format!("{e:?}"),
            })?;
            Ok((rule, version))
        })
        .await
}

/// Every removal, the oldest first; those that are taken back too.
///
/// Not built yet (#2640): nothing writes one.
#[expect(clippy::unused_async, reason = "the door reads them from the store")]
pub async fn removals(_store: &Store) -> Result<Vec<Removal>, Error> {
    Ok(Vec::new())
}

/// Goes on with a removal that has no `done_at` (acts A and B).
///
/// Not built yet (#2640).
#[expect(clippy::unused_async, reason = "the door deletes in the store")]
pub async fn remove(_store: &Store, _removal: &Removal) -> Result<Turn, Error> {
    Ok(Turn::Done)
}

/// Asks the tray what does not fit `rule`. A removal that has something there loses its `done_at`.
///
/// Not built yet (#2640): nothing writes the tray.
#[expect(clippy::unused_async, reason = "the door asks the tray")]
pub async fn misfits(_store: &Store, _rule: &Rule) -> Result<Misfits, Error> {
    Ok(Misfits::default())
}

/// The days of the tray that are over, the oldest first: no insert can write there any more.
///
/// Not built yet (#2640): nothing writes the tray.
#[expect(clippy::unused_async, reason = "the door asks the tray")]
pub async fn days(_store: &Store) -> Result<Vec<Date>, Error> {
    Ok(Vec::new())
}

/// Drops a day of the tray; `false` while something can still need it: a number that was taken before the end of the day is
/// open, or a removal deletes its events.
///
/// Not built yet (#2640): nothing writes the tray.
#[expect(clippy::unused_async, reason = "the door drops it in the store")]
pub async fn drop_day(_store: &Store, _day: Date) -> Result<bool, Error> {
    Ok(false)
}

/// Writes that the record lost something, so history reads there again. Twice the same is one.
pub async fn not_read(store: &Store, lost: &[NotRead]) -> Result<(), Error> {
    if lost.is_empty() {
        return Ok(());
    }
    let now = clock::now_ms();
    let row = |lost: &NotRead| {
        let kinds: Vec<String> = (lost.kinds.iter())
            .map(|(a, b)| format!("({a}, {b})"))
            .collect();
        let [from, to] = [lost.ended.0, lost.ended.1].map(|at| unix_ms(at).max(0));
        format!(
            "({}, {}, [{}], fromUnixTimestamp64Milli({from}), fromUnixTimestamp64Milli({to}), '{}', fromUnixTimestamp64Milli({now}))",
            lost.created.0,
            lost.created.1,
            kinds.join(", "),
            lost.why
        )
    };
    let rows: Vec<String> = lost.iter().map(row).collect();
    let sql = format!(
        "INSERT INTO not_read (created_from, created_to, kinds, ended_from, ended_to, why, at) VALUES {}",
        rows.join(", ")
    );
    (store.clickhouse().query(&sql).execute().await).map_err(ch_error("write what was lost"))?;
    store
        .postgres_run(Again::Always, |pg| async move {
            let sql = "UPDATE rules_version SET version = version + 1 WHERE id = 1";
            let done = pg.execute(sql, &[]).await;
            done.map(drop)
                .map_err(pg_error("raise the version of the rules"))
        })
        .await
}
