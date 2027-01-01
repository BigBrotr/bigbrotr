//! What `bigbrotr.status/1` reads of the worker in the status row, made from what it says of itself (`told`). It goes with
//! that document.

use bigbrotr_core::doc::{JobWait, KeepNext, NextJob, SpaceWait};
use bigbrotr_core::keep::{Events, Since};
use bigbrotr_query::status::{KEEP, WAITING, WAITS_FOR_SPACE};
use bigbrotr_store::upkeep::Waits;
use bigbrotr_store::upkeep::told::{Kept, Told};
use serde_json::{Map, Value, json};

use crate::settings::size;

pub(super) fn write(told: &Told, next: &[NextJob], fields: &mut Map<String, Value>) {
    fields.insert("next".into(), json!(next));
    fields.insert(WAITING.into(), json!(waiting(told)));
    fields.insert(WAITS_FOR_SPACE.into(), json!(space(told)));
    fields.insert(KEEP.into(), json!(told.kept.as_ref().and_then(keep)));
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

fn keep(kept: &Kept) -> Option<KeepNext> {
    let (month, day) = kept.next?;
    let keep = match kept.in_force.events {
        Events::Since(Since::Months(n)) => format!("{n} months"),
        Events::Size(bytes) => size::text(bytes),
        Events::Since(_) | Events::New => return None,
    };
    Some(KeepNext {
        month: bigbrotr_store::partition::name(month),
        at_ms: day.start_ms(),
        keep,
    })
}
