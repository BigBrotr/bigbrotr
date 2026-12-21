Title: config check prints the estimate line and the active relays of the registry, names listed relays that are not active, and warns when memory is above the available RAM
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #615

**Goal.** `config check` prints three facts of `docs/spec/config.md#config-check` that it lacks: the `estimate` line, the relays that collect would read, and the warning of a `memory` that the machine does not have.

**Context.** `crates/bigbrotr/src/render.rs:85-165` prints no `estimate` line; `crates/bigbrotr/src/config/build.rs:98-107` neither counts the active relays for `relays = "discovered"` nor names listed relays that are not `active`; `crates/bigbrotr/src/config/phase_two.rs` has no memory warning. Spec: `docs/spec/config.md#config-check` (the default example: `collect.relays  discovered → 1,812 active relays` and the `estimate` line), `#init-files` (the header of `config/seeds.txt` and its arithmetic), `#detection` (the warning of a `memory` above the available RAM), `#which-relays`, `docs/spec/flow.md#disk`. `init` (#615) builds the estimate per kind group from the header and the one reader of the machine (`MemAvailable` or the cgroup limit); this issue prints them in `config check`. The `traffic` line is #2130. #1127, #1128 and #1129 were closed as not planned.

**Design.** The `estimate` line from the function of #615: bytes per event, history once, disk per month, the months to the history guard, the date of the header. The relay count: with the registry readable, the `active` relays in `networks`, from `Store::relays` (the read that collect uses for `discovered`); else the lines of the seed list, marked "seed list". With a list, each listed relay whose registry state is not `active` is a warning with its state. `memory` above the smaller of `MemAvailable` and the cgroup limit is a warning with both values (exit 3 under `--strict`). `--json` holds each. Hostile, race, restricted: a header line that does not parse ("estimate not read"); an unreadable `/proc/meminfo` (a note, no warning); a refused registry read (the seed-list count, marked).

**Acceptance**
- [ ] `config_check::estimate_line`: on the default file and a fixture header, the line equals the test's own arithmetic of `docs/spec/config.md#init-files`, and a header line that does not parse gives "estimate not read"
- [ ] `config_check::registry_relays` (real engines): a registry with active, blocked and dormant relays in two networks gives the active count of the networks of the file for `"discovered"`; a list names its blocked and dormant relays as warnings; with PostgreSQL stopped the count comes from the seed list and says so
- [ ] `config_check::memory_above_ram`: with a fixture `/proc/meminfo` and cgroup `memory.max`, a `memory` above the smaller warns and names both values (exit 3 under `--strict`); at or below it, no warning; with no cgroup limit, `MemAvailable` alone
