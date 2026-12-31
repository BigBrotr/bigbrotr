//! What the product answers. Every test here asks the one database that `script` has filled, and writes nothing there
//! (docs/spec/code.md#filled). All questions are one test program, so a hosted run fills it once, on one machine.

use bigbrotr_world::{Known, World, filled};

#[path = "questions/script.rs"]
mod script;

/// Asks `ask` in the world of `script`.
async fn asked(ask: impl AsyncFnOnce(&World)) {
    let (program, text) = (
        env!("CARGO_BIN_EXE_bigbrotr"),
        include_str!("questions/script.rs"),
    );
    filled(program, text, script::START, script::fill, ask).await;
}

/// Fills the database where it does not stand yet: the gate runs this one before all others.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fill() {
    asked(async |_| {}).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_of_the_last_30_days() {
    let question = ["stats", "events"];
    asked(async |w| {
        w.asks(question, Known::EventsByDay, "2026-03-11\t2026-04-09")
            .await
    })
    .await;
}
