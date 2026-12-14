Title: The replay server puts every listener on a chosen loopback address
Type: Task
Milestone: v0.1
Lane: measure

**Goal.** A test can start the replay relays on a loopback address other than 127.0.0.1, so that a guard that holds the engines of the gate still dials them.

**Context.** The two findings on #605 of 2026-12-13 and of #1151. `bigbrotr_replay::Server` binds `127.0.0.1` at every listener (`crates/replay/src/lib.rs`: the relay listeners, the shared ports of `spawn_with_paths`, the second port of `TwoPorts`). The engines of the gate are on 127.0.0.1, and step 8 of the dial guard refuses an engine address on every port (`docs/spec/collect.md#dial-guard`), so a collect that gives the guard its engines refuses every replay relay. `docs/spec/code.md#replay` names the function. A new field of `replay::Config` is refused: 8 struct literals in 4 files of the lanes `net` and `app` would stop compiling (E0063). On Linux every address of 127.0.0.0/8 is local with no setup; `dial::rebind_dials_the_first_answer` already listens on 127.0.0.2. #collect-engine-addresses waits for it.

**Design.** `Server::spawn_on(ip, config)` and the same for the form with paths: every listener of the network binds `ip`; `spawn` and `spawn_with_paths` are these with 127.0.0.1. `Handle::addr` and `Handle::urls` give the bound address. A relay started again by `Handle::restart` keeps its address. `BrokenAaaa` keeps its pair of `127.0.0.1` and `::1`: its test gives the guard no engine. Out of scope: the image `bigbrotr-replay` of the load test (v0.2, #518); the helpers of the process tests in `crates/bigbrotr/tests/common/` (#collect-engine-addresses).

**Acceptance**
- [ ] `spawn_on_binds_the_address`: relays started on 127.0.0.2 answer a WebSocket upgrade at 127.0.0.2 on their port; the same port on 127.0.0.1 refuses the TCP connection; `Handle::addr` and `Handle::urls` name 127.0.0.2
- [ ] `spawn_on_every_listener`: the shared port of a `Paths` network, both listeners of `TwoPorts`, and a relay after `Handle::restart` are on 127.0.0.2
- [ ] `cargo test --locked -p bigbrotr-replay` passes with no change to an existing test, and no file outside `crates/replay/` changes
