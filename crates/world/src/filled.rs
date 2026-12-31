//! The filled database: a record that one story has made, and that every test of a question reads (docs/spec/code.md#filled).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use bigbrotr_store::testkit::Making;

use crate::ended;
use crate::install::Backup;
use crate::world::World;

/// What decides the rows of a record: a change there makes a new one. What only reads it is not here.
const WRITERS: [&str; 10] = [
    "migrations",
    "crates/core/src",
    "crates/net/src",
    "crates/store/src",
    "crates/census/src",
    "crates/jobs/src",
    "crates/jobs/sql",
    "crates/world/src",
    "crates/bigbrotr/src/collect",
    "crates/bigbrotr/src/maintain",
];

/// Asks `ask` in the world that `fill` tells from the moment `start`. The first call on these engines plays it, which takes
/// minutes, and the others wait for that and only read. `script` is the text of the file in
/// which `fill` stands.
pub async fn filled(
    program: &str,
    script: &str,
    start: &str,
    fill: impl AsyncFnOnce(&World),
    ask: impl AsyncFnOnce(&World),
) {
    let name = format!("filled_{:016x}_counted", fingerprint(script));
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

/// A number for the text of every file that decides the rows, and for `script`.
fn fingerprint(script: &str) -> u64 {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for folder in WRITERS {
        files_in(&root.join(folder), &mut files);
    }
    files.sort();
    let mut number = DefaultHasher::new();
    script.hash(&mut number);
    for file in files {
        let text = std::fs::read(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        text.hash(&mut number);
    }
    number.finish()
}

fn files_in(folder: &Path, files: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(folder);
    let entries = entries.unwrap_or_else(|e| panic!("{}: {e}", folder.display()));
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            files_in(&path, files);
        } else {
            files.push(path);
        }
    }
}
