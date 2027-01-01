//! The rule in force (`keep_rule`): the first start takes it from the file, a wish of the file that takes something away
//! waits in the row for the yes, and each night the floors rise with the day or with the size of the disk. What the rule
//! takes from the record is the work of `fit`.

use std::time::SystemTime;

use bigbrotr_core::keep::{Events, Keep, Rule};
use bigbrotr_core::policy::PolicyError;
use bigbrotr_core::time::{Date, Partition};
use bigbrotr_core::unix_ms;
use sha2::{Digest, Sha256};

use crate::disk::{self, DiskFreeMin, PartitionSize};
use crate::door;
use crate::ops::PER_PARTITION;
use crate::partition::{FROM_2040, OF_STANDING, place};
use crate::pg::Again;
use crate::pg::rows::keep_rule::{self, InForce, Wish};
use crate::upkeep::fit::Misfit;
use crate::upkeep::floor::{self, Falls, Floors};
use crate::upkeep::wish::{self, Takes};
use crate::{Error, Store, ch_error};

const DAY_MS: i64 = 86_400_000;

/// What the file changed (`take`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    /// It is the rule in force.
    Same,
    /// It takes nothing away, so it is in force from now on.
    InForce,
    /// It waits for the yes: what it takes, and the floors that it has now.
    Waits(Wish, Takes, Floors),
}

/// What a person sees of `[keep]` before the yes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub in_force: InForce,
    /// The oldest month that goes next, and on which day at the earliest. With a size only once it was said.
    pub next: Option<(Partition, Date)>,
    pub taken: Taken,
    /// What the wish takes out of the record; `None`: none waits.
    pub goes: Option<Goes>,
    /// `None`: the file gives the record no size.
    pub at_size: Option<AtSize>,
}

/// What the size in the file comes to on this disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtSize {
    /// The record stays so many bytes above it, once every month that may go for a size is gone.
    pub above: u64,
    /// The free space once the record has reached it, and the one at which history stops: with less, no month ever goes.
    pub free: u64,
    pub history_stops: u64,
}

/// What a rule would take out of the record, were it in force now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Goes {
    /// The months that go whole, the oldest first.
    pub months: Vec<OldMonth>,
    /// So many events of other months go, by their kind or as kinds of no age.
    pub events: u64,
    /// So many lose their text, of so many bytes as it came in.
    pub texts: u64,
    pub text_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OldMonth {
    pub month: Partition,
    pub events: u64,
    /// On the disk, with its copies and its share of the indexes.
    pub bytes: u64,
}

/// What the size of the record is measured on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    /// The bytes of every table but the tray.
    pub used: u64,
    /// The months that hold events, by time, each with its bytes and its share of the indexes.
    pub months: Vec<(Partition, u64)>,
    /// The newest months that events reached while they ran or later, the newest first.
    pub reached: Vec<Partition>,
}

/// The rule in force; `None`: no role has started yet with a file.
pub async fn read(store: &Store) -> Result<Option<InForce>, Error> {
    store.postgres_run(Again::Always, keep_rule::read).await
}

/// Takes `file` at a start of a role that reads `[keep]`, before the role stores or removes anything.
pub async fn take(store: &Store, file: &Keep, now: SystemTime) -> Result<Taken, Error> {
    let pg = store.postgres();
    loop {
        let Some(old) = read(store).await? else {
            // A record that has events without a rule kept them all.
            let (rule, floors) = match began(store).await? {
                None => (
                    file,
                    floors_of(store, file, &Sizes::read(store).await?, now).await?,
                ),
                Some(_) => (&Keep::ALL, Floors::default()),
            };
            keep_rule::first(pg, rule, floors).await?;
            continue;
        };
        if old.keep == *file {
            if old.wish.is_some() {
                // The person took the wish back.
                keep_rule::wishes(pg, &old.keep, None).await?;
            }
            return Ok(Taken::Same);
        }
        let sizes = Sizes::read(store).await?;
        let floors = floors_of(store, file, &sizes, now).await?;
        let of_today = old.floors.on(&old.keep, sizes.day(now));
        let takes = wish::takes((&old.keep, of_today), (file, floors)).map_err(refused)?;
        let wish = Wish {
            keep: file.clone(),
            code: code(&old.keep, file),
        };
        let waits = old.wish.as_ref() == Some(&wish)
            || keep_rule::wishes(pg, &old.keep, Some(&wish)).await?;
        if waits && !takes.is_nothing() {
            return Ok(Taken::Waits(wish, takes, floors));
        }
        if waits
            && keep_rule::yes(
                pg,
                &wish.code,
                floors,
                &door::made_again(),
                &door::indexes_again(),
            )
            .await?
        {
            return Ok(Taken::InForce);
        }
        // Another role took the same file meanwhile.
    }
}

/// The same as `take`, with what a person wants to know before the yes. It reads the kind and the time of every event.
pub async fn see(
    store: &Store,
    file: &Keep,
    min: DiskFreeMin,
    now: SystemTime,
) -> Result<Seen, Error> {
    let taken = take(store, file, now).await?;
    let in_force = read(store).await?.ok_or_else(|| Error::KeepRule {
        reason: "it is gone".to_owned(),
    })?;
    let sizes = Sizes::read(store).await?;
    let goes = match &taken {
        Taken::Waits(wish, _, floors) => {
            let rule = wish::of((&wish.keep, *floors)).map_err(refused)?;
            Some(goes(store, &rule, &sizes).await?)
        }
        Taken::Same | Taken::InForce => None,
    };
    let at_size = match file.events {
        Events::Size(size) => {
            let (volume, partitions) = (disk::volume(store).await?, disk::partitions(store).await?);
            let guards = disk::thresholds(min.value(volume, &partitions));
            Some(sizes.at(size, volume.free, guards.history, day_of(now)))
        }
        Events::Since(_) | Events::New => None,
    };
    Ok(Seen {
        at_size,
        next: next(&in_force, &sizes.months),
        in_force,
        taken,
        goes,
    })
}

/// The wish with `code` is in force from now on; `false`: no wish has this code any more.
pub async fn yes(store: &Store, code: &str, now: SystemTime) -> Result<bool, Error> {
    let Some(wish) = read(store).await?.and_then(|rule| rule.wish) else {
        return Ok(false);
    };
    let floors = floors_of(store, &wish.keep, &Sizes::read(store).await?, now).await?;
    // The code is compared where it counts: another role can have taken another file since.
    keep_rule::yes(
        store.postgres(),
        code,
        floors,
        &door::made_again(),
        &door::indexes_again(),
    )
    .await
}

/// The floors that `keep` has when it comes into force at `now`: of a size what the record has to give up at once, as the
/// person saw it all before the yes.
async fn floors_of(
    store: &Store,
    keep: &Keep,
    sizes: &Sizes,
    now: SystemTime,
) -> Result<Floors, Error> {
    let events = match keep.events {
        Events::Since(_) => 0,
        Events::New => began(store).await?.unwrap_or_else(|| start_of(day_of(now))),
        Events::Size(size) => {
            let old = floor::may_go(&sizes.months, &sizes.reached, day_of(now));
            floor::to_fit(size, sizes.used, old).map_or(0, after)
        }
    };
    Ok(Floors { events, text: 0 }.on(keep, sizes.day(now)))
}

/// The first second of the day on which this installation first read a relay; `None`: it never did.
async fn began(store: &Store) -> Result<Option<u64>, Error> {
    let read = store
        .clickhouse()
        .query("SELECT toUInt64(minOrNull(insert_day)) * 86400 FROM readings");
    read.fetch_one::<Option<u64>>()
        .await
        .map_err(ch_error("read when the record began"))
}

/// What the rule in force asks for at `now`: its floors rise with the day, and for a size it says the months that go next
/// and a day later rises over them. `sizes`: those of now. `None`: there is no rule yet. Done twice, it is done once.
pub async fn night(store: &Store, sizes: &Sizes, now: SystemTime) -> Result<Option<Falls>, Error> {
    let Some(rule) = read(store).await? else {
        return Ok(None);
    };
    let mut floors = rule.floors.on(&rule.keep, sizes.day(now));
    let falls = match rule.keep.events {
        Events::Size(size) => {
            let old = floor::may_go(&sizes.months, &sizes.reached, day_of(now));
            floor::by_size(size, sizes.used, old, rule.said, unix_ms(now))
        }
        Events::Since(_) | Events::New => Falls::Nothing,
    };
    let said = match falls {
        Falls::Later(said) => Some(said),
        Falls::Now(to) => {
            floors.events = floors.events.max(after(to));
            None
        }
        Falls::Nothing | Falls::Stays(_) => None,
    };
    if (floors, said) != (rule.floors, rule.said) {
        keep_rule::night(store.postgres(), &rule.keep, floors, said).await?;
    }
    Ok(Some(falls))
}

/// The oldest of `months` that the rule still keeps and takes next, and the first day on which it can.
pub fn next(rule: &InForce, months: &[(Partition, u64)]) -> Option<(Partition, Date)> {
    let kept = |month: &Partition| {
        *month.seconds().end() >= rule.floors.events && month.value() != FROM_2040
    };
    let oldest = months.iter().map(|(month, _)| *month).find(kept)?;
    let day = match rule.said {
        Some(said) => Date::from_days(said.goes_ms().div_euclid(DAY_MS)),
        None => floor::goes_on(rule.keep.events, oldest)?,
    };
    Some((oldest, day))
}

/// What `rule` takes out of the record as it is.
async fn goes(store: &Store, rule: &Rule, sizes: &Sizes) -> Result<Goes, Error> {
    let at = || ch_error("count what the rule takes");
    let misfit = Misfit::of(rule);
    let gone = misfit.gone.as_deref().unwrap_or("0");
    let sql = format!(
        "SELECT _partition_id, count(), countIf({gone}) AS gone FROM events FINAL GROUP BY _partition_id HAVING gone > 0 {PER_PARTITION}"
    );
    let rows = store.clickhouse().query(&sql);
    let rows: Vec<(String, u64, u64)> = rows.fetch_all().await.map_err(at())?;
    let mut goes = Goes::default();
    for (id, all, gone) in rows {
        let month = id.parse().ok().filter(|m| *m != OF_STANDING);
        let month = month
            .and_then(Partition::new)
            .filter(|m| rule.takes_month(*m));
        match month {
            Some(month) => goes.months.push(OldMonth {
                month,
                events: all,
                bytes: (sizes.months.iter().find(|(m, _)| *m == month)).map_or(0, |(_, b)| *b),
            }),
            None => goes.events += gone,
        }
    }
    goes.months.sort_by_key(|m| m.month.start());
    if let Some(bare) = &misfit.bare {
        let sql = format!(
            "SELECT count(), sum(toUInt64(content_len)) FROM events FINAL WHERE content != '' AND {bare} {PER_PARTITION}"
        );
        let texts = store.clickhouse().query(&sql).fetch_one().await;
        (goes.texts, goes.text_bytes) = texts.map_err(at())?;
    }
    Ok(goes)
}

fn refused(e: PolicyError) -> Error {
    Error::KeepRule {
        reason: format!("{e:?}"),
    }
}

/// The first second after `month`.
fn after(month: Partition) -> u64 {
    month.seconds().end().saturating_add(1)
}

fn start_of(day: Date) -> u64 {
    u64::try_from(day.start_ms() / 1_000).unwrap_or(0)
}

fn day_of(now: SystemTime) -> Date {
    Date::from_days(unix_ms(now).div_euclid(DAY_MS))
}

/// The same for the same change, and another one for any other: what a person saw is what the yes is for.
fn code(rule: &Keep, wish: &Keep) -> String {
    let hash = Sha256::digest(format!(
        "{}\n{}",
        keep_rule::text(rule),
        keep_rule::text(wish)
    ));
    hex::encode(&hash[..4])
}

impl Sizes {
    pub async fn read(store: &Store) -> Result<Sizes, Error> {
        let partitions = disk::partitions(store).await?;
        let months = months(&partitions);
        Ok(Sizes {
            used: used(&partitions),
            reached: reached(store, &months).await?,
            months,
        })
    }

    /// The record at `size` on the day `today`, on a disk with `free` bytes where history stops at `history_stops`.
    fn at(&self, size: u64, free: u64, history_stops: u64, today: Date) -> AtSize {
        let old = floor::may_go(&self.months, &self.reached, today);
        let goes: u64 = old.iter().map(|(_, bytes)| bytes).sum();
        AtSize {
            above: self.used.saturating_sub(size.saturating_add(goes)),
            free: free.saturating_add(self.used).saturating_sub(size),
            history_stops,
        }
    }

    /// The day from which a time counts back (`floor::counts_from`).
    pub fn day(&self, now: SystemTime) -> Date {
        floor::counts_from(day_of(now), self.reached.first().copied())
    }
}

/// The bytes that a size in the rule counts: every table but the tray, which a target that is away can fill.
pub fn used(partitions: &[PartitionSize]) -> u64 {
    let is_tray = |p: &&PartitionSize| p.table.starts_with("tray_");
    let tray: u64 = partitions.iter().filter(is_tray).map(|p| p.bytes).sum();
    disk::table_bytes(partitions).saturating_sub(tray)
}

/// `Sizes::months` of `partitions`. The rows of an index go with their month, so each month has a share
/// of the indexes, by its events.
fn months(partitions: &[PartitionSize]) -> Vec<(Partition, u64)> {
    let events = || partitions.iter().filter(|p| p.table == "events");
    let all: u64 = events().map(|p| p.rows).sum();
    let indexes: u64 = partitions
        .iter()
        .filter(|p| (super::fit::INDEXES.iter()).any(|(index, ..)| *index == p.table))
        .map(|p| p.bytes)
        .sum();
    let of_record = |value: &str| -> u64 {
        let of = partitions.iter().filter(|p| {
            ["events", "copy_changes"].contains(&p.table.as_str()) && p.partition == value
        });
        of.map(|p| p.bytes).sum()
    };
    let mut months: Vec<(Partition, u64)> = events()
        .filter_map(|p| {
            let value: u32 = p.partition.parse().ok()?;
            let month = Partition::new(value).filter(|_| value != OF_STANDING)?;
            let share = u128::from(indexes) * u128::from(p.rows) / u128::from(all.max(1));
            let share = u64::try_from(share).unwrap_or(u64::MAX);
            Some((month, of_record(&p.partition).saturating_add(share)))
        })
        .collect();
    months.sort_by_key(|(month, _)| place(month.value()));
    months
}

/// The newest of `months` of which an event came in while the month ran or later, the newest first. Anyone can write an
/// event with a date in the future; alone in its month it moves nothing.
async fn reached(store: &Store, months: &[(Partition, u64)]) -> Result<Vec<Partition>, Error> {
    let mut reached = Vec::new();
    for (month, _) in months.iter().rev().filter(|(m, _)| m.value() != FROM_2040) {
        let sql = "SELECT 1 FROM events WHERE _partition_id = ? AND insert_day >= ? LIMIT 1";
        let found: Option<u8> = store
            .clickhouse()
            .query(sql)
            .bind(month.value().to_string())
            .bind(month.start() / 86_400)
            .fetch_optional()
            .await
            .map_err(ch_error("read which months the record reached"))?;
        reached.extend(found.map(|_| *month));
        if reached.len() == floor::NEWEST {
            break;
        }
    }
    Ok(reached)
}

#[cfg(test)]
mod tests;
