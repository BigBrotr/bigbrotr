Title: net names futures-util, and a dialled socket gives the frame a relay sends right after the upgrade
Type: Task
Labels: critical
Milestone: v0.1
Lane: net
Locks: deps

**Goal.** `crates/net` names `futures-util`, so that #504 reads and writes the socket of `net::dial` and changes no file of the lock `deps`.

**Context.** PR #1079 (#504) stopped on a spec conflict and waits for this issue. `WebSocketStream` of tokio-tungstenite 0.30.0 reads and writes only through the traits `Stream` and `Sink`, and `net` names no crate that has them. The row: `DECISIONS.md`, "Read and write of a relay WebSocket". The set: `docs/spec/code.md#dependencies`. A member line changes `Cargo.lock`, and #504 does not hold the lock `deps` (the case of #1046). `Cargo.lock` holds `futures-util` 0.3.34 already: `tokio-tungstenite` builds it with the same two features.

**Design.**
- `Cargo.toml`, `[workspace.dependencies]`: `futures-util = { version = "=0.3.34", default-features = false, features = ["sink", "std"] }`.
- `crates/net/Cargo.toml`: `futures-util.workspace = true`, a normal dependency.
- `crates/net/src/lib.rs`: `use futures_util as _;` only if cargo asks for it (`unused_dependencies`). #504 removes the line when the actor uses the crate.
- One test in `crates/net/tests/dial.rs`, against the replay server in the mode `Hostile::AuthorOnly`, which sends `AUTH` at once after the `101` answer. It reads with `StreamExt::next` and writes with `SinkExt::send` on `Socket::ws`. Source of truth: the own frame encoding of replay (rule 6 of `docs/spec/code.md#dependency-rules`).

Out of scope: the actor and the codec (#504). The table `MEMBER_CRATES` (lane `app`): the compiler holds the line once #504 uses the crate. Any other crate, feature or version.

**Acceptance**
- [ ] `dial::first_frame_after_upgrade_arrives` (`cargo test -p bigbrotr-net --features test-dial --test dial`): the first message read from the dialled socket is the `AUTH` frame of replay, and a `REQ` sent after it gets its `EOSE`
- [ ] `cargo metadata --locked --format-version 1 > /dev/null` exits 0; `git diff origin/dev -- Cargo.lock | grep -c '^+name = '` prints `0` (no new package); `git diff origin/dev --numstat -- Cargo.lock` prints `1 0 Cargo.lock`
- [ ] `cargo tree --locked -e features,normal -i futures-util -p bigbrotr-net | grep -o 'futures-util feature "[a-z0-9_-]*"' | sort -u | wc -l` prints `8`, as on `dev` (no new feature)
- [ ] `layers::workspace_versions_are_exact` and `layers::crate_edges_point_down` pass (`cargo test --locked -p bigbrotr --test layers`), and `tools/gate fast` passes with `unused_dependencies` denied
