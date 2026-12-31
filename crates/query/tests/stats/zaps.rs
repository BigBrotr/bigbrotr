//! `stats zaps` (docs/spec/statistics.md#zap-month). The rows of the two tables are counted here from a list of receipts,
//! as the job counts them.

use super::*;
use bigbrotr_core::doc::ZapTarget;

/// A receipt: its month, its insert day, the byte of its signer, those of the receiver, the event and the sender that it
/// names, its class and its amount.
#[derive(Clone, Copy)]
struct Receipt {
    month: u32,
    ins: u16,
    signer: u8,
    names: [Option<u8>; 3],
    class: &'static str,
    msat: u64,
}

const CLASSES: [&str; 7] = [
    "counts",
    "invalid",
    "repeated",
    "implausible",
    "self",
    "receiver_signed",
    "unknown",
];

/// A receipt that counts, for the receiver `to`, with no event and no sender.
fn paid(month: u32, ins: u16, signer: u8, to: u8, msat: u64) -> Receipt {
    Receipt {
        month,
        ins,
        signer,
        names: [Some(to), None, None],
        class: "counts",
        msat,
    }
}

fn of_class(class: &'static str, receipt: Receipt) -> Receipt {
    Receipt { class, ..receipt }
}

fn hex(byte: u8) -> String {
    format!("{byte:02x}").repeat(32)
}

/// The rows of the job for `receipts`.
async fn write(db: &TempDb, receipts: &[Receipt]) {
    let mut named: BTreeMap<_, (Vec<u64>, [u64; 7], [u64; 7])> = BTreeMap::new();
    let mut signed: BTreeMap<_, [u64; 7]> = BTreeMap::new();
    for r in receipts {
        let class = CLASSES.iter().position(|c| *c == r.class).unwrap();
        signed.entry((r.month, r.signer, r.ins)).or_default()[class] += 1;
        for (kind, target) in ["p", "e", "P"].iter().zip(r.names) {
            let Some(target) = target else { continue };
            let row = named.entry((r.month, *kind, target, r.ins)).or_default();
            row.0.extend((r.class == "counts").then_some(r.msat));
            row.1[class] += 1;
            row.2[class] += r.msat;
        }
    }
    let months: Vec<String> = named
        .into_iter()
        .map(|((month, kind, target, ins), (amounts, n, msat))| {
            format!(
                "{month}, '{kind}', unhex('{}'), {ins}, {}, {}, {amounts:?}, {}, {}, {}, {}, {}, {}, {}",
                hex(target),
                n[0],
                msat[0],
                n[1],
                n[2],
                n[3],
                n[4],
                msat[4],
                n[5],
                msat[5]
            )
        })
        .collect();
    let signers: Vec<String> = signed
        .into_iter()
        .map(|((month, signer, ins), n)| {
            let n = n.map(|n| n.to_string()).join(", ");
            format!("{month}, unhex('{}'), {ins}, {n}", hex(signer))
        })
        .collect();
    let columns = "month, target_type, target, ins, receipts, msat, amounts, invalid, repeated, implausible, self_n, \
                   self_msat, recv_n, recv_msat";
    for (table, columns, rows) in [
        ("zap_month", columns, months),
        (
            "zap_signer_month",
            "month, signer, ins, receipts, invalid, repeated, implausible, self_n, recv_n, unknown",
            signers,
        ),
    ] {
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        if !rows.is_empty() {
            insert(db, table, columns, &rows).await;
        }
    }
}

/// The receipts of the world of all questions.
pub(super) async fn fill(db: &TempDb) {
    let named = |names, receipt| Receipt { names, ..receipt };
    write(
        db,
        &[
            paid(202_610, FIRST, 0x51, 0xb1, 21_000),
            named(
                [Some(0xb1), Some(0xe1), Some(0xa1)],
                paid(202_611, FIRST, 0x51, 0, 5_000),
            ),
            named(
                [Some(0xb1), Some(0xe1), Some(0xa1)],
                paid(202_611, D, 0x51, 0, 1_000),
            ),
            named(
                [Some(0xb2), None, Some(0xa1)],
                paid(202_611, D, 0x52, 0, 9_000),
            ),
            of_class("self", paid(202_611, D, 0x52, 0xb2, 7_000)),
        ],
    )
    .await;
}

/// A database whose zap tables are closed at `D`, with `receipts`.
async fn with(receipts: &[Receipt]) -> TempDb {
    let db = database().await;
    // the first insert day of the record
    insert(
        &db,
        "kind_day",
        "day, kind, ins, n, bytes",
        &[&format!("20785, 1, {FIRST}, 1, 1")],
    )
    .await;
    write(&db, receipts).await;
    close(&db, &["kind_day", "zap_month", "zap_signer_month"], D).await;
    db
}

const NUMBERS: [&str; 5] = ["month", "target_type", "target", "receipts", "msat"];

// Property (`stats::zaps_top10_share`): the share is of the ten signers with the most receipts that count over the whole
// period, whatever the target, the type, the month of the page or the other classes; the tenth place that two signers share
// counts once. With one signer it is 1, and null, with no word, when no receipt of the period counts. Source of truth: the
// list of receipts, counted here.
#[tokio::test]
async fn zaps_top10_share() {
    // (month, insert day, how many) of 12 signers; the tenth and the eleventh have as many over the two months
    let many: [&[(u32, u16, u64)]; 12] = [
        &[(202_610, FIRST, 30), (202_611, D, 20)],
        &[(202_611, FIRST, 40)],
        &[(202_611, FIRST, 14), (202_611, D, 16)],
        &[(202_610, FIRST, 20)],
        &[(202_611, D, 10)],
        &[(202_611, FIRST, 9)],
        &[(202_610, D, 8)],
        &[(202_611, FIRST, 7)],
        &[(202_611, FIRST, 6)],
        &[(202_610, FIRST, 5)],
        &[(202_611, FIRST, 5)],
        &[(202_611, D, 2)],
    ];
    let signers = many.iter().zip(1_u8..);
    let mut receipts: Vec<Receipt> = signers
        .flat_map(|(of, signer)| of.iter().map(move |row| (signer, *row)))
        .flat_map(|(signer, (month, ins, n))| {
            // two receivers in turn
            (0..n).map(move |i| paid(month, ins, signer, 0xb1 + u8::from(i % 2 == 0), 1_000))
        })
        .collect();
    // a signer of many receipts that do not count is none of the ten
    receipts.extend([of_class("invalid", paid(202_611, D, 0x99, 0xb1, 0)); 300]);
    let db = with(&receipts).await;
    let q = query(&db).await;
    let direct = |months: [u32; 2], day: u16| {
        let mut by_signer: BTreeMap<u8, u64> = BTreeMap::new();
        for r in &receipts {
            if r.class == "counts" && (months[0]..=months[1]).contains(&r.month) && r.ins <= day {
                *by_signer.entry(r.signer).or_default() += 1;
            }
        }
        let mut n: Vec<u64> = by_signer.into_values().collect();
        n.sort_unstable();
        let all: u64 = n.iter().sum();
        let largest: u64 = n.iter().rev().take(10).sum();
        bigbrotr_core::doc::share(largest, all)
    };
    let whole_period = direct([202_610, 202_611], D);
    assert_eq!(whole_period, Some(185.0 / 192.0));
    let key = hex(0xb2);
    for (command, want) in [
        ("zaps".to_owned(), whole_period),
        ("zaps --target-type p".to_owned(), whole_period),
        ("zaps --target-type e".to_owned(), whole_period),
        (format!("zaps --target {key}"), whole_period),
        (format!("zaps --target {}", hex(0x01)), whole_period),
        (
            format!("zaps --month 2026-11 --target {key}"),
            direct([202_611, 202_611], D),
        ),
        (
            "zaps --as-of 2026-12-06".to_owned(),
            direct([202_610, 202_611], FIRST),
        ),
        ("zaps --until 2026-09".to_owned(), None),
    ] {
        let doc = whole(&db, &q, &command).await;
        assert_eq!(doc["top10_signer_share"], json!(want), "{command}");
        assert_eq!(
            (&doc["verified"], &doc["missing"]),
            (&json!(false), &json!({}))
        );
    }
    let of_page = ask(&db, &q, "zaps", page(1, None)).await.unwrap();
    assert_eq!(of_page["top10_signer_share"], json!(whole_period));

    let one = with(&[
        paid(202_611, D, 1, 0xb1, 1_000),
        of_class("invalid", paid(202_610, D, 2, 0xb1, 0)),
    ])
    .await;
    let q = query(&one).await;
    let doc = whole(&one, &q, "zaps").await;
    assert_eq!(doc["top10_signer_share"], 1.0);
    let none = whole(&one, &q, "zaps --month 2026-10").await;
    assert_eq!(
        (&none["top10_signer_share"], &none["missing"]),
        (&Value::Null, &json!({}))
    );
    let want = json!([["2026-10", null, null, 0, 0]]);
    assert_eq!(items(&none, &NUMBERS), want);
    assert_eq!(none["items"][0]["p50_msat"], Value::Null);
}

// Property: with no target an item is a month with each of its receipts once; with a type, or a target, the items of a
// month are the receivers, the events and the senders, each by its amount, the largest first, then by the bytes of the
// target; pages of any size give each item once in that order, and one more insert day changes no page of a walk. A key
// written as npub is no event. A visitor gets the same. The view `bb.zap_month` has the same numbers. Source of truth: the
// receipts by hand.
#[tokio::test]
async fn zaps_order_and_pages() {
    let mut receipts = vec![
        paid(202_610, D, 1, 0xb9, 1_000),
        // two receivers with one amount, and one with a smaller amount in more receipts
        paid(202_611, D, 1, 0xb3, 5_000),
        paid(202_611, D, 1, 0xb2, 5_000),
        paid(202_611, FIRST, 1, 0xb1, 2_000),
        paid(202_611, D, 1, 0xb1, 2_999),
        // no receipt that counts
        of_class("implausible", paid(202_611, D, 1, 0xb0, 2_000_000_000)),
        of_class("invalid", paid(202_611, D, 1, 0xaf, 0)),
        // stored without its tags: it names nobody
        Receipt {
            names: [None; 3],
            ..of_class("unknown", paid(202_611, D, 1, 0, 0))
        },
    ];
    receipts[1].names = [Some(0xb3), Some(0xe1), Some(0xb1)];
    let db = with(&receipts).await;
    db.make_views().await;
    let q = query(&db).await;

    let months = whole(&db, &q, "zaps").await;
    let want = json!([
        ["2026-10", null, null, 1, 1000],
        ["2026-11", null, null, 4, 14999]
    ]);
    assert_eq!(items(&months, &NUMBERS), want);
    let november = json!({
        "month": "2026-11", "target_type": null, "target": null, "receipts": 4, "msat": 14999, "p50_msat": 2999,
        "invalid": 1, "repeated": 0, "implausible": 1, "self": {"count": 0, "msat": 0},
        "receiver_signed": {"count": 0, "msat": 0}, "unknown": 1, "missing": {},
    });
    assert_eq!(months["items"][1], november);

    let receivers = whole(&db, &q, "zaps --target-type p").await;
    let of_november = [
        json!(["2026-11", "p", hex(0xb2), 1, 5000]),
        json!(["2026-11", "p", hex(0xb3), 1, 5000]),
        json!(["2026-11", "p", hex(0xb1), 2, 4999]),
        json!(["2026-11", "p", hex(0xaf), 0, 0]),
        json!(["2026-11", "p", hex(0xb0), 0, 0]),
    ];
    let mut want = vec![json!(["2026-10", "p", hex(0xb9), 1, 1000])];
    want.extend(of_november);
    assert_eq!(items(&receivers, &NUMBERS), json!(want));
    let unknown = items(&receivers, &["unknown"]);
    assert_eq!(unknown, json!([[0], [1], [1], [1], [1], [1]]));

    // the key b1 as a receiver and as a sender
    let key = whole(&db, &q, &format!("zaps --target {}", hex(0xb1))).await;
    let want = json!([
        ["2026-11", "p", hex(0xb1), 2, 4999],
        ["2026-11", "P", hex(0xb1), 1, 5000]
    ]);
    assert_eq!(items(&key, &NUMBERS), want);
    // the bech32 form of its 32 bytes
    let npub = "npub1kxcmrvd3kxcmrvd3kxcmrvd3kxcmrvd3kxcmrvd3kxcmrvd3kxcs8xte2t";
    let of_npub = whole(&db, &q, &format!("zaps --target {npub}")).await;
    assert_eq!(of_npub["items"], key["items"]);
    let event = whole(&db, &q, &format!("zaps --target {}", hex(0xe1))).await;
    let want = json!([["2026-11", "e", hex(0xe1), 1, 5000]]);
    assert_eq!(items(&event, &NUMBERS), want);

    let visitor = anonymous(&db).await;
    let commands = ["zaps", "zaps --target-type p"];
    for command in commands {
        let own = whole(&db, &q, command).await;
        assert_eq!(whole(&db, &visitor, command).await["items"], own["items"]);
    }
    let mut firsts = Vec::new();
    for command in commands {
        let all = whole(&db, &q, command).await["items"].clone();
        for limit in [1, 2, 3, 5, 6] {
            let mut walked = Vec::new();
            let mut next: Option<String> = None;
            loop {
                let doc = ask(&db, &q, command, page(limit, next.as_deref()));
                let doc = doc.await.unwrap();
                walked.extend(doc["items"].as_array().unwrap().clone());
                let after = doc["next"].as_str().map(str::to_owned);
                assert_eq!(
                    after.is_none(),
                    walked.len() == all.as_array().unwrap().len()
                );
                if limit == 1 && next.is_none() {
                    firsts.push((command, after.clone().unwrap(), all[1].clone()));
                }
                let Some(after) = after else { break };
                next = Some(after);
            }
            assert_eq!(json!(walked), all, "{command} by {limit}");
        }
    }

    let view = "SELECT toString(target_type), target, receipts, msat, p50_msat FROM bb.zap_month WHERE month = '2026-11-01' \
                AND target_type = 'p' ORDER BY msat DESC, target";
    let target = Target::of(db.store().clickhouse()).await.unwrap();
    let view = db.clickhouse().query(&target.statement(view));
    let view: Vec<(String, String, u64, u64, Option<u64>)> = view.fetch_all().await.unwrap();
    let fields = ["target_type", "target", "receipts", "msat", "p50_msat"];
    assert_eq!(
        json!(view),
        json!(items(&receivers, &fields).as_array().unwrap()[1..])
    );

    // a larger amount of one more insert day goes to its place, and not into a walk that began before
    write(&db, &[paid(202_610, D + 1, 1, 0xb4, 9_000)]).await;
    close(&db, &["kind_day", "zap_month", "zap_signer_month"], D + 1).await;
    for (command, next, second) in firsts {
        let doc = ask(&db, &q, command, page(1, Some(&next))).await.unwrap();
        assert_eq!(doc["items"][0], second, "{command}");
    }
    let now = ask(&db, &q, "zaps --target-type p", page(1, None)).await;
    assert_eq!(now.unwrap()["items"][0]["target"], hex(0xb4));
}

// Property: what no receipt can say is refused by name, and never with the text that was given: a target that is no key
// and no event, a secret key, an address, an event asked as a receiver and a key asked as an event; an insert day before the
// first one; a cursor of another target. Source of truth: docs/spec/api.md#errors.
#[tokio::test]
async fn zaps_refusals() {
    let secret = format!("nsec1{}", "q".repeat(58));
    let address = format!("30023:{}:post", hex(0xb1));
    for text in ["", "zz", "b1", &hex(0xb1)[1..], &secret, &address, "npub1x"] {
        let why = Zapped::parse(text).unwrap_err();
        assert!(text.is_empty() || !why.contains(text), "{why}");
    }

    let db = with(&[
        paid(202_611, D, 1, 0xb1, 1_000),
        paid(202_610, D, 1, 0xb1, 1_000),
    ])
    .await;
    let q = query(&db).await;
    let key = Zapped::Key(bigbrotr_core::PubKey([0xb1; 32]));
    let event = Zapped::Event(bigbrotr_core::EventId([0xb1; 32]));
    for (target, target_type) in [
        (key, ZapTarget::Event),
        (event, ZapTarget::Receiver),
        (event, ZapTarget::Sender),
    ] {
        let ask = ZapsAsk {
            target: Some(target),
            target_type: Some(target_type),
            ..ZapsAsk::default()
        };
        let (kind, problem) = refused(stats::zaps(&q, &ask, WHOLE, ANSWER).await);
        assert_eq!(kind, "invalid-filter");
        assert_eq!(problem["errors"][0]["field"], "target_type");
    }
    let (kind, problem) = refused(ask(&db, &q, "zaps --as-of 2026-12-05", WHOLE).await);
    assert_eq!(
        (kind.as_str(), &problem["available"]["from"]),
        ("cut-not-kept", &json!("2026-12-06"))
    );
    let command = format!("zaps --target {}", hex(0xb1));
    let first = ask(&db, &q, &command, page(1, None)).await.unwrap();
    let next = first["next"].as_str();
    let other = ask(&db, &q, "zaps", page(1, next)).await;
    assert_eq!(refused(other).0, "cursor-filter-mismatch");
}

// Property: a month with receipts that are stored without their tags is in every answer, with their number: whole, by
// type, and of one target, on pages of any size, also one that ends inside a month. Where none of its other receipts is what was asked, it is one item with
// the type and the target that were asked, and each number is null and `not_measured`, never a 0; beside a number it is in
// the items of that number. A month with none of them that has no such target has no item. Source of truth: the receipts
// written here, and docs/spec/api.md#res-stats.
#[tokio::test]
async fn zaps_name_the_unknown_month() {
    let bare = |month| Receipt {
        names: [None; 3],
        ..of_class("unknown", paid(month, D, 1, 0, 0))
    };
    let db = with(&[
        paid(202_607, D, 1, 0xb2, 1_000),
        bare(202_608),
        bare(202_608),
        paid(202_609, D, 1, 0xb1, 2_000),
        paid(202_609, D, 1, 0xb3, 500),
        paid(202_609, D, 1, 0xb4, 400),
        bare(202_610),
        paid(202_610, D, 1, 0xb2, 3_000),
        paid(202_610, D, 1, 0xb3, 700),
        bare(202_610),
        bare(202_610),
        paid(202_611, D, 1, 0xb1, 4_000),
        bare(202_612),
    ])
    .await;
    let q = query(&db).await;
    let [one, two, three, four] = [0xb1, 0xb2, 0xb3, 0xb4].map(hex);
    let not = Value::Null;
    let of_two = format!("zaps --target {two}");
    let of_type = format!("zaps --target-type p --target {one}");
    let cases = [
        (
            "zaps",
            json!([
                ["2026-07", not, not, 1, 1_000, 0],
                ["2026-08", not, not, not, not, 2],
                ["2026-09", not, not, 3, 2_900, 0],
                ["2026-10", not, not, 2, 3_700, 3],
                ["2026-11", not, not, 1, 4_000, 0],
                ["2026-12", not, not, not, not, 1]
            ]),
        ),
        (
            "zaps --target-type p",
            json!([
                ["2026-07", "p", two, 1, 1_000, 0],
                ["2026-08", "p", not, not, not, 2],
                ["2026-09", "p", one, 1, 2_000, 0],
                ["2026-09", "p", three, 1, 500, 0],
                ["2026-09", "p", four, 1, 400, 0],
                ["2026-10", "p", two, 1, 3_000, 3],
                ["2026-10", "p", three, 1, 700, 3],
                ["2026-11", "p", one, 1, 4_000, 0],
                ["2026-12", "p", not, not, not, 1]
            ]),
        ),
        // no receipt here names an event
        (
            "zaps --target-type e",
            json!([
                ["2026-08", "e", not, not, not, 2],
                ["2026-10", "e", not, not, not, 3],
                ["2026-12", "e", not, not, not, 1]
            ]),
        ),
        (
            &of_type,
            json!([
                ["2026-08", "p", one, not, not, 2],
                ["2026-09", "p", one, 1, 2_000, 0],
                ["2026-10", "p", one, not, not, 3],
                ["2026-11", "p", one, 1, 4_000, 0],
                ["2026-12", "p", one, not, not, 1]
            ]),
        ),
        (
            &of_two,
            json!([
                ["2026-07", "p", two, 1, 1_000, 0],
                ["2026-08", not, two, not, not, 2],
                ["2026-10", "p", two, 1, 3_000, 3],
                ["2026-12", not, two, not, not, 1]
            ]),
        ),
    ];
    let fields = [
        "month",
        "target_type",
        "target",
        "receipts",
        "msat",
        "unknown",
    ];
    let numbers = [
        "receipts",
        "msat",
        "p50_msat",
        "invalid",
        "repeated",
        "implausible",
        "self",
        "receiver_signed",
    ];
    for (command, want) in cases {
        let doc = whole(&db, &q, command).await;
        assert_eq!(items(&doc, &fields), want, "{command}");
        assert_eq!(doc["missing"], json!({}), "{command}");
        for item in doc["items"].as_array().unwrap() {
            let is_told = item["missing"].as_object().unwrap();
            if item["receipts"].is_null() {
                assert!(numbers.iter().all(|n| item[n].is_null()), "{item}");
                assert_eq!(is_told.len(), numbers.len(), "{item}");
                assert!(
                    numbers.iter().all(|n| is_told[*n] == "not_measured"),
                    "{item}"
                );
            } else {
                assert!(is_told.is_empty(), "{item}");
            }
        }
        for limit in 1..=10 {
            let mut walked = Vec::new();
            let mut next: Option<String> = None;
            loop {
                let doc = ask(&db, &q, command, page(limit, next.as_deref()));
                let doc = doc.await.unwrap();
                walked.extend(doc["items"].as_array().unwrap().clone());
                next = doc["next"].as_str().map(str::to_owned);
                if next.is_none() {
                    break;
                }
            }
            assert_eq!(json!(walked), doc["items"], "{command} by {limit}");
        }
    }
}

// Property: what is not known is a word and never a 0: with kind 9735 at `skip` the list and the share are
// `not_collected`, at `meta` `not_measured`; a period whose receipts are all stored without their tags has no share, with
// the word; a period with none of them and none of the target is an empty list. Source of truth: docs/spec/api.md#res-stats.
#[tokio::test]
async fn zaps_not_known() {
    let bare = Receipt {
        names: [None; 3],
        ..of_class("unknown", paid(202_610, D, 1, 0, 0))
    };
    let db = with(&[bare, bare, paid(202_611, D, 1, 0xb1, 1_000)]).await;
    let q = query(&db).await;
    let nobody = format!("zaps --target {}", hex(0xb2));
    let doc = whole(&db, &q, &format!("{nobody} --month 2026-10")).await;
    let share = json!({"top10_signer_share": "not_measured"});
    assert_eq!(
        (&doc["items"][0]["unknown"], &doc["missing"]),
        (&json!(2), &share)
    );
    assert_eq!(doc["top10_signer_share"], Value::Null);
    let doc = whole(&db, &q, &nobody).await;
    assert_eq!(
        (&doc["top10_signer_share"], &doc["missing"]),
        (&json!(1.0), &json!({}))
    );
    let doc = whole(&db, &q, &format!("{nobody} --month 2026-11")).await;
    assert_eq!((&doc["items"], &doc["missing"]), (&json!([]), &json!({})));

    for (level, word) in [
        (Level::Skip, "not_collected"),
        (Level::Meta, "not_measured"),
    ] {
        let levels = [(Selector::Kind(Kind(9735)), level)];
        let q = query_storing(&db, KindPolicy::new(&levels, Level::Full).unwrap()).await;
        for command in ["zaps", "zaps --target-type p"] {
            let doc = whole(&db, &q, command).await;
            assert_eq!(
                (&doc["items"], &doc["top10_signer_share"], &doc["missing"]),
                (
                    &Value::Null,
                    &Value::Null,
                    &json!({"top10_signer_share": word, "items": word})
                )
            );
        }
    }
    let census = Collect {
        runs: false,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: Relays::Discovered,
    };
    let empty = database().await;
    let census = query_of(&empty, census).await;
    let doc = doc_of(stats::zaps(&census, &ZapsAsk::default(), WHOLE, ANSWER).await);
    let never = json!({"top10_signer_share": "not_collected", "items": "not_collected"});
    assert_eq!((&doc["items"], &doc["missing"]), (&Value::Null, &never));
}
