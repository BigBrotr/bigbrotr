//! What the build puts into the sources of `net`: the version that the installation names, `BIGBROTR_VERSION`, with the
//! commit when the build is no release; and the CDN ranges, `config/cdn-ranges.txt`, so that every role has them with no
//! file at run time. A build without that file ships no range; one that cannot be read or does not parse fails the build.

use std::path::PathBuf;

// The parser of the binary, so the build refuses exactly the files that the binary would refuse.
#[allow(
    dead_code,
    unreachable_pub,
    reason = "the build uses only the parser of the file"
)]
#[path = "src/addr/cdn.rs"]
mod cdn;
#[path = "src/version.rs"]
mod version;

/// The commit of a build that is not a release. A release build sets none.
const COMMIT: &str = "BIGBROTR_BUILD_COMMIT";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo::rerun-if-env-changed={COMMIT}");
    let commit = std::env::var_os(COMMIT);
    // What is no UTF-8 is no commit.
    let commit = commit.map(|c| c.into_string().unwrap_or_default());
    let version = version::version(env!("CARGO_PKG_VERSION"), commit.as_deref());
    let version = version.ok_or_else(|| {
        format!(
            "{COMMIT} is {commit:?}: set it to the 40 hex digits of the commit as git prints them, or unset it for a \
             release"
        )
    })?;
    println!("cargo::rustc-env=BIGBROTR_VERSION={version}");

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
