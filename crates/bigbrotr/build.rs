//! Copies the seed list of the build, `config/seeds.txt`, into the binary's sources: the list ships inside the one
//! static binary, so `config check` and `init` read it in any folder (docs/spec/census.md#seeds). A build without the
//! file ships an empty list; a file that cannot be read ends the build.

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?).join("../../config");
    // The folder, not the file: a file that does not exist yet would run this script at every build.
    println!("cargo::rerun-if-changed={}", config.display());
    let seeds = config.join("seeds.txt");
    let text = match std::fs::read_to_string(&seeds) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", seeds.display()).into()),
    };
    let out = PathBuf::from(std::env::var("OUT_DIR")?).join("seeds.txt");
    std::fs::write(out, text)?;
    Ok(())
}
