Title: The census keeps to its part of a host's new connections: active relays first in one line per host, validation only where there is room
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, core, store, app, net, collect
Depends on: #645, v05-census-nip11-check

**Goal.** On a host with many relays the census opens at most 10 new connections an hour where collect runs and 50 where it does not; its `active` relays are checked evenly, and `dormant` relays, candidates and the live sockets of collect each keep their room.

**Context.** `docs/spec/census.md#host-part` (the rules, the table, the model), `#pace`, `#validation`, `#exit-tests`; `docs/spec/collect.md#limits`; `DECISIONS.md` "The census has a part of the 60". Today: `census::checks` (a fixed offset per relay), `crates/census/src/validate.rs` (`PASS_MAX`, the 1,000 oldest due), `crates/store/src/pg/rows/candidate.rs` (`due`), `crates/bigbrotr/src/collect/budget.rs` (`told`).

**Design.** The `core` function of `v05-census-nip11-check` takes the part. `Config::collects()` (some kind is not `skip`; #741 reads it) gives the part to the census role and `runs` to `relay show`. `due` reads on past the hosts that the census names as full. In `budget.rs` a host counts max(read, 10) for the others in place of read + 10; per relay 2 stays: when history has its 4 and live its 6, the `GET` waits.

These texts change with the code, because tests compare them: the pace line ends "(the census opens at most N new connections an hour to a host)" (`crates/census/src/refusal.rs`, `census.md#reading`, `cli.md`, `crates/bigbrotr/tests/read.rs`); `host_ceiling_per_h` holds the part, and `stretched` is true for a `down` relay that the line holds back (`api.md`, the golden `relay-1.json`); `collect.md#limits`: census 3 an hour to a relay, 10 or 50 to a host, and no sentence that its checks can use most of the 60 (`crates/net/tests/addr.rs`). Out of scope: 30166 (#1189), the canary.

**Acceptance**
- [ ] `checks::host_part` as `census.md#exit-tests` states it, with and without collect
- [ ] The `core` function gives every row of the table of `#host-part`, and `relay show` prints the interval and the part
- [ ] `checks::line_of_a_host`: after a restart the relay with the oldest check goes first; a relay that joins goes before all; a `down` relay is not checked before its ladder step
- [ ] `validate::pass_skips_full_hosts` as `#exit-tests` states it
- [ ] `budget_enforced`: on a host with 40 relays live keeps 30, history opens 20 and the census 10 in one hour, never more than 60
