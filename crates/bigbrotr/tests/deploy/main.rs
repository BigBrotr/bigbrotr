//! The files of the dev Compose stack (docs/spec/deploy.md#compose-yaml): the relays of the live oracle are canonical, the
//! configuration of the loopback check is valid, the dev ClickHouse has the storage policies and is healthy only on its
//! real server, the image toolchain is the pinned one, and a command that a test runs in a container reads no stdin. Each file is read as text here; the
//! sources of truth are the spec rules each test names. The staging installer and its restore drill: install.rs. The image and the static binary that the Dockerfile builds: image.rs; the guard of its release tests:
//! release.rs; the system logs of the release ClickHouse: logs.rs; the health check of PostgreSQL: postgres.rs; the
//! `cli` service of an install folder: cli.rs, `./bigbrotr` and the service `reader`: reader.rs, and the paths that `import` and `export` take in it: io.rs; the files
//! that `config env` generates: config_env.rs, and on real containers: generated.rs; the completion scripts:
//! completions.rs; the folder that `init` writes, with its wrapper: init.rs; the script of the short line: one_line.rs; the release compose.yaml, and its stack on
//! real containers: stack.rs, its first start: ready.rs, the memory that `init` proposes for it: memory.rs, the repairs that
//! its screens print: fixes.rs, how an edit reaches its roles: apply.rs, its backup on a full disk: backup.rs, its
//! network: network.rs, and what each role of it sends and logs: security_run.rs; the scripts of the builds of hosted CI:
//! builds.rs; the rules of the shipped seed
//! list: seeds.rs.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

mod cli;
#[path = "../common/mod.rs"]
mod common;
mod generated;
mod install;
mod moves;
mod reader;
mod release;
mod security_run;
mod stack;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Calls `probe` until it holds. Each probe is a docker command, so the loop needs no pause; the deadline of 200 s only
/// ends a test that hangs. It is below the 240 s at which a hosted run stops a test (docs/spec/code.md#test-runner): a
/// test that is stopped says nothing.
fn until(what: &str, mut probe: impl FnMut() -> bool) {
    let first = std::time::Instant::now();
    while !probe() {
        assert!(
            first.elapsed() < std::time::Duration::from_secs(200),
            "not reached: {what}"
        );
    }
}

/// `docker compose exec` of a command that gets no stdin (it reads /dev/null). By default (the hidden flag
/// --interactive) Compose passes the stdin of this process to the command, and the engine sometimes never gives the
/// command the end of it, also of an empty stdin: `cat` never ended in 3 of 3,600 runs, and in 0 of 3,600 with no stdin
/// (Docker 29.10.1, Compose 5.8.1, 2026-12-21). clickhouse-client reads stdin to its end after the rows of an INSERT ...
/// VALUES, so such a query waited until nextest stopped the test.
const EXEC: [&str; 3] = ["exec", "-T", "--interactive=false"];

/// Removes a folder of a test, with all it holds, when it goes: also when the test fails.
struct Removed(PathBuf);

impl Drop for Removed {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The cores of this process, as the `cpuset` of a service: the containers of a test stay on them too, because the others
/// can be those of another stack of the host (docs/spec/deploy.md, "Cores").
fn cores() -> String {
    let status = read("/proc/self/status");
    let list = |l: &str| Some(l.strip_prefix("Cpus_allowed_list:")?.trim().to_owned());
    status.lines().find_map(list).unwrap()
}
