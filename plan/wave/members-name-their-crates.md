Title: Each crate names every dependency that its v0.1 and v0.2 issues use, so that none of them needs the deps lock
Type: Task
Labels: critical
Milestone: v0.1
Lane: store, net, app, measure
Locks: deps

**Goal.** The manifests of `store`, `net`, `bigbrotr` and `replay` name every crate of `[workspace.dependencies]` that an open v0.1 or v0.2 issue of their lanes uses, and `Cargo.lock` holds the lines, so that no such issue changes `Cargo.lock`.

**Context.** #499 wired each member from a list that held a part of the need. One more line in a member manifest changes `Cargo.lock` (`cargo metadata --locked` exits 101), which is under the lock `deps`; no feature issue names it. #505 ended with no PR for `clap` and `sha2` in `crates/store` (the finding line on #516). The same waits in other issues: `proptest` in `replay` (#502), `net` (#527, #580) and `store` (#506); `nostr` in `store` (#509); `tracing` spans in `net` (#504) and `store` (#506); `serde` under `toml` and `--json` in `bigbrotr` (#507); the test kits in the tests of #508, #555 and #592. Rules: `docs/spec/code.md#dependencies`, `#dependency-rules`; `Cargo.toml` denies `unused_dependencies`.

**Design.** No new crate, no version change: member lines only. At least:
- `crates/store`: `clap`, `sha2`, `hex`, `serde`, `serde_json`, `tracing`; dev `proptest`, `nostr`, `bigbrotr-replay`.
- `crates/net`: `tracing`, `prometheus-client`, `hex`; dev `proptest`, `bigbrotr-replay`.
- `crates/bigbrotr`: `serde`, `serde_json` (today dev only), `prometheus-client`; dev `proptest`, `bigbrotr-replay`, `bigbrotr-store` with `testkit`, `bigbrotr-net` with `test-dial`.
- `crates/replay`: dev `proptest`.

Then read each open v0.1 and v0.2 issue of the lanes `store`, `store-schema`, `store-ops`, `net`, `app`, `deploy`, `collect` and `measure`, and add every crate of the set that its text names for its member. A `use x as _;` line only where cargo or the compiler asks for one. `core` needs no line. Out of scope: code that uses the crates; a crate outside the set (its own issue and `DECISIONS.md` row); the v0.3 additions.

**Acceptance**
- [ ] New test `layers::members_name_their_crates` (`crates/bigbrotr/tests/layers.rs`): a hand-written table (member, crate, normal or dev) holds the lines above and the lines the reading added; it fails on a manifest with one planted line removed
- [ ] `cargo metadata --locked --format-version 1 > /dev/null` exits 0, and `git diff origin/dev -- Cargo.lock | grep -c '^+name = '` prints `0` (no new package)
- [ ] `cargo tree --locked -e no-dev -p bigbrotr | grep -cwE 'nostr|proptest|bigbrotr-replay'` prints `0`, and `cargo tree --locked -e no-dev,features -p bigbrotr | grep -cE 'test-dial|testkit'` prints `0`
- [ ] `crate_edges_point_down`, `only_three_crates_know_the_engines` and `workspace_versions_are_exact` pass, and `tools/gate fast` passes with `unused_dependencies` denied
- [ ] The PR lists each issue it read and the crates it needs
