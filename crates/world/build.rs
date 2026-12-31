//! Gives `src/filled.rs` a fingerprint of every file that decides the rows of a record: `WRITERS`, 16 hex digits. A change
//! in one of them makes a new filled database (docs/spec/code.md#filled). What only reads a record is not here.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::{fs, io};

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

fn main() -> io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for folder in WRITERS {
        let folder = root.join(folder);
        println!("cargo::rerun-if-changed={}", folder.display());
        files_in(&folder, &mut files)?;
    }
    files.sort();
    let mut number = DefaultHasher::new();
    for file in files {
        fs::read(file)?.hash(&mut number);
    }
    println!("cargo::rustc-env=WRITERS={:016x}", number.finish());
    Ok(())
}

fn files_in(folder: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if path.is_dir() {
            files_in(&path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}
