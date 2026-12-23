//! What a release is and what its two files say, by their bytes alone: the version, which one an installation can take
//! (docs/spec/deploy.md#which-release), the checksum and the images.

use std::fmt;
use std::str::FromStr;

use super::{COMPOSE, SUMS};
use crate::deploy::env::sha256;

/// A release: three decimal numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

impl FromStr for Version {
    type Err = String;

    fn from_str(text: &str) -> Result<Version, String> {
        let number = |part: &str| {
            let plain = part.bytes().all(|b| b.is_ascii_digit());
            let one_form = part.len() == 1 || !part.starts_with('0');
            (plain && one_form).then(|| part.parse().ok()).flatten()
        };
        let parts: Vec<Option<u64>> = text.split('.').map(number).collect();
        match parts[..] {
            [Some(major), Some(minor), Some(patch)] => Ok(Version {
                major,
                minor,
                patch,
            }),
            _ => Err(format!("\"{text}\" is not a release version as 0.5.0")),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// A build by its own name: `0.4.0`, or `0.4.0-next`, a candidate that counts as the release 0.4.0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Build {
    pub(super) release: Version,
    pub(super) name: String,
}

impl FromStr for Build {
    type Err = String;

    fn from_str(text: &str) -> Result<Build, String> {
        let (release, suffix) = text.split_once('-').unwrap_or((text, "release"));
        // The name becomes a file name and a line on a terminal.
        let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-');
        if suffix.is_empty() || suffix.len() > 64 || !suffix.bytes().all(plain) {
            return Err(format!("{text:?} is not the version of a build"));
        }
        Ok(Build {
            release: release.parse()?,
            name: text.to_owned(),
        })
    }
}

/// The build of `compose`, from its first line: `# compose.yaml · BigBrotr 0.6.0 · attached to the release; …`.
pub(super) fn build_of(compose: &str) -> Option<Build> {
    let (_, rest) = compose.lines().next()?.split_once("BigBrotr ")?;
    rest.split_whitespace().next()?.parse().ok()
}

/// Why an installation does not take a release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NotTaken {
    NotNewer,
    /// The release to take first.
    First(Version),
}

/// Whether an installation of `from` takes `to`: before 1.0.0 any newer release up to 1.0.0 and its patches; from
/// 1.0.0 a newer patch, or the next minor release with any patch.
pub(super) fn can_take(from: Version, to: Version) -> Result<(), NotTaken> {
    let first = Version {
        major: 1,
        minor: 0,
        patch: 0,
    };
    let next = if from < first {
        first
    } else {
        Version {
            minor: from.minor.saturating_add(1),
            patch: 0,
            ..from
        }
    };
    if to <= from {
        Err(NotTaken::NotNewer)
    } else if to < next || (to.major, to.minor) == (next.major, next.minor) {
        Ok(())
    } else {
        Err(NotTaken::First(next))
    }
}

/// Whether `compose` is the file that `sums`, the output of `sha256sum`, names. `Err` says what does not hold.
pub(super) fn verify(sums: &str, compose: &[u8]) -> Result<(), String> {
    let mut of_compose = sums.lines().filter_map(|line| {
        let (sum, name) = line.split_once(' ')?;
        // A second space for text, a `*` for a file read as bytes.
        (name.strip_prefix([' ', '*']) == Some(COMPOSE)).then_some(sum)
    });
    match (of_compose.next(), of_compose.next()) {
        (Some(sum), None) if sum == sha256(compose) => Ok(()),
        (Some(_), None) => Err(format!("the SHA-256 of {COMPOSE} is not the one in {SUMS}")),
        (None, _) => Err(format!("{SUMS} has no line for {COMPOSE}")),
        (Some(_), Some(_)) => Err(format!("{SUMS} has more than one line for {COMPOSE}")),
    }
}

/// One image of a `compose.yaml`: `clickhouse`, `26.8.59.11`, and whether a digest pins it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ImageOf {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) pinned: bool,
}

/// The images of `compose`, each name once, in the order of the file. The name is the last part of the repository, with
/// no `-server`.
pub(super) fn images(compose: &str) -> Vec<ImageOf> {
    let mut found: Vec<ImageOf> = Vec::new();
    for line in compose.lines() {
        let Some(value) = line.trim_start().strip_prefix("image:") else {
            continue;
        };
        let Some(image) = value.split_whitespace().next() else {
            continue;
        };
        let image = image.trim_matches(['"', '\'']);
        let (tagged, digest) = image.split_once('@').map_or((image, ""), |(t, d)| (t, d));
        let last = tagged.rsplit('/').next().unwrap_or(tagged);
        let (name, version) = last.split_once(':').unwrap_or((last, "latest"));
        let name = name.strip_suffix("-server").unwrap_or(name);
        if found.iter().all(|i| i.name != name) {
            found.push(ImageOf {
                name: name.to_owned(),
                version: version.to_owned(),
                pinned: digest.starts_with("sha256:"),
            });
        }
    }
    found
}
