//! The stories of the test world (docs/spec/code.md#world): what a user reads after what happened to the relays.

use bigbrotr_world::{Known, Note, World, story};

async fn plays(start: &str, play: impl AsyncFnOnce(&World)) {
    story(env!("CARGO_BIN_EXE_bigbrotr"), start, play).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_that_comes_back_gives_what_it_got_meanwhile() {
    plays("day 1 11:55", async |w| {
        let (a, b, ann) = (w.relay("a").await, w.relay("b").await, w.author());
        let first = ann.note("day 1 11:59", "first");
        let missed = ann.note("day 1 12:19", "missed");
        a.gets(&first, "day 1 12:00:00.000").await;
        b.gets(&first, "day 1 12:00:01.500").await;
        b.away("day 1 12:10", "day 1 12:40");
        a.gets(&missed, "day 1 12:20").await;
        b.gets(&missed, "day 1 12:20").await;
        w.until("day 2 01:00").await;
        let relays = |of: &Note| Known::RelaysOf(of.id.clone());
        w.asks(
            ["event", &missed.id, "--relays"],
            relays(&missed),
            "2026-03-01 12:20:00.000",
        )
        .await;
        w.asks(
            ["event", &first.id, "--relays"],
            relays(&first),
            "2026-03-01 12:00:01.500",
        )
        .await;
        w.asks(
            ["relay", "show", &b.url(), "--sessions"],
            Known::Heard(b.index),
            "2026-03-01 12:40",
        )
        .await;
        w.asks(["stats", "events"], Known::EventsByDay, "2026-03-01\t2")
            .await;
    })
    .await;
}

/// What a count of the arrivals writes has one of these words.
const OF_THE_COUNT: &[&str] = &["arrival_spread", "counted"];
const SPREAD: [&str; 2] = ["stats", "arrival-spread"];

// One story for all that could count an event twice, for each of its days costs: maintain dies once at each statement of a
// count, an address turns out to be a second one of a relay, and a removed month comes again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_that_spreads_counts_once() {
    plays("day 1 11:55", async |w| {
        let [a, b, c] = [w.relay("a").await, w.relay("b").await, w.relay("c").await];
        let (inbox, ann) = (a.second_address("/inbox"), w.author());
        let old = ann.note("day -3 12:00", "of February");
        a.gets(&old, "day 1 12:00:00.000").await;
        b.gets(&old, "day 1 12:00:00.300").await;
        let two = ann.note("day 1 11:59", "on two relays");
        a.gets(&two, "day 1 12:01:00.000").await;
        b.gets(&two, "day 1 12:01:00.300").await;
        let one = ann.note("day 1 11:59", "on one relay");
        a.gets(&one, "day 1 12:02").await;
        let three = ann.note("day 1 11:59", "on three relays");
        a.gets(&three, "day 1 12:03:00.000").await;
        b.gets(&three, "day 1 12:03:02.000").await;
        c.gets(&three, "day 1 12:03:05.000").await;
        // One relay is 7 days late, and one a millisecond more.
        let late = ann.note("day 2 11:59", "late");
        b.gets(&late, "day 2 12:00:00.000").await;
        a.gets(&late, "day 9 12:00:00.000").await;
        c.gets(&late, "day 9 12:00:00.001").await;
        let all = w.until_killed_at(OF_THE_COUNT, "day 10 01:00").await;
        let days = w.until_killed_at(OF_THE_COUNT, "day 11 01:00").await;
        // The rows of the record, those that a removal took, and the name of both; of a day the rows and the name.
        assert_eq!((all, days), (3, 2));
        w.asks_now(SPREAD, Known::Spread, "2026-02\t2026-03").await;

        inbox.is_the_same_as(&a).await;
        w.until("day 13 04:00").await;
        w.removes_before("2026-03").await;
        a.gets(&old, "day 13 12:00:00.000").await;
        b.gets(&old, "day 13 12:00:05.000").await;
        w.until("day 22 04:00").await;
        w.asks(SPREAD, Known::Spread, "2026-02\t512\t8192").await;
    })
    .await;
}
