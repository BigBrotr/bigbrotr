//! Copies the CDN ranges of the build, `config/cdn-ranges.txt`, into the sources of `net`: the ranges ship inside the
//! one static binary, so every role's address table has them with no file at run time (docs/spec/census.md#pace). A
//! build without the file ships no range.

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("../../config");
    // The folder, not the file: a file that does not exist yet would run this script at every build.
    println!("cargo::rerun-if-changed={}", config.display());
    let text = std::fs::read_to_string(config.join("cdn-ranges.txt")).unwrap_or_default();
    let out = PathBuf::from(std::env::var("OUT_DIR")?).join("cdn-ranges.txt");
    std::fs::write(out, text)?;
    Ok(())
}
