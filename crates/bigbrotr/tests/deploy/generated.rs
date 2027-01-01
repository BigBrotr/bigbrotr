//! The images and the paths of the release stack in the tests.

/// The image that runs the binary of this build, and where that binary and its seed list are in it: only a release binary
/// has the list inside.
pub(super) const BASE: &str = "postgres:18";
pub(super) const BIN: &str = "/usr/local/bin/bigbrotr";
pub(super) const SEEDS: &str = "/etc/bigbrotr/seeds.txt";
