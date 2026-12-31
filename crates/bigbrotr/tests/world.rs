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
        let relays = |of: &Note| Known::RelaysOf(of.clone());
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

/// Every statement of a count of the arrivals has one of these words.
const OF_THE_COUNT: &[&str] = &["arrival_spread", "counted"];
const SPREAD: [&str; 2] = ["stats", "arrival-spread"];

// The days that are over count one by one after the first count of all, and maintain dies once at each statement of both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_that_spreads_counts_once_however_often_maintain_dies() {
    plays("day 1 11:55", async |w| {
        let [a, b, c] = [w.relay("a").await, w.relay("b").await, w.relay("c").await];
        let ann = w.author();
        let two = ann.note("day 1 11:59", "on two relays");
        a.gets(&two, "day 1 12:00:00.000").await;
        b.gets(&two, "day 1 12:00:00.300").await;
        a.gets(&ann.note("day 1 11:59", "on one relay"), "day 1 12:01")
            .await;
        let three = ann.note("day 1 11:59", "on three relays");
        a.gets(&three, "day 1 12:02:00.000").await;
        b.gets(&three, "day 1 12:02:02.000").await;
        c.gets(&three, "day 1 12:02:05.000").await;
        // One relay is 7 days late, and one a millisecond more.
        let late = ann.note("day 2 11:59", "late");
        b.gets(&late, "day 2 12:00:00.000").await;
        a.gets(&late, "day 9 12:00:00.000").await;
        c.gets(&late, "day 9 12:00:00.001").await;
        let all = w.until_killed_at(OF_THE_COUNT, "day 10 01:00").await;
        let days = w.until_killed_at(OF_THE_COUNT, "day 11 01:00").await;
        assert!(all > days && days >= 5, "killed {all} and {days} times");
        w.asks(SPREAD, Known::Spread, "2026-03\t512").await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_address_that_is_found_later_is_no_second_relay() {
    plays("day 1 11:55", async |w| {
        let (a, b, ann) = (w.relay("a").await, w.relay("b").await, w.author());
        let inbox = a.second_address("/inbox");
        a.gets(&ann.note("day 1 11:59", "on one relay"), "day 1 12:00")
            .await;
        let two = ann.note("day 1 11:59", "on two relays");
        a.gets(&two, "day 1 12:01:00.000").await;
        b.gets(&two, "day 1 12:01:02.000").await;
        let next = ann.note("day 3 11:59", "two days later");
        b.gets(&next, "day 3 12:00:00.000").await;
        a.gets(&next, "day 3 12:00:00.300").await;
        w.until("day 10 04:00").await;
        w.asks_now(SPREAD, Known::Spread, "2026-03\t2048").await;
        inbox.is_the_same_as(&a).await;
        w.until("day 12 04:00").await;
        w.asks(SPREAD, Known::Spread, "2026-03\t512").await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_of_a_removed_month_that_comes_again_counts_once() {
    plays("day 1 11:55", async |w| {
        let (a, b, ann) = (w.relay("a").await, w.relay("b").await, w.author());
        let old = ann.note("day -3 12:00", "of February");
        a.gets(&old, "day 1 12:00:00.000").await;
        b.gets(&old, "day 1 12:00:00.300").await;
        let new = ann.note("day 1 11:59", "of March");
        a.gets(&new, "day 1 12:01:00.000").await;
        b.gets(&new, "day 1 12:01:02.000").await;
        w.until("day 10 04:00").await;
        w.runs(["prune", "--before", "2026-03", "--confirm=2026-03"])
            .await;
        w.restarts_collect().await;
        a.gets(&old, "day 10 12:00:00.000").await;
        b.gets(&old, "day 10 12:00:05.000").await;
        w.until("day 19 04:00").await;
        w.asks(SPREAD, Known::Spread, "2026-02\t2026-03").await;
    })
    .await;
}
