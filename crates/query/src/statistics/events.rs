//! The statistics of the events themselves that need more than their number: how fast they come, the zaps, the most cited.

use std::collections::HashMap;

use bigbrotr_core::doc::ProblemField;
use bigbrotr_core::filter::Filter;
use bigbrotr_core::num;
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_pages::list::List;
use bigbrotr_pages::shape::{Count, Counts, DELAY, EVENTS, Thing, Value};
use bigbrotr_pages::statistics::{Form, One};

use super::{FIRST, ZAP, block, fact, kind_of, of_kind};
use crate::counted::{Delays, Night, WAYS};
use crate::error::invalid;
use crate::reader::{Reader, whole};
use crate::stored::{Conditions, Kept, Stored};
use crate::{Query, ReadError};

/// The most bytes of the most cited events of a day.
const BYTES: u64 = 8 << 20;
const TO_SECOND: Count = Count {
    key: "delay_to_second_s",
    name: "To the second relay",
    ..DELAY
};
const TO_FIFTH: Count = Count {
    key: "delay_to_fifth_s",
    name: "To the fifth relay",
    ..DELAY
};

pub(super) async fn delay(
    one: &mut One,
    night: &Night,
    urls: &[(u32, String)],
    db: Reader<'_>,
) -> Result<(), ReadError> {
    let kind = kind_of(&one.asked)?;
    let to_first = night.delays(1, kind, db).await?;
    one.facts = vec![fact(DELAY, to_first.in_30_days.half_s())];
    for (nth, count) in [(2, TO_SECOND), (5, TO_FIFTH)] {
        let found = db.part(|db| night.delays(nth, kind, db)).await;
        let half = found.and_then(|found| found.in_30_days.half_s());
        one.facts.push(fact(count, half));
    }
    one.over_time = Some(to_first.over_time(night.day()));
    one.blocks.push(block(
        "to-first",
        "To the first relay",
        "30 days.",
        Form::Counts("After", to_first.in_30_days.counts()),
    ));
    if kind.is_none() {
        let first = night.first_relays(None, db).await?;
        one.blocks.push(block(
            "first-relays",
            "Relays that had them first",
            "30 days.",
            Form::Counts("Relay", first_relays(first, urls)),
        ));
    }
    Ok(())
}

/// The relays by the events that they gave first.
fn first_relays(all: HashMap<u32, Delays>, urls: &[(u32, String)]) -> Counts {
    let urls: HashMap<u32, &String> = urls.iter().map(|(id, url)| (*id, url)).collect();
    let events = all.values().map(Delays::events).sum();
    let mut all: Vec<(&String, Delays)> = all
        .into_iter()
        .filter_map(|(id, of)| Some((*urls.get(&id)?, of)))
        .collect();
    all.sort_by_key(|(url, of)| (std::cmp::Reverse(of.events()), *url));
    let row = |(url, of): &(&String, Delays)| {
        let half = of.half_s().map_or(Value::NoData, Value::from);
        (Thing::Relay((*url).clone()), vec![of.events().into(), half])
    };
    let rows = all.iter().take(FIRST).map(row).collect();
    Counts::first(vec![EVENTS, DELAY], rows, whole(all.len())).of(events)
}

pub(super) async fn zaps(one: &mut One, night: &Night, db: Reader<'_>) -> Result<(), ReadError> {
    let cells = night.cells(db).await?;
    of_kind(one, night.day(), cells, &[(ZAP, EVENTS)]);
    let found = night.zaps(FIRST, db).await?;
    let keys = found.by_service.rows.iter();
    let keys = keys.filter_map(|(thing, _)| match thing {
        Thing::Pubkey(key) => crate::pubkey::bytes(key),
        _ => None,
    });
    one.names.extend(db.names_beside(keys).await);
    for (id, name, note, head, counts) in [
        (
            "months",
            "By month",
            "The sats are stated in the receipts.",
            "Month",
            found.by_month,
        ),
        (
            "amounts",
            "By amount",
            "30 days. The sats are stated in the receipts.",
            "Sats",
            found.by_amount,
        ),
        (
            "targets",
            "What was zapped",
            "30 days. The sats are stated in the receipts.",
            "What",
            found.by_target,
        ),
        (
            "services",
            "Who signed the receipts",
            "30 days. The sats are stated in the receipts.",
            "Pubkey",
            found.by_service,
        ),
    ] {
        one.blocks
            .push(block(id, name, note, Form::Counts(head, counts)));
    }
    Ok(())
}

/// The way to cite that a reader chose: any of them without a choice.
fn way_of(asked: Option<&str>) -> Result<&'static str, ReadError> {
    let [any, ways @ ..] = WAYS;
    let Some(asked) = asked.filter(|asked| !asked.is_empty()) else {
        return Ok(any);
    };
    let found = ways.into_iter().find(|way| *way == asked);
    found.ok_or_else(|| {
        let reason = format!("one of {}", ways.join(", "));
        invalid(vec![ProblemField::new("cited_with", reason)])
    })
}

impl Query {
    pub(super) async fn most_cited(
        &self,
        one: &mut One,
        night: &Night,
        db: Reader<'_>,
    ) -> Result<(), ReadError> {
        let way = way_of(one.asked.get("cited_with"))?;
        let kinds: Vec<u16> = kind_of(&one.asked)?.into_iter().collect();
        let cited = night.cited(way, db).await?;
        let has_kind = !kinds.is_empty();
        let mut most = cited.first().map(|(_, n)| *n);
        let most_cited = Count::new("most_cited", "Pubkeys, the most cited event");
        one.over_time = Some(night.most_cited_over_time(way, db).await?);
        // what was cited can be an event that nobody gave us
        let ids: Vec<EventId> = cited.iter().map(|(id, _)| *id).collect();
        let of = Filter {
            kinds,
            ..Filter::default()
        };
        let of = Conditions::new(&of, Kept::Any, None);
        let found = db
            .part(|db| async move { db.by_ids::<Stored>(&ids, &of, BYTES).await })
            .await;
        let form = match found {
            Some(found) => {
                let by: HashMap<EventId, u64> = cited.into_iter().collect();
                let mut events = found.events;
                let of = |event: &Stored| by.get(&event.id).copied().unwrap_or(0);
                events.sort_by_key(|event| (std::cmp::Reverse(of(event)), event.id));
                let total = whole(events.len());
                // of what kind an event is, only the event says
                most = if has_kind {
                    events.first().map(of)
                } else {
                    most
                };
                events.truncate(FIRST);
                let keys: Vec<PubKey> = events.iter().map(|event| event.pubkey).collect();
                let pubkeys: Vec<u64> = events.iter().map(of).collect();
                one.names
                    .extend(db.names_beside(keys.iter().map(|key| key.0)).await);
                let mut rows = self.event_rows(db, events, false).await;
                for (row, n) in rows.iter_mut().zip(pubkeys) {
                    row.cited_by_pubkeys = Some(n);
                }
                Some(Form::Events(List {
                    // only the first ones of a day are counted
                    total: (!found.is_cut).then_some(total),
                    approximate: false,
                    first: 1,
                    rows,
                    next: None,
                }))
            }
            None => {
                most = most.filter(|_| !has_kind);
                None
            }
        };
        one.facts = vec![fact(most_cited, most.map(num::float))];
        one.blocks.push(bigbrotr_pages::statistics::Block {
            id: "events",
            name: "Events",
            note: "Of the last day that is counted. An event that was not found here is left out."
                .into(),
            form,
            all: None,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The way goes into a statement as the name of a column, so only a known one does.
    #[test]
    fn a_way_to_cite_is_one_of_the_list() {
        for (asked, way) in [
            (None, Some("pubkeys")),
            (Some(""), Some("pubkeys")),
            (Some("zaps"), Some("zaps")),
            (Some("pubkeys"), None),
            (Some("zaps) --"), None),
        ] {
            assert_eq!(way_of(asked).ok(), way, "{asked:?}");
        }
    }
}
