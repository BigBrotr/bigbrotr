//! The stories of the test world (docs/spec/code.md#world): what a user reads after what happened to the relays.

use bigbrotr_world::{Known, Post, World, story};

const BIGBROTR: &str = env!("CARGO_BIN_EXE_bigbrotr");

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_that_comes_back_gives_what_it_got_meanwhile() {
    story(BIGBROTR, "day 1 11:55", async |w| {
        let (a, b, ann) = (w.relay("a").await, w.relay("b").await, w.author());
        let first = ann.note("day 1 11:59", "first");
        let missed = ann.note("day 1 12:19", "missed");
        a.gets(&first, "day 1 12:00:00.000").await;
        b.gets(&first, "day 1 12:00:01.500").await;
        b.away("day 1 12:10", "day 1 12:40");
        a.gets(&missed, "day 1 12:20").await;
        b.gets(&missed, "day 1 12:20").await;
        w.until("day 2 01:00").await;
        asks_who_has(w, &missed, "2026-03-01 12:20:00.000").await;
        asks_who_has(w, &first, "2026-03-01 12:00:01.500").await;
        let sessions = ["relay", "show", &b.url(), "--sessions"];
        w.asks(sessions, Known::Heard(b.index), "2026-03-01 12:40")
            .await;
        asks_events_by_day(w, "2026-03-01\t2").await;
    })
    .await;
}

/// Faults that need two rare events at once, too rare for a story to wait for. So each is planted: what it leaves in
/// ClickHouse, or what a reader sees there while it lasts. One is a check that is refused, and has to say so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_checks_find_nine_planted_faults() {
    story(BIGBROTR, "day 1 11:55", async |w| {
        let (a, ann) = (w.relay("a").await, w.author());
        let cut = ann.note("day 1 11:56", "its import was cut");
        let early = ann.note("day 1 11:57", "imported before the clock went back");
        let hidden = ann.note("day 1 11:58", "the index is made again");
        let deleted = ann.note("day 1 11:59", "its author asks to delete it");
        let request = ann.deletes(&deleted, "day 1 12:04");
        a.gets(&cut, "day 1 12:00").await;
        a.gets(&early, "day 1 12:01").await;
        a.gets(&hidden, "day 1 12:02").await;
        a.gets(&deleted, "day 1 12:03").await;
        a.gets(&request, "day 1 12:04").await;
        w.until("day 2 01:00").await;
        asks_who_has(w, &cut, "2026-03-01 12:00:00.000").await;
        asks_who_has(w, &early, "2026-03-01 12:01:00.000").await;
        asks_who_has(w, &hidden, "2026-03-01 12:02:00.000").await;
        let of_ann = format!(r#"{{"authors":["{}"]}}"#, deleted.by);
        w.asks(["query", &of_ann], Known::PostsOf(deleted.by.clone()), "its author asks").await;
        asks_events_by_day(w, "2026-03-01\t4").await;

        let id = |post: &Post| format!("unhex('{}')", post.id);
        let gone = |table, what: String| format!("DELETE FROM {table} WHERE {what}");
        w.plant(
            "a body with no sighting, of an import that a prune took out in part",
            &[gone("sightings", format!("id = {}", id(&cut)))],
            &format!("event {} --relays: /presence/served", cut.id),
        )
        .await;
        w.plant(
            "a body of the day before with no sighting, as the clock went back over midnight in an import",
            &[
                gone("sightings", format!("id = {}", id(&early))),
                format!(
                    "INSERT INTO events SELECT * REPLACE (ins - 1 AS ins) FROM events WHERE id = {}",
                    id(&early)
                ),
            ],
            "2 events have no sighting", // this one, and that of the fault before
        )
        .await;
        w.plant(
            "an event with no row in the order of arrival, as its rebuild took a running collect for a stopped one",
            &[gone("by_arrival", format!("id8 = substring({}, 1, 8)", id(&cut)))],
            "by_arrival had ",
        )
        .await;
        w.plant(
            "a day of active authors counted from a list that had lost a part",
            &["TRUNCATE TABLE author_day".to_owned()],
            "active_authors had ",
        )
        .await;
        w.plant(
            "an answer that counts a day more than it says, as its count ended between two reads",
            &["INSERT INTO derived_state SELECT * REPLACE (done_ins - 1 AS done_ins, \
               updated + INTERVAL 1 MILLISECOND AS updated) FROM derived_state FINAL WHERE tbl = 'kind_day'"
                .to_owned()],
            "stats events: /complete_to",
        )
        .await;
        w.plant(
            "an event that its author asked to delete, shown with no mark while the requests are counted again",
            &[gone("deletion", format!("target = {}", id(&deleted)))],
            "/marks/deletion_requested is false, not true",
        )
        .await;
        w.plant(
            "an event that nobody finds while the index of the ids is made again",
            &[gone("id_index", format!("id8 = substring({}, 1, 8)", id(&hidden)))],
            &format!("bigbrotr event {} --relays --json: exit status", hidden.id),
        )
        .await;
        w.plant(
            "a statistic that cannot be counted again: its rows stay as they are, and only the command says so",
            &["ALTER TABLE relay_day ADD CONSTRAINT none CHECK relay < 0".to_owned()],
            "bigbrotr rebuild relay_day --json: exit status",
        )
        .await;
        w.plant(
            "a key twice in the ranking, as a prune of its author ran beside the end of a run",
            &[format!("INSERT INTO rank (run, pubkey) SELECT 1, unhex('{}') FROM numbers(2)", cut.by)],
            "rank has 2 rows of one key",
        )
        .await;
    })
    .await;
}

async fn asks_who_has(w: &World, post: &Post, says: &'static str) {
    let who = Known::RelaysOf(post.id.clone());
    w.asks(["event", &post.id, "--relays"], who, says).await;
}

async fn asks_events_by_day(w: &World, says: &'static str) {
    w.asks(["stats", "events"], Known::EventsByDay, says).await;
}
