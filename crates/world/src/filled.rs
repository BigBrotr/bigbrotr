//! The filled database: a record that one story has made, and that every test of a question reads (docs/spec/code.md#filled).

use std::hash::{DefaultHasher, Hash, Hasher};

use bigbrotr_store::testkit::Making;

use crate::ended;
use crate::install::Backup;
use crate::world::World;

/// Asks `ask` in the world that `fill` tells from the moment `start`. The first call on these engines plays it, which takes
/// minutes, and the others wait for that and only read. `script` is the text of the file in which `fill` stands.
pub async fn filled(
    program: &str,
    script: &str,
    start: &str,
    fill: impl AsyncFnOnce(&World),
    ask: impl AsyncFnOnce(&World),
) {
    let mut fingerprint = DefaultHasher::new();
    (env!("WRITERS"), script).hash(&mut fingerprint);
    let name = format!("filled_{:016x}_counted", fingerprint.finish());
    let world = match World::standing(program, &name).await {
        Some(world) => world,
        None => made(program, &name, start, fill).await,
    };
    let asked = Box::pin(async {
        ask(&world).await;
        world.is_right();
    });
    ended(&world, asked).await;
}

/// Fills the pair `name`, when nobody did while this waited for the lock.
async fn made(program: &str, name: &str, start: &str, fill: impl AsyncFnOnce(&World)) -> World {
    let making = Making::of(name).await;
    if let Some(world) = World::standing(program, name).await {
        return world;
    }
    let world = World::new(program, start, Backup::None);
    let filling = Box::pin(async {
        fill(&world).await;
        world.is_right();
        world.stand(&making).await;
    });
    ended(&world, filling).await;
    let standing = World::standing(program, name).await;
    standing.unwrap_or_else(|| panic!("{name} was made and does not stand"))
}
