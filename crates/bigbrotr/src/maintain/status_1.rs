//! What `bigbrotr.status/1` reads of the worker in the status row, made from what it says of itself (`told`). It goes with
//! that document.

use bigbrotr_core::doc::{JobWait, KeepNext, NextJob, SpaceWait};
use bigbrotr_core::keep::{Events, Since};
use bigbrotr_query::status::{KEEP, WAITING, WAITS_FOR_SPACE};
use bigbrotr_store::upkeep::Waits;
use bigbrotr_store::upkeep::told::{Kept, Told};
use serde_json::{Map, Value, json};

use crate::settings::size;

/// `night`: when one begins, after midnight UTC, and the time of now.
pub(super) fn write(
    told: &Told,
    next: &[NextJob],
    night: (i64, i64),
    fields: &mut Map<String, Value>,
) {
    fields.insert("next".into(), json!(next));
    fields.insert(WAITING.into(), json!(waiting(told)));
    fields.insert(WAITS_FOR_SPACE.into(), json!(space(told)));
    let keep = told.kept.as_ref().and_then(|kept| keep(kept, night));
    fields.insert(KEEP.into(), json!(keep));
}

/// The lines that do not run now, the first one first.
pub(super) fn next(told: &Told) -> Vec<NextJob> {
    let lines = told.lines.iter().filter(|line| !line.runs);
    let next = lines.filter_map(|line| {
        Some(NextJob {
            job: line.name.clone(),
            at_ms: line.due_ms?,
        })
    });
    let mut next: Vec<NextJob> = next.collect();
    next.sort_by_key(|n| n.at_ms);
    next
}

fn waiting(told: &Told) -> Vec<JobWait> {
    let waits = told.lines.iter().filter_map(|line| {
        let of = match line.waits.as_ref()? {
            Waits::Room(_) => return None,
            Waits::Live => "live",
            Waits::Engine => "the merges of ClickHouse",
            Waits::Counts => "the counts",
            Waits::Writers(_) => "the open writes",
            Waits::CollectStart => "the next start of collect",
            Waits::Undo => "the import that is undone",
            Waits::Mend => "the mend of a month that lost a part",
            Waits::Target(_) => "the target of the backups",
            Waits::Other => "another process",
        };
        Some(JobWait {
            job: line.name.clone(),
            of: of.to_owned(),
        })
    });
    let asks = told.kept.as_ref().is_some_and(|kept| kept.wish.is_some());
    let keep = asks.then(|| JobWait {
        job: "[keep]".to_owned(),
        of: crate::keep::YES.to_owned(),
    });
    waits.chain(keep).collect()
}

fn space(told: &Told) -> Option<SpaceWait> {
    told.lines.iter().find_map(|line| match line.waits {
        Some(Waits::Room(missing)) if missing > 0 => Some(SpaceWait {
            table: line.name.clone(),
            missing_free_bytes: missing,
        }),
        _ => None,
    })
}

/// The month that goes next, and the night in which it does. A night that has begun and still has the month before it takes
/// none: the record has reached no later month, and nobody knows when it will.
fn keep(kept: &Kept, (quiet_ms, now_ms): (i64, i64)) -> Option<KeepNext> {
    let (month, day) = kept.next?;
    let at_ms = day.start_ms() + quiet_ms;
    if at_ms <= now_ms {
        return None;
    }
    let keep = match kept.in_force.events {
        Events::Since(Since::Months(n)) => format!("{n} months"),
        Events::Size(bytes) => size::text(bytes),
        Events::Since(_) | Events::New => return None,
    };
    Some(KeepNext {
        month: bigbrotr_store::partition::name(month),
        at_ms,
        keep,
    })
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::keep::Keep;
    use bigbrotr_core::time::Date;
    use bigbrotr_store::upkeep::floor::Floors;

    use super::*;

    /// A month goes in the first night on or after its day. Once that night has begun, and the month is still there, no
    /// time is said.
    #[test]
    fn a_month_goes_in_its_night() {
        let day = Date::from_days(20_819); // 2027-01-01
        let kept = Kept {
            in_force: Keep {
                events: Events::Since(Since::Months(12)),
                ..Keep::ALL
            },
            floors: Floors::default(),
            wish: None,
            next: Some((202_512, day)),
            above: 0,
        };
        const QUIET: i64 = 3 * 3_600_000;
        let night = day.start_ms() + QUIET;
        let said = |now_ms| keep(&kept, (QUIET, now_ms));
        for now_ms in [day.start_ms() - 86_400_000, day.start_ms(), night - 1] {
            let said = said(now_ms).unwrap();
            assert_eq!((&*said.month, said.at_ms), ("2025-12", night));
        }
        assert!(said(night).is_none() && said(night + 86_400_000).is_none());
    }
}
