//! The test world: a story of relays and authors with a known truth, played against the real binary and the real engines
//! (docs/spec/code.md#world). The stories are in `crates/bigbrotr/tests/world.rs`, where Cargo gives the path of the binary.
#![allow(clippy::panic, reason = "a failure of the world ends the story")]

use std::panic::{AssertUnwindSafe, resume_unwind};

use futures_util::FutureExt;

use crate::install::Backup;

mod close;
mod filled;
mod install;
mod proxy;
mod script;
mod truth;
mod world;

pub use filled::filled;
pub use script::{Moment, Post};
pub use truth::Known;
pub use world::{Author, Relay, World};

/// Plays the story `play` from the moment `start` against the binary `program`, then checks what holds at the end of every
/// story (`close`). It fails with all that was found, and what it made goes, also then.
pub async fn story(program: &str, start: &str, play: impl AsyncFnOnce(&World)) {
    let world = World::new(program, start, Backup::OnS3);
    let played = Box::pin(async {
        play(&world).await;
        close::checks(&world).await;
        world.is_right();
    });
    ended(&world, played).await;
}

/// Runs `played` in `world`, which goes then: a failure tells first what a person needs to see.
async fn ended(world: &World, played: impl Future<Output = ()>) {
    let played = AssertUnwindSafe(played).catch_unwind().await;
    if played.is_err() {
        world.tell();
    }
    world.clear().await;
    if let Err(failure) = played {
        resume_unwind(failure);
    }
}
