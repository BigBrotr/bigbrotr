//! What the nights counted of the receipts of zaps: who signed them, for what, and the amount of the invoice. Anybody can sign
//! a receipt of any amount: the sums are what was stated, in whole numbers, never a float.

use bigbrotr_core::time::Date;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::{Count, Counts, Thing, Value};

use super::Night;
use crate::ReadError;
use crate::reader::{Reader, whole};

const RECEIPTS: Count = Count::new("receipts", "Receipts");
const STATED: Count = Count::new("msat", "Sats");
/// The steps of the amounts in sats. 0: the invoice states none.
const STEPS: [u32; 8] = [0, 21, 100, 1_000, 10_000, 100_000, 1_000_000, MORE];
/// More sats than the highest step.
const MORE: u32 = u32::MAX;

/// Receipts of one amount, month, target or service, the millisats that they state, and how many of these there are.
type Stated<T> = (T, u64, i128, u64);

/// The receipts by four questions: the last months, and the 30 days.
#[derive(Debug)]
pub(crate) struct Zaps {
    pub(crate) by_month: Counts,
    pub(crate) by_amount: Counts,
    pub(crate) by_target: Counts,
    pub(crate) by_service: Counts,
}

fn values(receipts: u64, msat: i128) -> Vec<Value> {
    vec![receipts.into(), Value::Msat(msat)]
}

/// The rows that were read, as the first ones of their list.
fn listed<T>(rows: Vec<Stated<T>>, thing: impl Fn(T) -> Option<Thing>) -> Counts {
    let total = rows.first().map_or(0, |(.., total)| *total);
    let row = |(of, n, msat, _): Stated<T>| Some((thing(of)?, values(n, msat)));
    Counts::first(
        vec![RECEIPTS, STATED],
        rows.into_iter().filter_map(row).collect(),
        total,
    )
}

/// The amounts from a step to the next one.
fn amount(at_most: u32, step_before: u32) -> Thing {
    let from = Some(u64::from(step_before) + 1);
    match at_most {
        0 => Thing::Word("no amount stated"),
        MORE => Thing::Range(from, None, Unit::Count),
        to => Thing::Range(from, Some(to.into()), Unit::Count),
    }
}

fn by_amount(found: &[Stated<u32>]) -> Counts {
    let mut before = 0;
    let rows = STEPS.map(|step| {
        let of = found.iter().find(|(at_most, ..)| *at_most == step);
        let (n, msat) = of.map_or((0, 0), |(_, n, msat, _)| (*n, *msat));
        let row = (amount(step, before), values(n, msat));
        before = step;
        row
    });
    Counts::first(vec![RECEIPTS, STATED], rows.into(), whole(STEPS.len()))
}

impl Night {
    /// With the `first` months, newest first, and the `first` services by their receipts.
    pub(crate) async fn zaps(&self, first: usize, db: Reader<'_>) -> Result<Zaps, ReadError> {
        let of = |key: &str, only: &str, order: &str| {
            format!(
                "SELECT {key} AS of, toUInt64(sum(receipts)) AS n, toInt128(sum(msat)), count() OVER () \
                 FROM bigbrotr.zap_day WHERE {only} AND {} GROUP BY of HAVING sum(receipts) > 0 ORDER BY {order}",
                self.all()
            )
        };
        let (year, month, _) = self.day().ymd();
        // what is written in a later month is not true
        let months = format!("month <= {}", year.unsigned_abs() * 100 + month);
        let months = of("month", &months, &format!("of DESC LIMIT {first}"));
        let months: Vec<Stated<u32>> = db.rows("zaps by month", &months).await?;
        let days = self.last_days();
        let amounts: Vec<Stated<u32>> = db
            .rows("zaps by their amount", &of("at_most", &days, "of"))
            .await?;
        let targets = of("toString(target)", &days, "n DESC, of");
        let targets: Vec<Stated<String>> = db.rows("zaps by what they are for", &targets).await?;
        let order = format!("n DESC, of LIMIT {first}");
        let services = of("lower(hex(service))", &days, &order);
        let services: Vec<Stated<String>> =
            db.rows("zaps by who signed the receipt", &services).await?;
        let all = amounts.iter().map(|(_, n, ..)| n).sum();
        let target = |target: String| {
            Thing::Word(match target.as_str() {
                "event" => "event",
                "address" => "address",
                _ => "pubkey",
            })
        };
        Ok(Zaps {
            by_month: listed(months, |of| {
                let year = i32::try_from(of / 100).ok()?;
                Date::new(year, of % 100, 1).map(Thing::Month)
            }),
            by_amount: by_amount(&amounts).of(all),
            by_target: listed(targets, |of| Some(target(of))).of(all),
            by_service: listed(services, |key| Some(Thing::Pubkey(key))).of(all),
        })
    }

    /// The receipts that name the pubkey `key`, in hex, as the one that paid. One that hid itself is in none.
    pub(crate) async fn zaps_paid(&self, key: &str, db: Reader<'_>) -> Result<u64, ReadError> {
        let start = key.get(..16).unwrap_or_default();
        let sql = format!(
            "SELECT toUInt64(greatest(sum(receipts), 0)) FROM bigbrotr.zap_pubkey_month \
             WHERE pubkey8 = unhex('{start}') AND side = 'paid' AND {}",
            self.all()
        );
        let rows: Vec<u64> = db.rows("zaps that a pubkey paid", &sql).await?;
        Ok(rows.first().copied().unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: each amount has its own row, from the one after the step before; a receipt without one is no zap of 0 sats; and
    // what was stated keeps its last digit, also above 2^64.
    #[test]
    fn the_amounts_follow_each_other() {
        let large = 5 * 2_100_000_000_000_000_001;
        let found = [(0, 1, 0, 3), (21, 5, 105_000, 3), (MORE, 5, large, 3)];
        let json = serde_json::to_value(by_amount(&found)).expect("a list");
        assert_eq!(json["rows"][0]["name"], "no_amount_stated");
        assert_eq!(
            json["rows"][1],
            serde_json::json!({"from": 1, "to": 21, "receipts": 5, "msat": "105000"})
        );
        assert_eq!(json["rows"][2]["from"], 22);
        assert_eq!(
            json["rows"][7],
            serde_json::json!({"from": 1_000_001, "to": null, "receipts": 5, "msat": "10500000000000000005"})
        );
    }
}
