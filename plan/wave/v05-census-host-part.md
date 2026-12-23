Title: The census keeps to its part of a host's new connections: active relays first in one line per host, validation only where there is room
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, core, store, app, net, collect
Depends on: v05-census-nip11-check

**Goal.** On a host with many relays the census opens at most 10 new connections an hour where collect runs and 50 where it does not; its `active` relays are checked evenly, `dormant` relays and candidates keep their room, and a host never gets more than 60.

**Context.** `docs/spec/census.md#host-part` (the rules, the table, the model), `#pace`, `#validation`, `#exit-tests`; `docs/spec/collect.md#limits`; `DECISIONS.md` "The census has a part of the 60". Today: `census::checks` (a fixed offset per relay, `HOST_GAP`), `crates/census/src/validate.rs` (`PASS_MAX`), `crates/store/src/pg/rows/candidate.rs` (`due`), `crates/bigbrotr/src/collect/budget.rs` (`told`).

**Design.** The `core` function of `v05-census-nip11-check` takes the part. `Config::collects()` (some kind is not `skip`; #741 reads it) gives the part to the census role and `runs` to `relay show`. `due` reads on past the hosts that the census names as full. `HOST_GAP` is 20 s in the census role, 1 s in the CLI (`relay/add.rs`), and `told` counts max(read + 2, 10) for the others at a host.

These texts change with the code, because tests compare them: the pace line ends "(the census opens at most N new connections an hour to a host)" (`crates/census/src/refusal.rs`, `census.md#reading`, `cli.md`, `crates/bigbrotr/tests/read.rs`); `host_ceiling_per_h` holds the part, and `stretched` is true for a `down` relay that the line holds back (`api.md`, the golden `relay-1.json`); the census cell of a host in `collect.md#limits`: 10 or 50 an hour (`crates/net/tests/addr.rs`). Out of scope: 30166 (#1189).

**Acceptance**
- [ ] `checks::host_part` as `census.md#exit-tests` states it, with and without collect
- [ ] The `core` function gives every row of the table of `#host-part`, and `relay show` prints the interval and the part
- [ ] `checks::line_of_a_host`: after a restart the relay with the oldest check goes first; a relay that joins goes before all; a `down` relay is not checked before its ladder step
- [ ] `validate::pass_skips_full_hosts` as `#exit-tests` states it
- [ ] `budget_enforced`: collect also opens just before each of its reads: on a host with 40 relays no hour passes 60 and no relay 12; a history that asks all the time opens 20, live after it at least 26, and the census makes every planned check
- [ ] `host::restart_in_the_hour`: a collect that starts after 35 connections of the one before it keeps the host at 60 with a census that opens its part
