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
