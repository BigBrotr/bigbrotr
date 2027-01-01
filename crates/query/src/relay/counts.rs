//! What the nights counted of one relay: its events by month, by kind, and by the number of other relays that have them.

use std::collections::BTreeMap;

use bigbrotr_core::num;
use bigbrotr_pages::relay::Events;
use bigbrotr_pages::shape::{Counts, EVENTS, ON_NO_OTHER, OverTime};

use crate::ReadError;
use crate::counted::{Delays, Deleted, Lost, LostBy, Night, Sum, in_steps, kinds_of, over_months};
use crate::reader::{Reader, whole};

/// The steps of the number of other relays: from, to.
const STEPS: [(u32, u32); 6] = [(0, 0), (1, 1), (2, 4), (5, 19), (20, 99), (100, u32::MAX)];

pub(super) struct Counted {
    pub(super) events: Events,
    pub(super) over_time: OverTime,
    pub(super) kinds: Counts,
    pub(super) copies: Counts,
    /// What else is known of its copies that are gone.
    pub(super) gone: Option<Counts>,
    /// Its copies that requests to delete name, and those that it still had 30 days later.
    pub(super) asked: Option<Deleted>,
}

impl Night {
    /// `None` for a relay with no event up to that night.
    pub(super) async fn relay(
        &self,
        id: u32,
        db: Reader<'_>,
    ) -> Result<Option<Counted>, ReadError> {
        let sql = |of: &str, table: &str| {
            format!(
                "SELECT toUInt32({of}) AS of, month, toUInt64(sum(events)) FROM bigbrotr.{table} \
                 WHERE relay_id = {id} AND {} GROUP BY of, month HAVING sum(events) > 0",
                self.all()
            )
        };
        let by_others: Vec<(u32, u32, u64)> = db
            .rows("copies of a relay", &sql("others", "relay_others_month"))
            .await?;
        if by_others.is_empty() {
            return Ok(None);
        }
        let by_kind: Vec<(u32, u32, u64)> = db
            .rows("kinds of a relay", &sql("kind", "relay_kind_month"))
            .await?;
        // the place of a relay needs every other one
        let all = db.part(|db| self.relays(db)).await;
        let total = by_others.iter().map(|(_, _, n)| n).sum();
        let first = db.part(|db| self.first_relays(Some(id), db)).await;
        let first = first.map(|mut all| all.remove(&id).unwrap_or_default());
        let of_all = db.part(|db| self.delays(1, None, db)).await;
        let new = db.part(|db| self.new_on(id, db)).await;
        let gone = db.part(|db| self.lost_30_days(Some(id), db)).await;
        let asked = match self.asked_from() {
            Some(_) => {
                db.part(|db| self.deletions(LostBy::Relay, Some(id), db))
                    .await
            }
            None => None,
        };
        Ok(Some(Counted {
            events: Events {
                total,
                place: all.map(|all| {
                    let more = all.values().filter(|other| other.events > total).count();
                    (whole(more) + 1, whole(all.len()))
                }),
                last_at: None,
                on_no_other_relay: Some(alone(&by_others)),
                no_longer_found: gone.as_ref().map(Lost::all),
                found_again: gone.as_ref().map(Lost::found_again),
                delay_s: first.as_ref().and_then(Delays::half_s),
                delay_of_all_s: of_all.and_then(|all| all.in_30_days.half_s()),
                first: (first.zip(new))
                    .filter(|(_, new)| *new > 0)
                    .map(|(first, new)| num::float(first.events()) / num::float(new)),
                on_other_relays: None,
            },
            over_time: over_months(
                self.day(),
                &months(&by_others),
                &[
                    (EVENTS, |one| Some(num::float(one.events))),
                    (ON_NO_OTHER, |one| Some(num::float(one.on_one))),
                ],
            ),
            kinds: kinds_of(&kinds(&by_kind)),
            copies: copies(&by_others),
            gone: gone.as_ref().map(Lost::reasons),
            // no row is no copy that a request names
            asked: asked.map(|all| all.first().copied().unwrap_or_default()),
        }))
    }
}

fn alone(by_others: &[(u32, u32, u64)]) -> u64 {
    let alone = by_others.iter().filter(|(others, _, _)| *others == 0);
    alone.map(|(_, _, n)| n).sum()
}

fn months(by_others: &[(u32, u32, u64)]) -> Vec<Sum> {
    let mut months: BTreeMap<u32, Sum> = BTreeMap::new();
    for (others, month, n) in by_others {
        let sum = months.entry(*month).or_default();
        sum.of = *month;
        sum.events += n;
        sum.on_one += if *others == 0 { *n } else { 0 };
    }
    months.into_values().collect()
}

/// The most events first.
fn kinds(by_kind: &[(u32, u32, u64)]) -> Vec<Sum> {
    let mut kinds: BTreeMap<u32, u64> = BTreeMap::new();
    for (kind, _, n) in by_kind {
        *kinds.entry(*kind).or_default() += n;
    }
    let sum = |(of, events)| Sum {
        of,
        events,
        ..Sum::default()
    };
    let mut kinds: Vec<Sum> = kinds.into_iter().map(sum).collect();
    kinds.sort_by_key(|one| (std::cmp::Reverse(one.events), one.of));
    kinds
}

fn copies(by_others: &[(u32, u32, u64)]) -> Counts {
    let all: Vec<(u32, u64)> = by_others
        .iter()
        .map(|(others, _, n)| (*others, *n))
        .collect();
    in_steps(&STEPS, &all)
}

#[cfg(test)]
mod tests {
    use bigbrotr_pages::shape::{Thing, Value};

    use super::*;

    #[test]
    fn each_event_stands_once_in_each_table() {
        // others, month, events
        let rows = [
            (0, 202_611, 5),
            (0, 202_612, 1),
            (4, 202_612, 2),
            (5, 202_612, 3),
            (700, 202_612, 4),
        ];
        let numbers = |counts: &Counts| -> Vec<u64> {
            let first = |(_, values): &(Thing, Vec<Value>)| match values[..] {
                [Value::Number(n)] => num::whole(n),
                _ => panic!("no number"),
            };
            counts.rows.iter().map(first).collect()
        };
        assert_eq!(numbers(&copies(&rows)), [6, 0, 2, 3, 0, 4]);
        let months: Vec<_> = months(&rows)
            .iter()
            .map(|one| (one.of, one.events, one.on_one))
            .collect();
        assert_eq!(months, [(202_611, 5, 5), (202_612, 10, 1)]);
        // kind, month, events: of two alike the lower number first
        let rows = [(7, 202_611, 5), (1, 202_611, 4), (1, 202_612, 1), (0, 0, 9)];
        let kinds: Vec<_> = kinds(&rows)
            .iter()
            .map(|one| (one.of, one.events))
            .collect();
        assert_eq!(kinds, [(0, 9), (1, 5), (7, 5)]);
        assert_eq!(alone(&[]), 0);
    }
}
