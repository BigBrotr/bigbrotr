//! What a person is told of the copies, as values: what is saved, what would come back, and how far a restore is.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::time::Date;
use bigbrotr_core::unix_ms;
use schemars::JsonSchema;
use serde::Serialize;

use super::back::begun;
use super::list::{self, Copy, List, Shelf, Stamp, What, folder, shelf};
use super::out::{now, stored, written};
use super::place::Target;
use super::plan::{self, Needs};
use crate::ops::PER_PARTITION;
use crate::pg::rows::installation::{self, Backup, Held, Restored};
use crate::{Error, Store, ch_error, count};

/// What is saved of this installation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Standing {
    /// The target, with no secret.
    pub target: String,
    /// The folder of this installation there, which `restore --of` names.
    pub installation: String,
    /// The nights that can come back, the newest first; empty: none was saved.
    pub nights: Vec<Date>,
    /// The events that are stored.
    pub events: u64,
    /// Those of them that are in the copies.
    pub held: u64,
    /// All that was stored before this time is in them, in Unix milliseconds.
    pub held_to_ms: i64,
    /// The day of the oldest copy of a month: what was removed since can still be in it.
    pub oldest: Option<Date>,
    /// What the restore brought back that made this installation; null when none did.
    pub restored: Option<Restored>,
    /// The days whose rows would not all come back now: their copy failed, and a month was not saved since.
    pub lost: Vec<Date>,
    /// What has a damaged copy and no good one, by its name at the target. It is saved again in the next night.
    pub damaged: Vec<String>,
    /// The files of this installation at the target.
    pub files: u64,
    /// Their bytes.
    pub bytes: u64,
}

pub async fn standing(store: &Store, target: &Target) -> Result<Standing, Error> {
    let installation = installation::id(store.postgres()).await?;
    let files = target.files(&installation).await?;
    let here = Shelf::of(&installation, files.keys().map(String::as_str));
    let all: BTreeSet<What> = stored(store).await?.into_keys().collect();
    let months = all.iter().filter(|what| matches!(what, What::Month(_)));
    let oldest = months.filter_map(|what| here.whole(*what)).min();
    let held = held(store, target, &installation, &here, &all).await?;
    let lost = match (plan::night(&here, None), plan::needed(&here, &all)) {
        (Some(state), from) => {
            let wrote = written(store.postgres(), Some(state.day)).await?;
            let from = from.or(wrote.first().copied()).unwrap_or(state.day);
            plan::needs(&here, state, from, &BTreeMap::new()).lost(&wrote)
        }
        (None, _) => Vec::new(),
    };
    Ok(Standing {
        target: target.shown().to_owned(),
        nights: nights_of(&here),
        events: held.events,
        held: held.held,
        held_to_ms: unix_ms(held.to),
        oldest: oldest.map(|at| at.day),
        restored: installation::restored(store.postgres()).await?,
        lost,
        damaged: damaged(&here),
        files: count(files.len()),
        bytes: files.values().sum(),
        installation,
    })
}

/// How many events the record has of each partition and each day on which they came, each event once: two who brought one have a
/// row each until a merge.
pub(super) async fn by_day(store: &Store) -> Result<Vec<(u32, Date, u64)>, Error> {
    let sql = format!(
        "SELECT toUInt32(_partition_id) AS partition, toInt64(insert_day) AS day, count() AS events FROM events FINAL \
         GROUP BY partition, day ORDER BY partition, day {PER_PARTITION}"
    );
    let all = store.job_query(&sql, "save.held")?;
    let all = all.fetch_all::<(u32, i64, u64)>().await;
    let all = all.map_err(ch_error("count the events by day"))?;
    Ok((all.into_iter())
        .map(|(partition, day, events)| (partition, Date::from_days(day), events))
        .collect())
}

/// The copy of the day `today`, which is not over, and how many of the events that are stored are in it: those of an epoch that
/// it has, as what was removed since is in the copy too.
pub(super) async fn open(
    store: &Store,
    target: &Target,
    installation: &str,
    here: &Shelf,
    today: Date,
) -> Result<Option<(Stamp, u64)>, Error> {
    let Some(at) = here.whole(What::Day(today)) else {
        return Ok(None);
    };
    let list = list::read(target, &folder(installation, What::Day(today), at)).await?;
    let Some(epoch) = list.and_then(|list| list.epoch) else {
        return Ok(None);
    };
    // In the order of the table: two who brought one event have a row each, and a day has no bound. An event that was on its way
    // at midnight is in the tray of today and came yesterday: it counts there.
    let sql = format!(
        "SELECT count() FROM (SELECT 1 FROM tray_events \
           WHERE _partition_id = '{day}' AND insert_day = {day} AND epoch <= {epoch} \
           GROUP BY kind, pk4, pubkey, created_at, id) SETTINGS optimize_aggregation_in_order = 1",
        day = today.days()
    );
    let events = store.job_query(&sql, "save.open")?.fetch_one().await;
    Ok(Some((
        at,
        events.map_err(ch_error("count the events that came today"))?,
    )))
}

/// What the copies `here` hold of the events.
async fn held(
    store: &Store,
    target: &Target,
    installation: &str,
    here: &Shelf,
    all: &BTreeSet<What>,
) -> Result<Held, Error> {
    let stored = by_day(store).await?;
    let today = now(store).await?.day;
    let open = open(store, target, installation, here, today).await?;
    let wrote = written(store.postgres(), Some(today)).await?;
    let (held, to) = plan::held(here, all, &stored, &wrote, today, open);
    Ok(Held {
        events: stored.iter().map(|(.., events)| events).sum(),
        held,
        to: to.time(),
    })
}

/// A backup has ended: nothing is due any more. Writes what the copies hold now, for `status` and `BackupLate`.
pub async fn ended(store: &Store, target: &Target) -> Result<(), Error> {
    let installation = installation::id(store.postgres()).await?;
    let here = shelf(target, &installation, None).await?;
    let all = stored(store).await?.into_keys().collect();
    let held = held(store, target, &installation, &here, &all).await?;
    let at = now(store).await?.time();
    installation::ended(store.postgres(), Backup { at, held }).await
}

/// One installation at a target, and the nights that can come back, the newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Nights {
    /// Its folder at the target.
    pub installation: String,
    /// The nights that can come back, the newest first.
    pub nights: Vec<Date>,
}

/// Every installation at `target` that has one.
pub async fn nights(target: &Target) -> Result<Vec<Nights>, Error> {
    let mut all = Vec::new();
    for installation in target.names("").await? {
        let here = shelf(target, &installation, Some(What::State)).await?;
        let nights = nights_of(&here);
        if !nights.is_empty() {
            all.push(Nights {
                installation,
                nights,
            });
        }
    }
    Ok(all)
}

/// What a restore would bring back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RestorePlan {
    /// The night that comes back.
    pub night: Date,
    /// The last day whose rows come back.
    pub last: Date,
    /// The months that are loaded.
    pub months: u64,
    /// The days that are loaded.
    pub days: u64,
    /// The bytes of the files that are loaded.
    pub bytes: u64,
    /// The events that the record had when this night was saved; null: the night does not say it.
    pub events: Option<u64>,
    /// Those of them that are in the copies.
    pub held: Option<u64>,
    /// What the record took on its disk.
    pub record_bytes: Option<u64>,
    /// What is free on the disk of this one, in bytes.
    pub free: u64,
    /// What is damaged or gone, by its name at the target: a newer state, in whose place this night comes back, and what comes
    /// back only in part.
    pub damaged: Vec<String>,
}

/// The bytes of the copies `of`, with `files` all that are at the target.
pub(super) fn bytes(
    installation: &str,
    files: &BTreeMap<String, u64>,
    of: impl Iterator<Item = (What, Stamp)>,
) -> u64 {
    of.flat_map(|(what, at)| {
        let below = format!("{}/", folder(installation, what, at));
        let of = files.range(below.clone()..);
        of.take_while(move |(path, _)| path.starts_with(&below))
    })
    .map(|(_, bytes)| bytes)
    .sum()
}

/// The plan of a restore of the night `state` with its list, which was asked for up to the day `to`. `bytes`: what is loaded.
pub(super) fn plan(
    here: &Shelf,
    needs: &Needs,
    (to, state, list): (Option<Date>, Stamp, &List),
    newest: &List,
    bytes: u64,
    free: u64,
) -> RestorePlan {
    let (mut months, mut days) = (BTreeSet::new(), 0);
    for (what, _) in &needs.load {
        match what {
            What::Month(month) => drop(months.insert(month.partition)),
            What::Day(_) => days += 1,
            What::State | What::Count(_) => {}
        }
    }
    let passed = here.copies().filter(|(what, at, copy)| {
        let is_newer = *at > state && to.is_none_or(|to| at.day <= to);
        *what == What::State && *copy == Copy::Damaged && is_newer
    });
    let passed = passed.map(|(_, at, _)| format!("{}/{at}", What::State));
    let gone = plan::gone(here, &newest.months, &BTreeMap::new());
    let gone = gone.into_iter().map(|month| month.to_string());
    let held = list.events.as_ref().map(|events| {
        let none = (BTreeSet::new(), BTreeSet::new());
        let open = here.whole(What::Day(state.day)).zip(list.open);
        plan::held(here, &none.0, events, &none.1, state.day, open).0
    });
    let events = list.events.as_ref();
    RestorePlan {
        night: state.day,
        last: needs.last,
        months: count(months.len()),
        days,
        bytes,
        events: events.map(|events| events.iter().map(|(.., n)| n).sum()),
        held,
        record_bytes: newest.disk_bytes,
        free,
        damaged: passed.chain(damaged(here)).chain(gone).collect(),
    }
}

/// How far the restore is that goes on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Restoring {
    /// The copies that are whole in the engines.
    pub done: u64,
    /// The copies that are needed.
    pub all: u64,
}

/// `None`: no restore goes on.
pub async fn restoring(store: &Store, target: &Target) -> Result<Option<Restoring>, Error> {
    let Some(begun) = begun(store.postgres()).await? else {
        return Ok(None);
    };
    let here = shelf(target, &begun.installation, None).await?;
    let left = plan::needs(&here, begun.state, begun.state.day, &begun.loaded)
        .load
        .len();
    let done = count(begun.loaded.len());
    Ok(Some(Restoring {
        done,
        all: done + count(left),
    }))
}

fn nights_of(here: &Shelf) -> Vec<Date> {
    let states = here
        .copies()
        .filter(|(what, _, copy)| *what == What::State && *copy == Copy::Whole);
    let nights: BTreeSet<Date> = states.map(|(_, at, _)| at.day).collect();
    nights.into_iter().rev().collect()
}

fn damaged(here: &Shelf) -> Vec<String> {
    let has = |what: &What, is: Copy| here.newest(*what, |_, copy| copy == is).is_some();
    let all = here
        .all()
        .filter(|what| has(what, Copy::Damaged) && !has(what, Copy::Whole));
    all.map(|what| what.to_string()).collect()
}
