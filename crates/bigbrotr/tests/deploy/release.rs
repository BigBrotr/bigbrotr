//! The release tests and their guard (docs/spec/code.md#release-build-tests). A release test needs the release image
//! or the release binary, so it never runs in the full gate: it has the release reason on its ignore attribute, builds
//! nothing, and reads what the `release-build` job of ci.yml built from `RELEASE_IMAGE`, `RELEASE_BINARY` and
//! `RELEASE_FILES`. The
//! guard holds every ignored test in a tier: a release test in this target, which that job runs with `--ignored`, or a
//! quarantined flaky test outside it.

/// The tag of the release image.
pub(super) const IMAGE: &str = "RELEASE_IMAGE";

/// The value of a release variable. Unset or empty, the test fails and names it: it never skips and never builds.
pub(super) fn var(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            panic!(
                "{name} is unset: a release test runs only in the release-build job of ci.yml, against the image \
                 and the binary that it builds (docs/spec/code.md#release-build-tests)"
            )
        })
}
