//! The version that a build names. The build script reads it from here.

/// `package`, and `+<the first 7 digits of the commit>` for a build that is no release. Only the form that git prints
/// passes, so one commit has one name, and an empty or cut value never gives the version of a release.
pub(crate) fn version(package: &str, commit: Option<&str>) -> Option<String> {
    let Some(commit) = commit else {
        return Some(package.to_owned());
    };
    let is_hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    let is_whole = commit.len() == 40 && commit.bytes().all(is_hex);
    is_whole.then(|| format!("{package}+{}", &commit[..7]))
}

#[cfg(test)]
// The build script names this file by its path, and rustfmt then looks for the tests beside it.
#[path = "version/tests.rs"]
mod tests;
