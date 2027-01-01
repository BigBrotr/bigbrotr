//! What a person is told of the copies, as values: what is saved, what would come back, and how far a restore is.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::time::Date;
use schemars::JsonSchema;
use serde::Serialize;

use super::back::begun;
use super::list::{Copy, List, Shelf, Stamp, What, folder, shelf};
use super::out::{stored, written};
use super::place::Target;
use super::plan::{self, Needs};
use crate::pg::rows::installation;
use crate::{Error, Store, count};

/// What is saved of this installation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Standing {
    /// The target, with no secret.
    pub target: String,
    /// The folder of this installation there, which `restore --of` names.
    pub installation: String,
    /// The nights that can come back, the newest first; empty: none was saved.
    pub nights: Vec<Date>,
    /// The months of the record.
    pub months: u64,
    /// How many of them have a copy of their own. The rows of the others are in those of the days, as long as `lost` is
    /// empty.
    pub saved: u64,
    /// The day of the oldest of these copies: what was removed since can still be in it.
    pub oldest: Option<Date>,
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
    // A month is saved when each of its tables is.
    let mut months: BTreeMap<u32, Option<Date>> = BTreeMap::new();
    for what in &all {
        if let What::Month(month) = what {
            let at = here.whole(*what).map(|at| at.day);
            let oldest = months.entry(month.partition).or_insert(at);
            *oldest = oldest.zip(at).map(|(a, b)| a.min(b));
        }
    }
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
        months: count(months.len()),
        saved: count(months.values().flatten().count()),
        oldest: months.values().flatten().min().copied(),
        lost,
        damaged: damaged(&here),
        files: count(files.len()),
        bytes: files.values().sum(),
        installation,
    })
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
    /// What the record took on its disk.
    pub record_bytes: Option<u64>,
    /// What is free on the disk of this one, in bytes.
    pub free: u64,
    /// What is damaged or gone, by its name at the target: a newer state, in whose place this night comes back, and what comes
    /// back only in part.
    pub damaged: Vec<String>,
}

/// The plan of a restore of the night `state`, which was asked for up to the day `to`. `files`: all of `here`, with their
/// bytes.
pub(super) fn plan(
    installation: &str,
    here: &Shelf,
    files: &BTreeMap<String, u64>,
    needs: &Needs,
    (to, state): (Option<Date>, Stamp),
    newest: &List,
    free: u64,
) -> RestorePlan {
    let all = needs.load.iter().copied().chain([(What::State, state)]);
    let bytes = all
        .flat_map(|(what, at)| {
            let below = format!("{}/", folder(installation, what, at));
            let of = files.range(below.clone()..);
            of.take_while(move |(path, _)| path.starts_with(&below))
        })
        .map(|(_, bytes)| bytes)
        .sum();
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
    RestorePlan {
        night: state.day,
        last: needs.last,
        months: count(months.len()),
        days,
        bytes,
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
