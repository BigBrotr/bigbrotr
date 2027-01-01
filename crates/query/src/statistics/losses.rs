//! The statistics of copies that are gone, and of those that an author asked to delete.

use std::collections::HashMap;

use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use bigbrotr_pages::say;
use bigbrotr_pages::shape::{COPIES, Count, Counts, NO_LONGER_FOUND, OverTime, Thing, Value};
use bigbrotr_pages::statistics::{Block, Form, One};

use super::{DELETION, EVENTS_OF, FIRST, VANISH, block, fact, months, of_kind};
use crate::ReadError;
use crate::counted::{Deleted, LostBy, Night, Sum};
use crate::reader::{Reader, whole};

/// The copies that were found in the 30 days before the end of each month to be gone.
pub(super) fn gone_over_time(day: Date, by_month: Vec<(u32, u64)>) -> OverTime {
    months(day, NO_LONGER_FOUND, by_month.into_iter())
}

pub(super) async fn no_longer_found(
    one: &mut One,
    night: &Night,
    urls: &[(u32, String)],
    db: Reader<'_>,
) -> Result<(), ReadError> {
    let lost = night.lost_30_days(None, db).await?;
    let by_relay = night.lost_by(LostBy::Relay, db).await?;
    let by_kind = night.lost_by(LostBy::Kind, db).await?;
    let events = Sum::of(&night.cells(db).await?.kinds());
    let number = |n: u64| Some(num::float(n));
    one.facts = vec![
        fact(Count::new("in_30_days", "In 30 days"), number(lost.all())),
        fact(
            Count::new("found_again", "Found again").note("in the same 30 days"),
            number(lost.found_again()),
        ),
        fact(
            Count::new("on_no_relay", "On no relay").note("events, all time"),
            number(events.events.saturating_sub(events.found)),
        ),
    ];
    let by_month = night.lost_by_month(db).await?;
    one.over_time = Some(gone_over_time(night.day(), by_month));
    let urls: HashMap<u32, &String> = urls.iter().map(|(id, url)| (*id, url)).collect();
    let relay = |id: u32| Some(Thing::Relay((*urls.get(&id)?).clone()));
    one.blocks = vec![
        block(
            "reasons",
            "What else is known",
            "30 days. A copy can be in more than one row, or in none.",
            Form::Counts("Of the event", lost.reasons()),
        ),
        block(
            "relays",
            "By relay",
            "30 days.",
            Form::Counts("Relay", gone(&by_relay, relay)),
        ),
        block(
            "by-kind",
            "By kind",
            "30 days.",
            Form::Counts("Kind", gone(&by_kind, kind)),
        ),
    ];
    Ok(())
}

fn kind(of: u32) -> Option<Thing> {
    u16::try_from(of).ok().map(Thing::Kind)
}

/// The first rows of `all`.
fn gone(all: &[(u32, u64)], thing: impl Fn(u32) -> Option<Thing>) -> Counts {
    let rows = all.iter();
    let rows = rows.filter_map(|(of, n)| Some((thing(*of)?, vec![Value::from(*n)])));
    let sum = all.iter().map(|(_, n)| n).sum();
    Counts::first(vec![COPIES], rows.take(FIRST).collect(), whole(all.len())).of(sum)
}

const STILL_FOUND: Count = Count::new("still_found", "Still found");

pub(super) async fn deletion_requests(
    one: &mut One,
    night: &Night,
    urls: &[(u32, String)],
    db: Reader<'_>,
) -> Result<(), ReadError> {
    let vanish = Count::new("requests_to_vanish", "Requests to vanish");
    let kinds = [(DELETION, EVENTS_OF.0), (VANISH, vanish)];
    of_kind(one, night.day(), night.cells(db).await?, &kinds);
    let (note, by_relay, by_kind) = match night.asked_from() {
        Some(from) => (
            format!("30 days after the request, from {} on.", say::day(from)),
            Some(night.deletions(LostBy::Relay, None, db).await?),
            Some(night.deletions(LostBy::Kind, None, db).await?),
        ),
        None => {
            // the night after that day counts it
            let first = Date::from_days(night.first_day().days() + 31);
            let first = say::day(first);
            let note = format!("They are looked at 30 days after the request: first on {first}.");
            (note, None, None)
        }
    };
    let sum = |of: fn(&Deleted) -> u64| {
        let all = by_relay.as_ref();
        all.map(|all| num::float(all.iter().map(of).sum()))
    };
    let copies = Count::new("copies", "Copies of the events that they name");
    one.facts.extend([
        fact(copies, sum(|one| one.copies)),
        fact(
            STILL_FOUND.note("of these copies, 30 days later"),
            sum(|one| one.held),
        ),
    ]);
    let urls: HashMap<u32, &String> = urls.iter().map(|(id, url)| (*id, url)).collect();
    let relay = |id: u32| Some(Thing::Relay((*urls.get(&id)?).clone()));
    for (id, name, head, form) in [
        (
            "relays",
            "By relay",
            "Relay",
            by_relay.map(|all| named(&all, relay)),
        ),
        (
            "by-kind",
            "By kind",
            "Kind",
            by_kind.map(|all| named(&all, kind)),
        ),
    ] {
        let form = form.map(|counts| Form::Counts(head, counts));
        one.blocks.push(Block {
            note: note.clone().into(),
            ..block(id, name, "", form)
        });
    }
    Ok(())
}

fn named(all: &[Deleted], thing: impl Fn(u32) -> Option<Thing>) -> Counts {
    let row = |one: &Deleted| {
        let share = num::float(one.held) / num::float(one.copies.max(1));
        let values = vec![one.copies.into(), one.held.into(), share.into()];
        Some((thing(one.of)?, values))
    };
    let share = Count::share("share_still_found", "Share");
    let rows = all.iter().filter_map(row).take(FIRST).collect();
    Counts::first(vec![COPIES, STILL_FOUND, share], rows, whole(all.len()))
}
