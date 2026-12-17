//! Copies the CDN ranges of the build, `config/cdn-ranges.txt`, into the sources of `net`: the ranges ship inside the
//! one static binary, so every role's address table has them with no file at run time (docs/spec/census.md#pace). A
//! build without the file ships no range; a file that cannot be read or does not parse fails the build.

use std::path::PathBuf;

// The parser of the binary, so the build refuses exactly the files that the binary would refuse.
#[allow(
    dead_code,
    unreachable_pub,
    reason = "the build uses only the parser of the file"
)]
#[path = "src/addr/cdn.rs"]
mod cdn;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("../../config");
    // The folder, not the file: a file that does not exist yet would run this script at every build.
    println!("cargo::rerun-if-changed={}", config.display());
    let file = config.join("cdn-ranges.txt");
    let text =
        cdn::shipped_text(std::fs::read(&file)).map_err(|e| format!("{}: {e}", file.display()))?;
    let out = PathBuf::from(std::env::var("OUT_DIR")?).join("cdn-ranges.txt");
    std::fs::write(out, text)?;
    Ok(())
}
