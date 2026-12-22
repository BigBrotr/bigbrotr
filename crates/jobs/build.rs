//! Lists the job SQL of the build, each file of `sql/` with its name, for `stats::sql::load`: the files ship inside
//! the one static binary, and a new statement is a new file, with no list to edit.

use std::fmt::Write as _;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let folder = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("sql");
    println!("cargo::rerun-if-changed={}", folder.display());
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&folder)? {
        let path = entry?.path();
        if path.extension().is_some_and(|x| x == "sql") {
            files.push(path);
        }
    }
    files.sort();
    let mut list = String::from("&[\n");
    for path in &files {
        let name = path
            .file_stem()
            .and_then(|n| n.to_str())
            .ok_or("a file name of sql/ is no UTF-8")?;
        writeln!(list, "    ({name:?}, include_str!({path:?})),")?;
    }
    list.push_str("]\n");
    let out = PathBuf::from(std::env::var("OUT_DIR")?).join("sql.rs");
    std::fs::write(out, list)?;
    Ok(())
}
