//! What the nights counted of copies that are gone: those of the last 30 days with what else is known of them, and the copies of
//! events whose author asked for their deletion.

use bigbrotr_core::time::Date;
use bigbrotr_pages::shape::{COPIES, Counts, Thing};

use super::Night;
use crate::ReadError;
use crate::reader::Reader;

/// What else is known of a copy that is gone, as the count writes it and as a page says it. None of them is a proof of why.
const REASONS: [(&str, &str); 4] = [
    ("newer_version", "newer version"),
    ("deletion_requested", "deletion requested"),
    ("expired", "expired"),
    ("older_than_the_relay", "older than all that the relay has"),
];
/// Each copy that is gone, once.
const ANY: &str = "any";
const FOUND_AGAIN: &str = "found_again";

/// The copies of 30 days by the words of the count.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lost(Vec<(String, u64)>);

impl Lost {
    fn of(&self, word: &str) -> u64 {
        let found = self.0.iter().find(|(why, _)| why == word);
        found.map_or(0, |(_, copies)| *copies)
    }

    /// Copies that were found and are no more.
    pub(crate) fn all(&self) -> u64 {
        self.of(ANY)
    }

    pub(crate) fn found_again(&self) -> u64 {
        self.of(FOUND_AGAIN)
    }

    /// What else is known of them, the most first. A copy can be in more rows than one, or in none.
    pub(crate) fn reasons(&self) -> Counts {
        let row = |(why, words): &(&str, &'static str)| (Thing::Word(words), self.of(why));
        let mut rows: Vec<(Thing, u64)> = REASONS.iter().map(row).collect();
        rows.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        Counts::parts(COPIES, rows, self.all())
    }
}

/// By what the copies are counted.
#[derive(Clone, Copy, Debug)]
pub(crate) enum LostBy {
    Relay,
    Kind,
}

impl LostBy {
    fn column(self) -> &'static str {
        match self {
            LostBy::Relay => "relay_id",
            LostBy::Kind => "kind",
        }
    }
}

/// Copies that relays had when they got a request to delete the event, and those that they still had 30 days later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Deleted {
    /// A relay or a kind.
    pub(crate) of: u32,
    pub(crate) copies: u64,
    pub(crate) held: u64,
}

fn only(relay: Option<u32>) -> String {
    relay.map_or(String::new(), |id| format!(" AND relay_id = {id}"))
}

impl Night {
    /// Of all relays, or of one.
    pub(crate) async fn lost_30_days(
        &self,
        relay: Option<u32>,
        db: Reader<'_>,
    ) -> Result<Lost, ReadError> {
        let sql = format!(
            "SELECT toString(why) AS of, toUInt64(sum(copies)) FROM bigbrotr.lost_30_days WHERE {}{} \
             GROUP BY of HAVING sum(copies) > 0",
            self.of_30_days(),
            only(relay)
        );
        db.rows("why copies are gone", &sql).await.map(Lost)
    }

    /// The copies that are gone of each relay or kind, the most first.
    pub(crate) async fn lost_by(
        &self,
        by: LostBy,
        db: Reader<'_>,
    ) -> Result<Vec<(u32, u64)>, ReadError> {
        let sql = format!(
            "SELECT toUInt32({}) AS of, toUInt64(sum(copies)) AS n FROM bigbrotr.lost_30_days WHERE {} AND why = '{ANY}' \
             GROUP BY of HAVING sum(copies) > 0 ORDER BY n DESC, of",
            by.column(),
            self.of_30_days()
        );
        db.rows("where copies are gone", &sql).await
    }

    /// The same of all, in the 30 days before the end of each month, and now.
    pub(crate) async fn lost_by_month(&self, db: Reader<'_>) -> Result<Vec<(u32, u64)>, ReadError> {
        let sql = format!(
            "SELECT month, toUInt64(sum(copies)) FROM bigbrotr.lost_30_days WHERE {} AND why = '{ANY}' \
             GROUP BY month HAVING sum(copies) > 0 ORDER BY month",
            self.all()
        );
        db.rows("copies gone by month", &sql).await
    }

    /// The first day of which the copies that a request names were looked at again, 30 days later; `None`: no such day is over.
    pub(crate) fn asked_from(&self) -> Option<Date> {
        let first = self.first_day();
        (first.days() + 30 <= self.day().days()).then_some(first)
    }

    /// Of each relay or kind, the most copies first; of one relay with `relay`.
    pub(crate) async fn deletions(
        &self,
        by: LostBy,
        relay: Option<u32>,
        db: Reader<'_>,
    ) -> Result<Vec<Deleted>, ReadError> {
        let sql = format!(
            "SELECT toUInt32({}) AS of, toUInt64(sum(copies)) AS n, toUInt64(greatest(sum(held), 0)) FROM bigbrotr.deletion_day \
             WHERE {}{} GROUP BY of HAVING sum(copies) > 0 ORDER BY n DESC, of",
            by.column(),
            self.all(),
            only(relay)
        );
        let rows: Vec<(u32, u64, u64)> = db.rows("copies named for deletion", &sql).await?;
        let named = |(of, copies, held)| Deleted { of, copies, held };
        Ok(rows.into_iter().map(named).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_without_a_reason_is_in_the_sum_alone() {
        let of = |why: &str, n| (why.to_owned(), n);
        let lost = Lost(vec![of(ANY, 10), of("expired", 4), of(FOUND_AGAIN, 2)]);
        let counts = lost.reasons();
        assert_eq!((counts.whole, lost.found_again()), (Some(10), 2));
        let first = serde_json::to_value(&counts).expect("a count is JSON");
        assert_eq!(
            first["rows"][0],
            serde_json::json!({"name": "expired", "copies": 4})
        );
        assert_eq!(Lost::default().all(), 0);
    }
}
