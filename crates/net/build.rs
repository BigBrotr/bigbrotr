//! What the build puts into the sources of `net`. The version that the installation names, `BIGBROTR_VERSION`: with
//! the commit when the build is not a release (docs/spec/collect.md#user-agent). The CDN ranges,
//! `config/cdn-ranges.txt`: they ship inside the one static binary, so every role's address table has them with no
//! file at run time (docs/spec/census.md#pace). A build without the file ships no range; a file that cannot be read
//! or does not parse fails the build.

use std::env::VarError;
use std::path::PathBuf;

// The parser of the binary, so the build refuses exactly the files that the binary would refuse.
#[allow(
    dead_code,
    unreachable_pub,
    reason = "the build uses only the parser of the file"
)]
#[path = "src/addr/cdn.rs"]
mod cdn;

/// The commit of a build that is not a release. A release build sets none.
const COMMIT: &str = "BIGBROTR_BUILD_COMMIT";

/// `<version>`, and `+<the first 7 digits of the commit>` when `COMMIT` is set. Only the form that git prints passes,
/// so one commit has one name, and an empty or cut value never gives the version of a release.
fn version() -> Result<String, String> {
    let version = env!("CARGO_PKG_VERSION");
    match std::env::var(COMMIT) {
        Err(VarError::NotPresent) => Ok(version.to_owned()),
        Ok(commit)
            if commit.len() == 40
                && commit
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            Ok(format!("{version}+{}", &commit[..7]))
        }
        other => Err(format!(
            "{COMMIT} is {other:?}: set it to the 40 hex digits of the commit as git prints them, or unset it for a \
             release"
        )),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo::rerun-if-env-changed={COMMIT}");
    println!("cargo::rustc-env=BIGBROTR_VERSION={}", version()?);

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
