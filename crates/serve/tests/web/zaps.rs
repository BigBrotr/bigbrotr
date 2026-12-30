//! `/stats/zaps` (docs/spec/web.md#stats): what the receipts state is what the document says, and stands under the words
//! that a receipt is a claim. Over a socket.

use bigbrotr_core::doc::{MissingWord, thousands};
use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};
use bigbrotr_serve::{http, web};
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use crate::common::{OPS, asked, private, query_storing, start};
use crate::markup::{Tag, within};
use crate::questions::{document, documents, links, open, page, rows, words};
use crate::recorded::{AUTHOR, D, world_with};
use crate::world::ch;

const OTHER: &str = "2222222222222222222222222222222222222222222222222222222222222222";

/// The month of the recorded world, one before it with every class of receipts, and one before that whose receipts are stored
/// without their tags.
pub(crate) async fn receipts() -> TempDb {
    let db = world_with(&[]).await;
    let zaps = "zap_month (month, target_type, target, ins, receipts, msat, amounts, invalid, repeated, implausible, self_n, \
                self_msat, recv_n, recv_msat)";
    let signers = "zap_signer_month (month, signer, ins, receipts, invalid, repeated, implausible, self_n, recv_n, unknown)";
    for sql in [
        format!(
            "INSERT INTO {zaps} VALUES \
             (202610, 'p', unhex('{AUTHOR}'), {D}, 4, 100000021, [40000000, 30000000, 20000000, 10000021], 2, 1, 1, 2, 5000, 3, 7500), \
             (202610, 'p', unhex('{OTHER}'), {D}, 1, 2000, [2000], 0, 0, 0, 0, 0, 0, 0), \
             (202610, 'P', unhex('{AUTHOR}'), {D}, 1, 2000, [2000], 0, 0, 0, 0, 0, 0, 0), \
             (202610, 'e', unhex('{OTHER}'), {D}, 1, 2000, [2000], 0, 0, 0, 0, 0, 0, 0)"
        ),
        format!(
            "INSERT INTO {signers} VALUES (202610, repeat('a', 32), {D}, 5, 2, 1, 1, 2, 3, 4), \
             (202609, repeat('b', 32), {D}, 0, 0, 0, 0, 0, 0, 812)"
        ),
    ] {
        ch(&db, &sql).await;
    }
    db
}

/// An amount of a document in sats, to the millisatoshi.
fn sats(msat: &Value) -> String {
    match msat.as_u64() {
        None => "–".to_owned(),
        Some(msat) if msat % 1_000 == 0 => thousands(msat / 1_000),
        Some(msat) => format!("{}.{:03}", thousands(msat / 1_000), msat % 1_000),
    }
}

/// The cells of `item` after its name.
fn cells(item: &Value) -> Vec<String> {
    let n = |n: &Value| thousands(n.as_u64().unwrap());
    if item["receipts"].is_null() {
        let mut cells = vec![String::new(); 11];
        MissingWord::NotMeasured.label().clone_into(&mut cells[0]);
        cells[10] = n(&item["unknown"]);
        return cells;
    }
    let (own, by_receiver) = (&item["self"], &item["receiver_signed"]);
    vec![
        n(&item["receipts"]),
        sats(&item["msat"]),
        sats(&item["p50_msat"]),
        n(&own["count"]),
        sats(&own["msat"]),
        n(&by_receiver["count"]),
        sats(&by_receiver["msat"]),
        n(&item["implausible"]),
        n(&item["invalid"]),
        n(&item["repeated"]),
        n(&item["unknown"]),
    ]
}

fn months(page: &[Tag]) -> Vec<(String, Vec<String>)> {
    let rows = rows(page, "months").into_iter();
    rows.map(|row| (row[0].clone(), row[1..].to_vec()))
        .collect()
}

// Property (`web::zaps_page`): over the first amount stand the words "unverified", that a receipt is a claim, and the share of
// the largest signers; each month has the numbers of its item, the median beside the sum of what counts and beside no class;
// a month whose receipts all lack their tags is "not measured" and never 0; and the lists of the receivers, the events and the
// senders are those of their documents, each name the same page for itself. Source of truth: the documents that the page
// names, over the same socket, and docs/spec/web.md#stats.
#[tokio::test]
async fn the_amounts_are_claims_of_the_document() {
    let db = receipts().await;
    let addr = open(&db).await;
    let every = page(addr, "/stats/zaps").await;
    let doc = document(addr, &every, 0).await;
    let items = doc["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{doc}");
    let wanted: Vec<(String, Vec<String>)> = items
        .iter()
        .rev()
        .map(|item| (item["month"].as_str().unwrap().to_owned(), cells(item)))
        .collect();
    assert_eq!(months(&every), wanted);

    let text = words(within(&every, "main"));
    let mut from = 0;
    for part in [
        "How much money do zap receipts claim?",
        "Receipt amounts (unverified)",
        "A receipt is a claim of its publisher: it proves no payment.",
        "100.0 % of all the receipts that count in the period were signed by the 10 servers that signed the most.",
        "24 sats stated in November 2026",
        "3 receipts that count",
        "2 sats, the median of them",
    ] {
        let at = text[from..].find(part);
        from += at.unwrap_or_else(|| panic!("{part}, after {from}: {text}")) + part.len();
    }
    assert!(
        text.contains("2 receipts of November 2026 are stored without their tags"),
        "{text}"
    );
    let chart = rows(&every, "nums-over-time");
    let september = chart.iter().find(|row| row[0] == "2026-09").unwrap();
    assert_eq!(september[1], MissingWord::NotMeasured.label(), "{chart:?}");
    let october = chart.iter().find(|row| row[0] == "2026-10").unwrap();
    assert_eq!(october[1..4], ["100,002.02", "5", "20,000"], "{chart:?}");

    for (target_type, id, listed) in [("p", AUTHOR, 2), ("e", OTHER, 1), ("P", AUTHOR, 1)] {
        let target = format!("/stats/zaps?target_type={target_type}&until=2026-10");
        let list = page(addr, &target).await;
        assert_eq!(documents(&list).len(), 2, "{target}");
        let doc = document(addr, &list, 1).await;
        let items = doc["items"].as_array().unwrap();
        assert_eq!(items.len(), listed, "{target}: {doc}");
        assert_eq!(items[0]["target"], id, "{target}");
        let shown = rows(&list, "targets");
        let shown: Vec<&[String]> = shown.iter().map(|row| &row[1..]).collect();
        let wanted: Vec<Vec<String>> = items.iter().map(cells).collect();
        assert_eq!(shown, wanted, "{target}");
        // the months stay those of every receipt
        assert_eq!(months(&list).len(), 2, "{target}");
        let own = links(within(&list, "targets"));
        assert_eq!(own.len(), listed, "{target}: {own:?}");
        for href in own {
            let one = page(addr, href).await;
            let doc = document(addr, &one, 0).await;
            let items = doc["items"].as_array().unwrap();
            assert!(
                items
                    .iter()
                    .all(|item| item["target_type"] == target_type || item["receipts"].is_null()),
                "{href}: {doc}"
            );
            assert_eq!(months(&one).len(), items.len(), "{href}");
        }
    }

    // a key with no type is a receiver and a sender
    let both = page(addr, &format!("/stats/zaps?target={AUTHOR}")).await;
    let text = words(&both);
    for part in [
        "named as the receiver",
        "named as the sender",
        "its author page",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let wrong = asked(addr, "/stats/zaps?target=abc", OPS).await;
    assert_eq!(wrong.status, 400);
    assert!(
        wrong
            .text()
            .contains("The question has a value that cannot be read")
    );
}

// Property: with no amount the page says what there is none of: no receipt of a time that is known, none that names the key
// that was asked for, and "not known" where receipts of the time are stored without their tags, never "none" for those.
// Source of truth: docs/spec/api.md#zaps-unknown, and the rows of the fixture.
#[tokio::test]
async fn no_amount_says_what_is_known() {
    let db = receipts().await;
    let addr = open(&db).await;
    let nobody = "77".repeat(32);
    let bare = "stored without their tags: whom they name and what they state is not known.";
    for (query, words, is_known) in [
        (
            "month=2026-09".to_owned(),
            "No zap receipt that counts is known",
            false,
        ),
        (
            "month=2026-08".to_owned(),
            "No zap receipt that countsNone has a date from 1 August 2026",
            true,
        ),
        (
            format!("target={nobody}&month=2026-08"),
            "No zap receipt that counts names this idNone has a date",
            true,
        ),
        (
            format!("target={nobody}"),
            "No zap receipt that counts is known to name this id",
            false,
        ),
    ] {
        let page = page(addr, &format!("/stats/zaps?{query}")).await;
        let text = self::words(within(&page, "main"));
        assert!(text.contains(words), "{query}: {text}");
        assert_eq!(
            text.contains("None has a date"),
            is_known,
            "{query}: {text}"
        );
        assert_eq!(text.contains(bare), !is_known, "{query}: {text}");
    }
}

// Property: a month with receipts that are not known has no "no receipt seen" on the chart of a type that has no other receipt
// in it: one of the unknown can be of it. Source of truth: docs/spec/api.md#zaps-unknown, and the rows written here.
#[tokio::test]
async fn an_unknown_receipt_can_be_of_each_type() {
    let db = receipts().await;
    let zap =
        "INSERT INTO zap_month (month, target_type, target, ins, receipts, msat, amounts) VALUES";
    let both = "33".repeat(32);
    let sql = format!(
        "{zap} (202610, 'p', unhex('{both}'), {D}, 1, 3000, [3000]), (202611, 'P', unhex('{both}'), {D}, 1, 4000, [4000])"
    );
    ch(&db, &sql).await;
    let addr = open(&db).await;
    let page = page(addr, &format!("/stats/zaps?target={both}")).await;
    let shown = rows(&page, "nums-over-time");
    for (month, number) in [("2026-10", "3"), ("2026-11", "4")] {
        let row = shown.iter().find(|row| row[0] == month).unwrap();
        assert!(row.iter().any(|cell| cell == number), "{row:?}");
        let of = |words: &str| row.iter().filter(|cell| *cell == words).count();
        assert_eq!(of("not measured by this installation"), 1, "{row:?}");
        assert_eq!(of("no receipt seen"), 0, "{row:?}");
    }
}

// Property: an amount of less than a sat is no 0. Source of truth: the row written here, 500 msat.
#[tokio::test]
async fn less_than_a_sat_is_no_zero() {
    let db = receipts().await;
    let zap =
        "INSERT INTO zap_month (month, target_type, target, ins, receipts, msat, amounts) VALUES";
    let signer = "INSERT INTO zap_signer_month (month, signer, ins, receipts) VALUES";
    for sql in [
        format!("{zap} (202608, 'p', unhex(repeat('78', 32)), {D}, 1, 500, [500])"),
        format!("{signer} (202608, repeat('c', 32), {D}, 1)"),
    ] {
        ch(&db, &sql).await;
    }
    let addr = open(&db).await;
    let page = page(addr, "/stats/zaps?month=2026-08").await;
    let text = words(within(&page, "main"));
    assert!(text.contains("0.500 sats stated in August 2026"), "{text}");
}

// Property (`web::the_largest_address_has_its_budget`): a list has the 50 largest targets and at most 100 KB, whatever `limit`
// the reader asks for. Source of truth: docs/spec/web.md#speed.
#[tokio::test]
async fn a_full_list_has_its_budget() {
    let db = receipts().await;
    let many = format!(
        "INSERT INTO zap_month (month, target_type, target, ins, receipts, msat, amounts, invalid, repeated, implausible, self_n, \
                                self_msat, recv_n, recv_msat) \
         SELECT 202611, 'p', SHA256(toString(number)), {D}, 123456, 1234567890123456, [1234567890123], 123456, 123456, 123456, \
                123456, 1234567890123, 123456, 1234567890123 FROM numbers(500)"
    );
    ch(&db, &many).await;
    let addr = open(&db).await;
    let list = page(addr, "/stats/zaps?target_type=p&limit=500").await;
    assert_eq!(rows(&list, "targets").len(), 50);
    assert_eq!(
        document(addr, &list, 1).await["items"]
            .as_array()
            .unwrap()
            .len(),
        50
    );
}

// Property (`web::zaps_page`): where kind 9735 is not collected, or stored without its tags, the page says that word and shows
// no amount. Source of truth: docs/spec/web.md#states.
#[tokio::test]
async fn receipts_that_are_not_read_have_no_amount() {
    let db = receipts().await;
    for (level, word) in [
        (Level::Skip, "not collected"),
        (Level::Meta, "not measured"),
    ] {
        let store = db.store_as(&db.reader().await).await;
        let policy = KindPolicy::new(&[(Selector::Kind(Kind(9_735)), level)], Level::Full).unwrap();
        let core = query_storing(&db, store, policy).await;
        let pages = web::with_api(web::pages());
        let addr = start(private(&db, core).await, http::api(), pages).await;
        let page = page(addr, "/stats/zaps").await;
        let text = words(&page);
        assert!(
            text.contains(&format!("The amounts of the receipts: {word}")),
            "{text}"
        );
        assert!(text.contains("it proves no payment"), "{text}");
        assert!(!text.contains("sats stated in"), "{text}");
        assert!(
            page.iter().all(|tag| tag.get("id") != Some("months")),
            "{text}"
        );
    }
}
