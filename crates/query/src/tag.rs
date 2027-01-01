//! One value of a tag, from its list (`lists`), so all of it is of now. Only the tags of one letter have lists (NIP-01); what
//! the record does not count of another one is no data.

use bigbrotr_core::clock;
use bigbrotr_core::doc::Sought;
use bigbrotr_core::filter::Filter;
use bigbrotr_core::num;
use bigbrotr_core::time::Date;
use bigbrotr_pages::shape::{EVENTS, Moved};
use bigbrotr_pages::tag::Value;
use bigbrotr_pages::things::Names;
use clickhouse::Row;
use serde::Deserialize;

use crate::counted::{Number, Sum, kinds_of, over_months, summed};
use crate::reader::Reader;
use crate::relay::standing::seconds;
use crate::{Budget, Query, ReadError, RowCount};

const MONTH: u64 = 30 * 86_400;
const LATEST: usize = 10;

/// The events of a kind that say one month as their time.
#[derive(Clone, Copy, Debug, Row, Deserialize)]
struct OfKind {
    kind: u16,
    month: u32,
    events: u64,
    first: u64,
    /// In the last 30 days, and in the 30 days before.
    new: u64,
    before: u64,
}

impl Query {
    pub async fn tag_value(
        &self,
        tag: &str,
        value: &str,
        budget: Budget,
    ) -> Result<Value, ReadError> {
        let db = Reader::new(self, Sought::Event, budget);
        let read = Box::pin(self.value_in(tag, value, db));
        RowCount::measured(budget.max_rows_to_read, read).await.0
    }

    async fn value_in(&self, tag: &str, value: &str, db: Reader<'_>) -> Result<Value, ReadError> {
        let now = seconds(clock::now_ms());
        let mut answer = Value {
            as_of: now,
            tag: tag.to_owned(),
            value: value.to_owned(),
            names: Names::new(),
            events: None,
            first_event: None,
            in_30_days: None,
            pubkeys_in_30_days: None,
            of_first_10_pubkeys: None,
            // not counted yet
            copies_per_event: None,
            on_one_relay_only: None,
            also_written: None,
            events_by_month: None,
            latest: None,
            kinds: None,
            together_with: None,
            relays: None,
        };
        if !is_listed(tag) {
            return Ok(answer);
        }
        let of = Filter {
            tags: tag
                .chars()
                .map(|tag| (tag, vec![value.to_owned()]))
                .collect(),
            ..Filter::default()
        };
        let latest = self.newest_events(&of, LATEST, &mut answer.names, db).await;
        answer.latest = latest;
        let list = format!(
            "SELECT DISTINCT created_at, kind, pk4, id4 FROM bigbrotr.lists WHERE name = '{tag}' AND value = unhex('{}')",
            hex::encode(value)
        );
        let (since, before) = (now.saturating_sub(MONTH), now.saturating_sub(2 * MONTH));
        let sql = format!(
            "SELECT kind, toUInt32(toYYYYMM(toDateTime(least(created_at, 4294967295), 'UTC'))) AS month, count() AS events, \
                    min(created_at) AS first, countIf(created_at > {since} AND created_at <= {now}) AS new, \
                    countIf(created_at > {before} AND created_at <= {since}) AS before \
             FROM ({list}) GROUP BY kind, month"
        );
        let kinds =
            db.part(|db| async move { db.rows::<OfKind>("events with the value", &sql).await });
        let Some(kinds) = kinds.await else {
            return Ok(answer);
        };
        // the start of a pubkey is enough to tell some thousands from each other
        let sql = format!(
            "SELECT count(), sumIf(n, place <= 10), sum(n) FROM (\
               SELECT count() AS n, row_number() OVER (ORDER BY count() DESC) AS place FROM ({list} AND created_at > {since} \
                 AND created_at <= {now}) GROUP BY pk4)"
        );
        let pubkeys = db.part(|db| async move {
            db.rows::<(u64, u64, u64)>("pubkeys with the value", &sql)
                .await
        });
        let pubkeys = pubkeys.await.and_then(|rows| rows.first().copied());

        let sum = |of: fn(&OfKind) -> u64| kinds.iter().map(of).sum::<u64>();
        answer.events = Some(sum(|one| one.events));
        answer.first_event = kinds.iter().map(|one| one.first).min();
        answer.in_30_days = Some(Moved::new(
            num::float(sum(|one| one.new)),
            num::float(sum(|one| one.before)),
        ));
        answer.kinds = Some(kinds_of(&new_by_kind(&kinds)));
        if let Some((pubkeys, first, all)) = pubkeys {
            answer.pubkeys_in_30_days = Some(pubkeys);
            answer.of_first_10_pubkeys = (all > 0).then(|| num::float(first) / num::float(all));
        }
        let events: Number = |sum| Some(num::float(sum.events));
        let today = Date::from_days(i64::try_from(now / 86_400).unwrap_or(0));
        let months = summed(kinds.iter().map(|one| (one.month, one.events)));
        answer.events_by_month = Some(over_months(today, &months, &[(EVENTS, events)]));
        Ok(answer)
    }
}

/// Whether the tag has lists: one letter.
fn is_listed(tag: &str) -> bool {
    matches!(tag.as_bytes(), [letter] if letter.is_ascii_alphabetic())
}

/// The kinds of the last 30 days, the most events first.
fn new_by_kind(kinds: &[OfKind]) -> Vec<Sum> {
    let mut all = summed(
        kinds
            .iter()
            .filter(|one| one.new > 0)
            .map(|one| (one.kind.into(), one.new)),
    );
    all.sort_by_key(|sum| std::cmp::Reverse(sum.events));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    // A tag goes into the statement as it is, so only a letter does.
    #[test]
    fn a_tag_of_one_letter_has_lists() {
        for (tag, is) in [
            ("t", true),
            ("P", true),
            ("client", false),
            ("'", false),
            ("", false),
            ("é", false),
        ] {
            assert_eq!(is_listed(tag), is, "{tag}");
        }
    }

    #[test]
    fn the_kinds_are_those_of_the_last_days() {
        let of = |kind, events, new| OfKind {
            kind,
            month: 202_612,
            events,
            first: 1,
            new,
            before: 0,
        };
        let kinds = new_by_kind(&[of(1, 9, 1), of(7, 3, 3), of(6, 5, 0), of(1, 2, 1)]);
        let kinds: Vec<(u32, u64)> = kinds.iter().map(|sum| (sum.of, sum.events)).collect();
        assert_eq!(kinds, [(7, 3), (1, 2)]);
    }
}
