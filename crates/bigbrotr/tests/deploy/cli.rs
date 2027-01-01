//! The `cli` service of an install folder (docs/spec/deploy.md#compose-yaml, #cli-secrets): `./bigbrotr restore` in it,
//! into empty engines whose users ClickHouse made from their secret files. The `cli` service is the one of the release
//! compose.yaml, as `docker compose config` resolves it. The test runs that service beside the engines and the S3 server
//! of the dev compose.yaml. The truths: the login of ClickHouse with the password of each file, the grants it enforces,
//! and the exit code and the text of the binary.

use super::reader;
use super::stack::Release;

/// A stack of the release for the commands of `./bigbrotr`: the cases and their truths are those of reader.rs.
fn stack() -> Release {
    let release = Release::new(&["--relay", "wss://relay.example.com"], &[]);
    release.up();
    release
}

#[test]
fn reads_at_once() {
    reader::cases(&stack());
}

#[test]
fn containers_of_their_own() {
    reader::cases_of_own_containers(&stack());
}
