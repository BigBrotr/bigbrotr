Title: collect gives the dial guard the addresses of the engines
Type: Task
Labels: critical
Milestone: v0.1
Lane: collect, app
Depends on: store-engine-hosts, replay-listen-address

**Goal.** collect gives the dial guard the addresses of its two engines (step 8 of the guard), so a relay URL never reaches an engine, on any port.

**Context.** This issue takes over #1151 (leftover of #508), which stopped on two other lanes. `net::dial::Guard::with_engines` (`docs/spec/collect.md#dial-guard`); `collect::run` builds `Guard::default()` and says that step 8 is not wired (`crates/bigbrotr/src/collect/mod.rs`). The hosts of the engine URLs: `bigbrotr_store::engine_hosts` (#store-engine-hosts). The process tests run their replay relays on 127.0.0.1, the address of the engines of the gate, so with step 8 the guard refuses each of them: `Server::spawn_on` (#replay-listen-address) puts them on another loopback address. The helpers of the process tests (`replay`, `hosts`: each name at 127.0.0.1) are in `crates/bigbrotr/tests/common/role.rs`, lane `app`, and the tests of `logs` use them too.

**Design.** `collect::start` takes the hosts from `engine_hosts`, resolves each name with the resolver of the role (an IP literal is its own answer) and gives every answer, A and AAAA, to `Guard::with_engines`; a name with no answer is an engine that is not reachable, as at `Store::connect`. In `common/role.rs` the relays start with `spawn_on` on 127.0.0.2 and `BB_TEST_HOSTS` names that address. Out of scope: the census and the other roles (v0.3); the Compose test network (`deploy`).

**Acceptance**
- [ ] `collect::engine_address_refused`: a listed relay whose name resolves to the address of an engine, with a listener of the test on that address, gets no TCP connection, while the other listed relays get their live session
- [ ] `collect::engine_name_gives_every_address`: an engine URL with a host name whose answers are an IPv4 and an IPv6 address gives the guard both (the fixed table of `BB_TEST_HOSTS`, no lookup outside the host)
- [ ] `cargo test --locked -p bigbrotr --test collect --test logs` passes with every replay relay on 127.0.0.2 and the guard holding 127.0.0.1
