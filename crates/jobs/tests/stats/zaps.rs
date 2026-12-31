//! `zap_invoice`, `zap_month` and `zap_signer_month`: what the zap receipts (kind 9735) state, each invoice once. No
//! receipt proves a payment (docs/spec/statistics.md#zap-month).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::ZapTarget;
use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild::{self, Removed, Report, Said};
use bigbrotr_query::stats::{self, Paging, Range, Zapped, ZapsAsk};
use bigbrotr_store::ops::prune::{self, Action};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::query::{ANSWER, query};
use crate::rebuild::prune_before;
use crate::rig::{D, DAY, Ev, Numbers, ONE, Rig, T, after, hex32};
use crate::run::{limited, memory, sent};

const TABLES: [&str; 3] = ["zap_invoice", "zap_month", "zap_signer_month"];

/// One row for a month, a key or an event that receipts name, and an insert day.
const MONTHS: &str = "SELECT month, target_type, lower(hex(target)), ins, receipts, msat, amounts, invalid, repeated, \
                      implausible, self_n, self_msat, recv_n, recv_msat FROM zap_month FINAL \
                      ORDER BY month, target_type, target, ins";
/// One row for a month, a signer and an insert day.
const SIGNERS: &str = "SELECT month, lower(hex(signer)), ins, receipts, invalid, repeated, implausible, self_n, recv_n, \
                       unknown FROM zap_signer_month FINAL ORDER BY month, signer, ins";

/// 2026-11-30 23:00 and 2026-12-01 01:00, on both sides of a month end.
const NOVEMBER: u64 = T - 8 * DAY - 3_600;
const DECEMBER: u64 = T - 8 * DAY + 3_600;

/// A zap receipt, and the request in its `description`, by the values of their tags. `None`: no such tag.
#[derive(Clone, Debug)]
struct Receipt {
    signer: String,
    bolt11: Option<String>,
    p: Option<String>,
    e: Option<String>,
    /// The tag `P`.
    sender: Option<String>,
    request_p: String,
    request_by: String,
    request_amount: Option<String>,
    /// The tag `anon` in the request.
    anonymous: bool,
}

impl Receipt {
    /// A receipt of `bolt11` that counts, of an amount of `msat`: with every tag, all of them in agreement.
    fn new(bolt11: &str, msat: u64) -> Receipt {
        Receipt {
            signer: hex32(0x51, 1),
            bolt11: Some(bolt11.to_owned()),
            p: Some(hex32(0xb0, 1)),
            e: Some(hex32(0xe0, 1)),
            sender: Some(hex32(0xa0, 1)),
            request_p: hex32(0xb0, 1),
            request_by: hex32(0xa0, 1),
            request_amount: Some(msat.to_string()),
            anonymous: false,
        }
    }

    /// The same with another receiver, in the receipt and in the request.
    fn to(self, p: &str) -> Receipt {
        Receipt {
            p: Some(p.to_owned()),
            request_p: p.to_owned(),
            ..self
        }
    }

    fn request(&self) -> String {
        let mut tags = vec![
            json!(["relays", "wss://a.example"]),
            json!(["p", self.request_p]),
        ];
        if let Some(amount) = &self.request_amount {
            tags.push(json!(["amount", amount]));
        }
        if self.anonymous {
            tags.push(json!(["anon", ""]));
        }
        json!({"kind": 9734, "pubkey": self.request_by, "content": "\"thanks\" \u{26a1}", "tags": tags}).to_string()
    }

    /// The event, with the text `description` in the place of the request.
    fn with(&self, description: Option<&str>, at: u64, id: &str, ins: i32) -> Ev {
        let mut ev = Ev::new(9735, &self.signer, at, id, ins);
        let tags = [
            ("p", self.p.as_deref()),
            ("P", self.sender.as_deref()),
            ("e", self.e.as_deref()),
            ("bolt11", self.bolt11.as_deref()),
            ("description", description),
        ];
        for (name, value) in tags {
            if let Some(value) = value {
                ev = ev.tag(&[name, value]);
            }
        }
        ev
    }

    fn at(&self, at: u64, id: &str, ins: i32) -> Ev {
        self.with(Some(&self.request()), at, id, ins)
    }
}

/// The characters after the separator: bech32 has no `1`.
fn data(numbers: &mut Numbers) -> String {
    const CHARACTERS: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    let one =
        |numbers: &mut Numbers| char::from(CHARACTERS[usize::try_from(numbers.below(32)).unwrap()]);
    (0..60).map(|_| one(numbers)).collect()
}

/// What the test knows of a receipt that it wrote.
struct Written {
    ev: Ev,
    /// Its class with no regard to other receipts, or `unknown`.
    class: &'static str,
    msat: u64,
    /// The invoice in lower case.
    invoice: String,
    /// The type and the target of each row of `zap_month` that counts it.
    targets: Vec<(&'static str, String)>,
}

/// The receipts with their class, the repeats among them: an invoice counts at its first valid receipt, by insert day,
/// then `created_at`, then id.
fn classified(written: &[Written]) -> Vec<(&Written, &'static str)> {
    let mut order: Vec<&Written> = written.iter().collect();
    order.sort_by_key(|w| (w.ev.ins, w.ev.at, w.ev.id.clone()));
    let mut counted = HashSet::new();
    let class = |w: &Written| match w.class {
        "invalid" | "unknown" => w.class,
        class if counted.insert(w.invoice.clone()) => class,
        _ => "repeated",
    };
    let classes: Vec<&'static str> = order.iter().copied().map(class).collect();
    order.into_iter().zip(classes).collect()
}

/// The rows of the two tables, counted from the receipts one by one.
fn direct(written: &[Written]) -> (Vec<String>, Vec<String>) {
    let mut months: BTreeMap<_, (Vec<u64>, [u64; 8])> = BTreeMap::new();
    let mut signers: BTreeMap<_, [u64; 7]> = BTreeMap::new();
    for (w, class) in classified(written) {
        let month = month_of(w.ev.at);
        let signer = signers
            .entry((month, w.ev.author.clone(), w.ev.ins))
            .or_default();
        let column = [
            "counts",
            "invalid",
            "repeated",
            "implausible",
            "self",
            "receiver_signed",
            "unknown",
        ];
        signer[column.iter().position(|c| *c == class).unwrap()] += 1;
        for (kind, target) in &w.targets {
            let place = ["p", "e", "P"].iter().position(|k| k == kind).unwrap();
            let (amounts, n) = months
                .entry((month, place, target.clone(), w.ev.ins))
                .or_default();
            match class {
                "counts" => amounts.push(w.msat),
                "invalid" => n[0] += 1,
                "repeated" => n[1] += 1,
                "implausible" => n[2] += 1,
                "self" => {
                    n[3] += 1;
                    n[4] += w.msat;
                }
                "receiver_signed" => {
                    n[5] += 1;
                    n[6] += w.msat;
                }
                _ => unreachable!("{class} names nobody"),
            }
        }
    }
    let months = months.into_iter().map(|((month, place, target, ins), (mut amounts, n))| {
        amounts.sort_unstable();
        let list: Vec<String> = amounts.iter().map(u64::to_string).collect();
        let [invalid, repeated, implausible, own, own_msat, by_receiver, by_receiver_msat, _] = n;
        format!(
            "{month} {} {target} {ins} {} {} [{}] {invalid} {repeated} {implausible} {own} {own_msat} {by_receiver} \
             {by_receiver_msat}",
            ["p", "e", "P"][place],
            amounts.len(),
            amounts.iter().sum::<u64>(),
            list.join(",")
        )
    });
    let signers = signers.into_iter().map(|((month, signer, ins), n)| {
        format!(
            "{month} {signer} {ins} {}",
            n.map(|n| n.to_string()).join(" ")
        )
    });
    (months.collect(), signers.collect())
}

/// The items of `stats zaps` over `receipts`, counted one by one: of each month whole, or of each target of the type
/// `target_type` that `target` takes. Of a month with receipts without their tags and no such target the item has no number.
fn items(
    receipts: &[(&Written, &'static str)],
    target_type: Option<&str>,
    target: Option<&str>,
) -> Value {
    const NUMBERS: [&str; 8] = [
        "receipts",
        "msat",
        "p50_msat",
        "invalid",
        "repeated",
        "implausible",
        "self",
        "receiver_signed",
    ];
    let unknown = |month: u32| {
        let of = receipts.iter().filter(|(w, _)| month_of(w.ev.at) == month);
        of.filter(|(_, class)| *class == "unknown").count()
    };
    let mut groups: BTreeMap<_, Vec<(&str, u64)>> = BTreeMap::new();
    for (w, class) in receipts {
        let month = month_of(w.ev.at);
        if target_type.is_none() && target.is_none() {
            let group = groups.entry((month, 0, None));
            group.or_default().push((class, w.msat));
            continue;
        }
        for (kind, named) in &w.targets {
            if target_type.is_none_or(|t| t == *kind) && target.is_none_or(|t| t == named) {
                let place = ["p", "e", "P"].iter().position(|k| k == kind).unwrap();
                let group = groups.entry((month, place, Some(named.clone())));
                group.or_default().push((class, w.msat));
            }
        }
    }
    let month_name = |month: u32| format!("{}-{:02}", month / 100, month % 100);
    let others: BTreeSet<u32> = receipts.iter().map(|(w, _)| month_of(w.ev.at)).collect();
    let others = others
        .into_iter()
        .filter(|month| unknown(*month) > 0 && !groups.keys().any(|(of, _, _)| of == month));
    let others = others.map(|month| {
        let mut item = json!({
            "month": month_name(month), "target_type": target_type, "target": target, "unknown": unknown(month)
        });
        for number in NUMBERS {
            item[number] = Value::Null;
            item["missing"][number] = json!("not_measured");
        }
        ((month, 0, Reverse(0), None), item)
    });
    let others: Vec<_> = others.collect();
    let mut items: Vec<_> = groups
        .into_iter()
        .map(|((month, place, target), of)| {
            let amounts = |class: &str| -> Vec<u64> {
                let of = of.iter().filter(|(c, _)| *c == class);
                of.map(|(_, msat)| *msat).collect()
            };
            let class = |class: &str| json!({"count": amounts(class).len(), "msat": amounts(class).iter().sum::<u64>()});
            let mut counted = amounts("counts");
            counted.sort_unstable();
            let msat: u64 = counted.iter().sum();
            let item = json!({
                "month": month_name(month),
                "target_type": target.as_ref().map(|_| ["p", "e", "P"][place]),
                "target": target,
                "receipts": counted.len(),
                "msat": msat,
                "p50_msat": counted.len().checked_sub(1).map(|last| counted[last / 2]),
                "invalid": amounts("invalid").len(),
                "repeated": amounts("repeated").len(),
                "implausible": amounts("implausible").len(),
                "self": class("self"),
                "receiver_signed": class("receiver_signed"),
                "unknown": unknown(month),
                "missing": {},
            });
            ((month, place, Reverse(msat), target), item)
        })
        .chain(others)
        .collect();
    items.sort_by(|(a, _), (b, _)| a.cmp(b));
    items.into_iter().map(|(_, item)| item).collect()
}

/// The two lists have the same rows, or the test shows those that only one of them has.
fn same(found: &[String], want: &[String], what: &str) {
    let only = |a: &[String], b: &[String]| -> Vec<String> {
        a.iter()
            .filter(|row| !b.contains(row))
            .take(5)
            .cloned()
            .collect()
    };
    let (more, less) = (only(found, want), only(want, found));
    assert!(
        more.is_empty() && less.is_empty(),
        "{what}: found {more:#?}, not found {less:#?}"
    );
    assert_eq!(found.len(), want.len(), "{what}");
}

/// The month of the three times that the receipts here have.
fn month_of(at: u64) -> u32 {
    match at {
        ..NOVEMBER => 202_610,
        NOVEMBER..DECEMBER => 202_611,
        _ => 202_612,
    }
}

/// A database whose day job has only the days of the zap tables to do: the others have ended theirs.
async fn new_rig() -> Rig {
    let rig = Rig::new().await;
    rig.pg(&format!(
        "UPDATE derived SET done_ins = {} WHERE tbl NOT IN ('{}')",
        D + 2,
        TABLES.join("', '")
    ))
    .await;
    rig
}

async fn run(rig: &Rig, tables: &[&str], removed: Removed<'_>, day: i32, k: u64) -> Report {
    let report = Box::pin(rebuild::run(rig.job(), tables, removed, after(day), k));
    let report = rig.beside_collect(report).await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    report
}

/// 1,000 receipts of three insert days and three months: each shape many times, one of three with an invoice that another
/// one has too, in either order of the days and of the months.
fn receipts() -> Vec<Written> {
    let numbers = &mut Numbers(889);
    let mut written: Vec<Written> = Vec::new();
    let mut invoices: Vec<(String, u64)> = Vec::new();
    for _ in 0..1_000 {
        let [signer, p, e, by] = [(0x51, 6), (0xb0, 9), (0xe0, 40), (0xa0, 9)]
            // The second key of each ends with a zero byte.
            .map(|(first, n): (u8, u64)| hex32(first, numbers.below(n) * 0xff + 1));
        let shape = numbers.below(16);
        let (amount, msat) = [
            ("2500u", 250_000_000),
            ("10n", 1_000),
            ("21000p", 2_100),
            ("1m", 100_000_000),
            ("10m", 1_000_000_000),
        ][usize::try_from(numbers.below(5)).unwrap()];
        let (bolt11, msat) = match (shape, invoices.len()) {
            (0, _) => (format!("lnbc20m1{}", data(numbers)), 2_000_000_000),
            (1, _) => (format!("lntb{amount}1{}", data(numbers)), msat),
            (_, n) if n > 20 && numbers.below(3) == 0 => {
                invoices[n - 1 - usize::try_from(numbers.below(20)).unwrap()].clone()
            }
            _ => (format!("lnbc{amount}1{}", data(numbers)), msat),
        };
        let mut r = Receipt {
            signer,
            e: Some(e),
            sender: Some(by.clone()),
            request_by: by,
            ..Receipt::new(&bolt11, msat).to(&p)
        };
        let mut class = "counts";
        match shape {
            0 => class = "implausible",
            1 => class = "invalid",
            2 => {
                r.request_p = hex32(0xb1, 1);
                class = "invalid";
            }
            3 => {
                r.request_amount = Some((msat + 1).to_string());
                class = "invalid";
            }
            4 => {
                r.sender = r.p.clone();
                class = "self";
            }
            5 => {
                r.sender = None;
                r.request_by.clone_from(&r.request_p);
                class = "self";
            }
            6 | 7 => {
                r.signer.clone_from(&r.request_p);
                class = "receiver_signed";
            }
            8 => r.sender = None,
            9 => r.e = None,
            10 => r.request_amount = None,
            11 => r.bolt11 = Some(bolt11.to_uppercase()),
            13 | 14 => {
                r.anonymous = true;
                r.sender = r.sender.filter(|_| shape == 13);
            }
            _ => {}
        }
        let at = [T - 60 * DAY, NOVEMBER, DECEMBER][usize::try_from(numbers.below(3)).unwrap()]
            + numbers.below(3_000);
        let ins = D + i32::try_from(numbers.below(3)).unwrap();
        let mut ev = r.at(at, &numbers.id(), ins);
        let sender = r.sender.clone().unwrap_or(r.request_by.clone());
        let mut targets = vec![("p", p), ("P", sender)];
        if r.anonymous {
            targets.truncate(1);
        }
        targets.extend(r.e.clone().map(|e| ("e", e)));
        if shape == 12 {
            ev = ev.level("meta");
            class = "unknown";
            targets.clear();
        } else if class != "invalid" {
            invoices.push((bolt11.clone(), msat));
            if msat > 1_000_000_000 {
                class = "implausible";
            }
        }
        written.push(Written {
            ev,
            class,
            msat,
            invoice: bolt11,
            targets,
        });
    }
    written
}

// Property: a month has, for each receiver, zapped event and stated sender, the receipts that count with their amounts,
// and each other class apart: a request with another receiver or another amount, a testnet invoice, an invoice that
// counted before, 2,000,000 sats, a self-zap with and with no `P`, a receipt that the receiver signed; an anonymous zap
// has no stated sender; and for each signer every receipt once, one at `meta` as unknown. One invoice counts once over the
// three months and the three insert days, whichever receipt comes first. Day by day, three days in one pass, a rebuild in
// small slices, and a second run of a day give the same rows. The rebuild copies no other body than those of the
// receipts. Source of truth: the receipts written here, counted one by one.
#[tokio::test]
async fn zap_month_equals_direct() {
    let written = receipts();
    let (months, signers) = direct(&written);
    let all: u64 = signers
        .iter()
        .flat_map(|row| row.split(' ').skip(3))
        .map(|n| n.parse::<u64>().unwrap())
        .sum();
    assert_eq!(all, 1_000, "each receipt once");
    for column in 3..10 {
        let some = signers
            .iter()
            .filter(|row| row.split(' ').nth(column) != Some("0"))
            .count();
        assert!(some > 10, "column {column}: {some}");
    }
    let mut events: Vec<Ev> = written.into_iter().map(|w| w.ev).collect();
    // The other kinds are no receipts, whatever their tags; and a receipt that comes again on a later day is no new one.
    let of_note = Ev {
        kind: 1,
        id: hex32(1, 1),
        ..events[20].clone()
    };
    let again = Ev {
        ins: D + 2,
        ..events
            .iter()
            .find(|ev| ev.ins == D && ev.level == "full")
            .unwrap()
            .clone()
    };
    events.extend([of_note, again]);

    let rig = new_rig().await;
    rig.write(&events).await;
    for day in [D, D + 1, D + 2] {
        rig.run(day).await;
    }
    same(&rig.read(MONTHS).await, &months, "day by day");
    same(&rig.read(SIGNERS).await, &signers, "day by day");
    for table in TABLES {
        rig.checkpoint(table, D + 1, "ok").await;
    }
    rig.run(D + 2).await;
    same(&rig.read(MONTHS).await, &months, "the last day again");
    same(&rig.read(SIGNERS).await, &signers, "the last day again");

    // Each month in about three slices.
    run(&rig, &TABLES, Removed::Keep, D + 2, 150).await;
    same(&rig.read(MONTHS).await, &months, "a rebuild");
    same(&rig.read(SIGNERS).await, &signers, "a rebuild");
    let kinds = "SELECT DISTINCT kind FROM day_bodies";
    assert_eq!(rig.read(kinds).await, ["9735"]);

    for table in TABLES {
        rig.ch(&format!("TRUNCATE TABLE {table}")).await;
        rig.checkpoint(table, D - 1, "ok").await;
    }
    rig.run(D + 2).await;
    same(&rig.read(MONTHS).await, &months, "three days in one pass");
    same(&rig.read(SIGNERS).await, &signers, "three days in one pass");
}

// Property (`stats::zaps_document`): `stats zaps` over the tables that the job filled says what the receipts say, at the
// end of each insert day: for each month whole, for each target of a type and for one key and one event, `receipts`,
// `msat` and the median hold only the receipts that count, each other class has its own count, and those stored without
// tags are `unknown`. The months whole have each receipt once, also one that names nobody. `verified` is false. Source of
// truth: the receipts written here, counted one by one.
#[tokio::test]
async fn zaps_document() {
    let written = receipts();
    let rig = new_rig().await;
    let events: Vec<Ev> = written.iter().map(|w| w.ev.clone()).collect();
    rig.write(&events).await;
    // the first day that can be asked is that of this table
    rig.checkpoint("kind_day", D - 1, "ok").await;
    rig.run(D + 2).await;
    let q = query(&rig).await;

    let of = classified(&written);
    let target = |class: &str, kind: &str| {
        let named = of.iter().filter(|(_, c)| *c == class);
        let mut named = named.flat_map(|(w, _)| &w.targets);
        named.find(|(k, _)| *k == kind).unwrap().1.clone()
    };
    let (key, event) = (target("self", "p"), target("counts", "e"));
    let id = |hex: &str| Zapped::parse(hex).unwrap();
    let asks = [
        (None, None),
        (Some(ZapTarget::Receiver), None),
        (Some(ZapTarget::Event), None),
        (Some(ZapTarget::Sender), None),
        (None, Some(&key)),
        (Some(ZapTarget::Sender), Some(&key)),
        (None, Some(&event)),
    ];
    for day in [D, D + 1, D + 2] {
        let receipts: Vec<_> = of
            .iter()
            .filter(|(w, _)| w.ev.ins <= day)
            .copied()
            .collect();
        for (target_type, target) in &asks {
            let ask = ZapsAsk {
                range: Range::default(),
                target_type: *target_type,
                target: target.map(|hex| id(hex)),
                as_of: Some(u16::try_from(day).unwrap()),
            };
            let page = Paging {
                limit: 500,
                after: None,
            };
            let doc = stats::zaps(&q, &ask, page, ANSWER).await.unwrap();
            let doc = serde_json::to_value(doc).unwrap();
            let of_type = target_type.map(ZapTarget::word);
            let want = items(&receipts, of_type, target.map(String::as_str));
            assert!(!want.as_array().unwrap().is_empty(), "{ask:?}");
            assert_eq!(doc["items"], want, "{ask:?}");
            assert_eq!(
                (&doc["verified"], &doc["next"]),
                (&json!(false), &Value::Null)
            );
        }
        let whole = items(&receipts, None, None);
        let whole = whole.as_array().unwrap().iter();
        let counts = ["receipts", "invalid", "repeated", "implausible", "unknown"];
        let each = whole.map(|i| {
            let of = counts.iter().map(|c| &i[c]);
            let of = of.chain([&i["self"]["count"], &i["receiver_signed"]["count"]]);
            of.map(|n| n.as_u64().unwrap()).sum::<u64>()
        });
        assert_eq!(usize::try_from(each.sum::<u64>()).unwrap(), receipts.len());
    }
}

// Property: of two receipts of one invoice on both sides of a month end, the one that came on the earlier insert day
// counts, and of one insert day the one with the earlier `created_at`, then the lower id: so the later receipt counts
// when it comes first, and the other month says `repeated`. A receipt that is invalid does not take the invoice: the
// valid one after it counts. The day job and a rebuild say the same. Source of truth: docs/spec/statistics.md#zap-month,
// the rows written here by hand.
#[tokio::test]
async fn one_invoice_in_two_months() {
    let rig = new_rig().await;
    let numbers = &mut Numbers(2576);
    let mut events = Vec::new();
    // For each case its own receiver: the two receipts, and the months of the one that counts and of the repeat.
    let cases = [
        ([(NOVEMBER, D), (DECEMBER, D)], [(202_611, D), (202_612, D)]),
        (
            [(NOVEMBER, D), (DECEMBER, D + 1)],
            [(202_611, D), (202_612, D + 1)],
        ),
        (
            [(DECEMBER, D), (NOVEMBER, D + 1)],
            [(202_612, D), (202_611, D + 1)],
        ),
        (
            [(NOVEMBER, D + 1), (DECEMBER, D)],
            [(202_612, D), (202_611, D + 1)],
        ),
    ];
    let mut want = Vec::new();
    for (n, (pair, [counts, repeated])) in cases.into_iter().enumerate() {
        let to = hex32(0xb0, u64::try_from(n).unwrap() + 2);
        let receipt = Receipt::new(&format!("lnbc10n1{}", data(numbers)), 1_000).to(&to);
        for (at, ins) in pair {
            events.push(receipt.at(at, &numbers.id(), ins));
        }
        want.push(format!("{} {to} {} 1 1000 0", counts.0, counts.1));
        want.push(format!("{} {to} {} 0 0 1", repeated.0, repeated.1));
    }
    // One second and one insert day: the lower id counts, so the signer of the other one has the repeat.
    let same = Receipt::new(&format!("lnbc10n1{}", data(numbers)), 1_000).to(&hex32(0xb0, 9));
    let [low, high] = [(hex32(1, 1), 0x52), (hex32(2, 1), 0x53)];
    for (id, signer) in [&high, &low] {
        let signer = hex32(*signer, 1);
        events.push(
            Receipt {
                signer,
                ..same.clone()
            }
            .at(DECEMBER, id, D),
        );
    }
    want.push(format!("202612 {} {D} 1 1000 1", hex32(0xb0, 9)));
    // The invalid receipt came first.
    let valid = Receipt::new(&format!("lnbc10n1{}", data(numbers)), 1_000).to(&hex32(0xb0, 10));
    let invalid = Receipt {
        request_p: hex32(0xb0, 99),
        ..valid.clone()
    };
    events.extend([
        invalid.at(NOVEMBER, &numbers.id(), D),
        valid.at(DECEMBER, &numbers.id(), D + 1),
    ]);
    want.push(format!("202611 {} {D} 0 0 0", hex32(0xb0, 10)));
    want.push(format!("202612 {} {} 1 1000 0", hex32(0xb0, 10), D + 1));
    want.sort();
    rig.write(&events).await;

    let rows = "SELECT month, lower(hex(target)), ins, receipts, msat, repeated FROM zap_month FINAL \
                WHERE target_type = 'p' ORDER BY month, target, ins";
    let signers = "SELECT lower(hex(signer)), receipts, repeated FROM zap_signer_month FINAL \
                   WHERE signer != unhex(repeat('51', 1) || repeat('00', 30) || '01') ORDER BY signer";
    let of_signers = [
        format!("{} 1 0", hex32(0x52, 1)),
        format!("{} 0 1", hex32(0x53, 1)),
    ];
    for day in [D, D + 1] {
        rig.run(day).await;
    }
    assert_eq!(rig.read(rows).await, want, "day by day");
    assert_eq!(rig.read(signers).await, of_signers, "day by day");
    run(&rig, &TABLES, Removed::Keep, D + 1, ONE).await;
    assert_eq!(rig.read(rows).await, want, "a rebuild");
    assert_eq!(rig.read(signers).await, of_signers, "a rebuild");
}

/// Writes one receipt for each of `events`, runs the day, and returns the class and the amount of each one in the order of
/// `created_at`, `unknown 0` for one with no tags.
async fn classes(events: &[Ev]) -> (Rig, Vec<String>) {
    let rig = new_rig().await;
    rig.write(events).await;
    rig.run(D).await;
    let read = "SELECT if(empty(receipt), 'unknown 0', concat(toString(receipt[1].class), ' ', toString(receipt[1].msat))) \
                FROM day_new ORDER BY created_at";
    let read = rig.read(read).await;
    (rig, read)
}

// Property: each invoice of the table of docs/spec/statistics.md#zap-month has its amount and its class, with a request that
// agrees with it, as have the amounts beside the limits: one digit more than the largest, 21,000,000 BTC and one more
// unit, 2^64 msat, and 2^64 of each unit. Source of truth: that table, whose amounts are those of BOLT 11.
#[tokio::test]
async fn zap_amount_vectors() {
    let vectors = [
        ("lnbc1pvjluez", None, "invalid"),
        ("lnbc21pvjluez", Some(200_000_000_000), "implausible"),
        ("lnbc20m1pvjluez", Some(2_000_000_000), "implausible"),
        ("lnbc10m1pvjluez", Some(1_000_000_000), "counts"),
        ("lnbc10000010n1pvjluez", Some(1_000_001_000), "implausible"),
        ("lnbc2500u1pvjluez", Some(250_000_000), "counts"),
        ("lnbc10n1pvjluez", Some(1_000), "counts"),
        ("lnbc9678785340p1pwmna7l", Some(967_878_534), "counts"),
        ("lnbc25p1pvjluez", None, "invalid"),
        ("LNBC2500U1PVJLUEZ", Some(250_000_000), "counts"),
        ("lnBC2500u1pvjluez", None, "invalid"),
        ("lntb20m1pvjluez", None, "invalid"),
        ("lntbs20m1pvjluez", None, "invalid"),
        ("lnbcrt50u1pvjluez", None, "invalid"),
        ("lnbc0u1pvjluez", None, "invalid"),
        ("lnbc01u1pvjluez", None, "invalid"),
        ("lnbc2500x1pvjluez", None, "invalid"),
        (
            "lnbc99999999999999999999", /* 20 digits */
            None,
            "invalid",
        ),
        ("lnbc999999999999999999991pv", None, "invalid"),
        (
            "lnbc210000001pv",
            Some(2_100_000_000_000_000_000),
            "implausible",
        ),
        ("lnbc210000011pv", None, "invalid"),
        ("lnbc21000000000000000010p1pv", None, "invalid"),
        ("lnbc18446744073709551616p1pv", None, "invalid"),
        ("lnbc184467440737095516160p1pv", None, "invalid"),
        ("lnbc18446744073709551616n1pv", None, "invalid"),
        ("lnbc18446744073709551616m1pv", None, "invalid"),
        (
            "lnbc18446744073709551616", /* no separator */
            None,
            "invalid",
        ),
        ("lnbc2500u", None, "invalid"),
        (" lnbc2500u1pvjluez", None, "invalid"),
        ("lightning:lnbc2500u1pvjluez", None, "invalid"),
        ("lnbc2500\u{662}u1pvjluez", None, "invalid"),
        ("lnbc-5u1pvjluez", None, "invalid"),
        ("hello", None, "invalid"),
        ("", None, "invalid"),
        ("lnbc", None, "invalid"),
        ("1", None, "invalid"),
    ];
    let mut events = Vec::new();
    let mut want = Vec::new();
    for (n, (bolt11, msat, class)) in vectors.into_iter().enumerate() {
        let n = u64::try_from(n).unwrap();
        let receipt = Receipt::new(bolt11, msat.unwrap_or(0));
        // With no amount in the request nothing but the invoice decides.
        let receipt = Receipt {
            request_amount: msat.map(|m| m.to_string()),
            ..receipt
        };
        events.push(receipt.at(T + n, &hex32(1, n), D));
        want.push(format!("{bolt11} {class} {}", msat.unwrap_or(0)));
    }
    let (_, found) = classes(&events).await;
    let found: Vec<String> = vectors
        .iter()
        .zip(found)
        .map(|(v, row)| format!("{} {row}", v.0))
        .collect();
    assert_eq!(found, want);
}

// Property: whatever a stranger writes into the tags of a receipt, it is counted: a request that is no JSON, no object, of
// another kind, cut, nested 5,000 deep or as large as an event can be, one with tags of another type, a `p` that is no
// key in the receipt or in the request, an amount that is no number of the invoice, one of 2^64, one with a leading zero
// or a second one that differs, no `description`, no `bolt11`, no tag at all. The first tag of a name is the one that
// counts. A receipt that names no key is in no row of `zap_month` and in one of `zap_signer_month`. Source of truth: the
// words beside each receipt.
#[tokio::test]
async fn text_of_a_stranger() {
    let numbers = &mut Numbers(9_735);
    let mut invoice = || format!("lnbc10n1{}", data(numbers));
    let mut events = Vec::new();
    let mut want = Vec::new();
    let mut add = |ev: Ev, class: &str, msat: u64, what: &str| {
        let n = u64::try_from(events.len()).unwrap();
        events.push(Ev {
            at: T + n,
            id: hex32(1, n),
            ..ev
        });
        want.push(format!("{what}: {class} {msat}"));
    };
    let good = Receipt::new(&invoice(), 1_000);
    let request = good.request();
    let of = |text: &str| good.with(Some(text), T, "", D);

    add(of(&request), "counts", 1_000, "a good one");
    add(
        of(&format!(" \n\t{request}\r\n")),
        "counts",
        1_000,
        "white space around the request",
    );
    for (text, what) in [
        ("", "an empty request"),
        ("{", "a brace"),
        ("null", "null"),
        ("9734", "a number"),
        ("\"\\ud800\"", "half a surrogate"),
        ("zap for you \u{26a1}", "a text"),
        (&request[..request.len() - 1], "a cut request"),
        (&format!("{request}{request}"), "two requests"),
        (&format!("[{request}]"), "a request in a list"),
        (&request.replace("9734", "9735"), "another kind"),
        (&request.replace("9734", "9734.5"), "a kind and a half"),
        (
            &request.replace("9734", "18446744073709561350"),
            "the kind and 2^64",
        ),
        (&request.replace("\"tags\"", "\"Tags\""), "no tags"),
        (
            &request.replace("\"amount\"", "\"amount\",7"),
            "an amount in the wrong place",
        ),
        (&request.replace("\"1000\"", "\"01000\""), "a leading zero"),
        (
            &request.replace("\"1000\"", "\"18446744073709552616\""),
            "the amount and 2^64",
        ),
        (&request.replace("\"1000\"", "\"1000 msat\""), "a unit"),
        (
            &request.replace("\"1000\"", "\"-1000\""),
            "less than nothing",
        ),
        (
            &request.replace("[\"amount\",\"1000\"]", "[\"amount\"]"),
            "an amount with no value",
        ),
        (
            &request.replace(
                "[\"amount\"",
                "[\"amount\",\"1000\"],[\"amount\",\"5\"],[\"amount\"",
            ),
            "two amounts",
        ),
        (
            &request.replace(&hex32(0xb0, 1), "npub1"),
            "a receiver that is no key",
        ),
        (
            &request.replace(&hex32(0xb0, 1), &hex32(0xb0, 1).to_uppercase()),
            "a receiver in upper case",
        ),
        (
            &format!("{}1{}", "[".repeat(5_000), "]".repeat(5_000)),
            "5,000 lists",
        ),
        (
            &format!("{}1{}", "{\"tags\":".repeat(5_000), "}".repeat(5_000)),
            "5,000 objects",
        ),
        (
            &format!("{{\"kind\":9734,\"tags\":[{}[]]}}", "[],".repeat(170_000)),
            "340,000 brackets",
        ),
    ] {
        add(of(text), "invalid", 1_000, what);
    }
    add(
        of(&request.replace("\"1000\"", "1000")),
        "counts",
        1_000,
        "an amount as a number",
    );
    let large = |tag: &str, n: usize| {
        let tags = format!("\"tags\":[{},", vec![tag; n].join(","));
        request.replacen("\"tags\":[", &tags, 1)
    };
    let many = large("[\"p2\",\"a\"]", 45_000);
    let long = large(&format!("[\"x\",\"{}\"]", "\\u00e9".repeat(80_000)), 1);
    assert!((480_000..520_000).contains(&many.len()) && (480_000..520_000).contains(&long.len()));
    add(of(&many), "counts", 1_000, "45,000 tags");
    add(of(&long), "counts", 1_000, "one tag of 480,000 bytes");

    let no_receiver = |p: Option<&str>| {
        Receipt {
            p: p.map(str::to_owned),
            ..good.clone()
        }
        .at(T, "", D)
    };
    add(no_receiver(None), "invalid", 1_000, "no receiver");
    add(no_receiver(Some("b0")), "invalid", 1_000, "a short key");
    let text = hex32(0xb0, 1).replace('b', "g");
    add(
        no_receiver(Some(&text)),
        "invalid",
        1_000,
        "a key that is not hex",
    );
    let both = |first: &str, second: &str| {
        let receipt = Receipt {
            bolt11: None,
            ..good.clone()
        };
        receipt
            .at(T, "", D)
            .tag(&["bolt11", first])
            .tag(&["bolt11", second])
    };
    let [one, other] = [invoice(), invoice().replace("lnbc10n", "lnbc20n")];
    add(both(&one, &other), "counts", 1_000, "two invoices");
    add(
        both(&other, &one),
        "invalid",
        2_000,
        "two invoices, the other one first",
    );
    add(good.with(None, T, "", D), "invalid", 1_000, "no request");
    add(
        Receipt {
            bolt11: None,
            ..good.clone()
        }
        .at(T, "", D),
        "invalid",
        0,
        "no invoice",
    );
    let nobody = Ev::new(9735, &hex32(0x54, 1), T, "", D);
    add(nobody.clone(), "invalid", 0, "no tag");
    add(
        nobody
            .clone()
            .tag(&[])
            .tag(&["bolt11"])
            .tag(&["p"])
            .tag(&["description"]),
        "invalid",
        0,
        "tags with no value",
    );
    add(nobody.level("meta"), "unknown", 0, "at meta");

    let (rig, found) = classes(&events).await;
    let what = want.iter().map(|w| w.split_once(": ").unwrap().0);
    let found: Vec<String> = what
        .zip(&found)
        .map(|(what, row)| format!("{what}: {row}"))
        .collect();
    assert_eq!(found, want);
    let all = events.len();
    let sum = "SELECT sum(receipts + invalid + repeated + implausible + self_n + recv_n + unknown) FROM zap_signer_month";
    assert_eq!(rig.read(sum).await, [all.to_string()]);
    let of_nobody = "SELECT receipts, invalid, unknown FROM zap_signer_month \
                     WHERE signer = unhex('54' || repeat('00', 30) || '01')";
    assert_eq!(rig.read(of_nobody).await, ["0 2 1"]);
    let named = "SELECT DISTINCT target_type, lower(hex(target)) FROM zap_month ORDER BY ALL";
    let [p, e, sender] =
        [("p", 0xb0), ("e", 0xe0), ("P", 0xa0)].map(|(kind, n)| format!("{kind} {}", hex32(n, 1)));
    assert_eq!(rig.read(named).await, [p, e, sender]);
}

// Property: an invoice that counted in a month that a prune removed is not counted again: a later receipt of it stays a
// repeat, also after a rebuild, and the rows of the removed month stay. A receipt of that month that comes later, again or
// for the first time, counts in nothing and takes no invoice. `rebuild --drop-removed` of any one of the three tables takes
// the month out of all of them: its plan says so, and then the next receipt of the invoice counts, once. Source of truth:
// the receipts written here, and the rows before the prune.
#[tokio::test]
async fn an_invoice_of_a_removed_month() {
    let rig = new_rig().await;
    let numbers = &mut Numbers(2_120);
    let receipt = Receipt::new(&format!("lnbc10n1{}", data(numbers)), 1_000);
    let other = Receipt::new(&format!("lnbc10n1{}", data(numbers)), 1_000);
    let first = receipt.at(NOVEMBER, &numbers.id(), D);
    rig.write(&[first.clone(), receipt.at(DECEMBER, &numbers.id(), D + 1)])
        .await;
    rig.run(D + 1).await;
    let rows = "SELECT month, ins, receipts, repeated FROM zap_month FINAL WHERE target_type = 'p' ORDER BY month, ins";
    let [november, december] = [format!("202611 {D} 1 0"), format!("202612 {} 0 1", D + 1)];
    assert_eq!(rig.read(rows).await, [november.clone(), december.clone()]);

    prune_before(&rig, "2026-12").await;
    rig.write(&[
        Ev {
            ins: D + 2,
            ..first
        },
        receipt.at(DECEMBER + 9, &numbers.id(), D + 2),
        other.at(NOVEMBER + 9, &numbers.id(), D + 2),
        other.at(DECEMBER + 9, &numbers.id(), D + 2),
    ])
    .await;
    rig.run(D + 2).await;
    let again = format!("202612 {} 1 1", D + 2);
    let want = [november, december, again];
    assert_eq!(rig.read(rows).await, want, "the day job");
    for nth in ["first", "second"] {
        run(&rig, &TABLES, Removed::Keep, D + 2, ONE).await;
        assert_eq!(rig.read(rows).await, want, "the {nth} rebuild");
    }
    let plan = rebuild::leaving(rig.job(), "zap_invoice").await.unwrap();
    assert_eq!((plan.months, plan.rows), (vec![202_611], 1));
    assert_eq!(plan.tables, TABLES[1..]);
    assert_eq!(plan.depends_on, Some("the first receipt of its invoice"));
    run(
        &rig,
        &["zap_invoice"],
        Removed::Drop(&[202_611]),
        D + 2,
        ONE,
    )
    .await;
    let [_, _, again] = want;
    let want = [format!("202612 {} 1 0", D + 1), again];
    assert_eq!(rig.read(rows).await, want, "the month dropped");
    run(&rig, &TABLES, Removed::Keep, D + 2, ONE).await;
    assert_eq!(rig.read(rows).await, want, "the rebuild after it");
}

// Property: a run that drops a removed month and stops when the invoices of the month are gone leaves no row of that month,
// so the next rebuild, which asks nobody, counts each invoice once. Source of truth: the receipts written here.
#[tokio::test]
async fn a_dropped_month_and_a_stop() {
    let rig = new_rig().await;
    let numbers = &mut Numbers(1_202);
    let receipt = Receipt::new(&format!("lnbc10n1{}", data(numbers)), 1_000);
    rig.write(&[
        receipt.at(NOVEMBER, &numbers.id(), D),
        receipt.at(DECEMBER, &numbers.id(), D + 1),
    ])
    .await;
    rig.run(D + 1).await;
    prune_before(&rig, "2026-12").await;

    let in_place = Notify::new();
    let tell = |said| {
        if matches!(said, Said::InPlace) {
            in_place.notify_one();
        }
    };
    let asked = rebuild::asked(rig.job(), "zap_month", &[202_611], after(D + 1), ONE, &tell);
    tokio::select! {
        _ = rig.beside_collect(Box::pin(asked)) => panic!("the run ended before the test stopped it"),
        () = in_place.notified() => {}
    }
    let invoices = "SELECT count() FROM zap_invoice WHERE first.2 < 1796083200";
    assert_eq!(rig.read(invoices).await, ["0"], "the first of the three");

    // The locks of the stopped run end with its session.
    let next = async {
        loop {
            let run = rebuild::run(rig.job(), &TABLES, Removed::Keep, after(D + 1), ONE);
            if let Some(report) = run.await.unwrap() {
                break report;
            }
        }
    };
    let report = rig.beside_collect(Box::pin(next)).await;
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    for counts in [
        "zap_month FINAL WHERE target_type = 'p'",
        "zap_signer_month FINAL",
    ] {
        let rows = format!("SELECT month, ins, receipts, repeated FROM {counts} ORDER BY month");
        let once = [format!("202612 {} 1 0", D + 1)];
        assert_eq!(rig.read(&rows).await, once, "{counts}");
    }
}

// Property: after a restore, which leaves the statistics with no row, an invoice that counted in a removed month is not
// counted again in the month of a later receipt: the rebuild takes the removed month of the three tables from its copies.
// Source of truth: the rows before the prune.
#[tokio::test]
async fn an_invoice_of_a_removed_month_after_a_restore() {
    let rig = new_rig().await;
    let numbers = &mut Numbers(2_751);
    let receipt = Receipt::new(&format!("lnbc10n1{}", data(numbers)), 1_000);
    rig.write(&[
        receipt.at(NOVEMBER, &numbers.id(), D),
        receipt.at(DECEMBER, &numbers.id(), D + 1),
    ])
    .await;
    rig.run(D + 1).await;
    let rows = "SELECT month, ins, receipts, repeated FROM zap_month FINAL WHERE target_type = 'p' ORDER BY month, ins";
    let before = rig.read(rows).await;
    let once = [format!("202611 {D} 1 0"), format!("202612 {} 0 1", D + 1)];
    assert_eq!(before, once);
    let signers = rig.read(SIGNERS).await;
    prune_before(&rig, "2026-12").await;
    for table in TABLES {
        rig.ch(&format!("TRUNCATE TABLE {table}")).await;
    }
    run(&rig, &TABLES, Removed::Keep, D + 1, ONE).await;
    assert_eq!(rig.read(rows).await, before);
    assert_eq!(rig.read(SIGNERS).await, signers);
}

// Property: a rebuild of any one of the three tables counts what the record still has: after `prune --author` took
// the receipt that counted, the next one of its invoice counts. Source of truth: the receipt that is left, written here.
#[tokio::test]
async fn one_table_after_a_prune() {
    let numbers = &mut Numbers(889);
    for table in ["zap_month", "zap_signer_month", "zap_invoice"] {
        let rig = new_rig().await;
        rig.db.make_views().await;
        let receipt = Receipt::new(&format!("lnbc10n1{}", data(numbers)), 1_000);
        let first = Receipt {
            signer: hex32(0x52, 1),
            ..receipt.clone()
        }
        .at(NOVEMBER, &numbers.id(), D);
        rig.write(&[first.clone(), receipt.at(DECEMBER, &numbers.id(), D + 1)])
            .await;
        rig.run(D + 1).await;
        let signer = Action::Author(PubKey(
            hex::decode(&first.author).unwrap().try_into().unwrap(),
        ));
        let name = signer.name();
        let pruned = prune::apply(rig.db.store(), signer, Some(&name), false).await;
        assert_eq!(pruned.unwrap().events, Some(1));
        run(&rig, &[table], Removed::Keep, D + 1, ONE).await;
        let left = [format!("202612 {} 1 0", D + 1)];
        for counts in [
            "zap_month FINAL WHERE target_type = 'p'",
            "zap_signer_month FINAL",
        ] {
            let rows =
                format!("SELECT month, ins, receipts, repeated FROM {counts} ORDER BY month");
            assert_eq!(rig.read(&rows).await, left, "{table}: {counts}");
        }
    }
}

// Property: a day whose receipts do not fit one statement is counted in parts, and the rows are those of one statement.
// Source of truth: the run with no limit, and `system.query_log`.
#[tokio::test]
async fn cut_where_it_does_not_fit() {
    const RECEIPTS: u64 = 40_000;
    let rig = new_rig().await;
    // Each has its own invoice, and few keys: the invoices fill a statement, and the sum of its parts is small.
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content, content_len, level, ins) \
         SELECT 9735, SHA256(concat('s', toString(number % 10))), {T} + number % 86400, SHA256(toString(number)), \
                [['p', p], ['bolt11', concat('lnbc10n1', replaceAll(lower(hex(SHA256(concat('i', toString(number))))), '1', 'q'))], \
                 ['description', concat('{{\"kind\":9734,\"pubkey\":\"', p, '\",\"tags\":[[\"p\",\"', p, '\"]]}}')], \
                 ['P', lower(hex(SHA256(concat('a', toString(number % 10)))))]], '', 0, 'full', {D} \
         FROM (SELECT number, lower(hex(SHA256(concat('p', toString(number % 10))))) AS p FROM numbers({RECEIPTS})) \
         SETTINGS max_insert_threads = 1, max_memory_usage = 1000000000"
    ))
    .await;
    rig.run(D).await;
    let whole = [rig.read(MONTHS).await, rig.read(SIGNERS).await];
    assert_eq!((whole[0].len(), whole[1].len()), (20, 10));
    for kind in ["zap_month", "zap_signer_month"] {
        assert_eq!(sent(&rig, kind, 1).await.len(), 1, "{kind}");
    }
    for table in &TABLES[1..] {
        rig.ch(&format!("TRUNCATE TABLE {table}")).await;
        rig.checkpoint(table, D - 1, "ok").await;
    }
    let store = limited(&rig, &memory(18_000_000)).await;
    let report = day::run(rig.job_on(&store), after(D), ONE).await;
    let failed = report.unwrap().unwrap().failed;
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!([rig.read(MONTHS).await, rig.read(SIGNERS).await], whole);
    let sent = sent(&rig, "zap_month", 4).await;
    assert!(
        matches!(sent[1].code, 241 | 734),
        "the whole day does not fit: {:?}",
        sent[1].code
    );
}
