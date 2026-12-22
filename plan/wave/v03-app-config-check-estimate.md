Title: config check prints the estimate line and the active relays of the registry, names listed relays that are not active, and warns when memory is above the available RAM
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #615, #645, #2416

**Goal.** `config check` prints three facts of `docs/spec/config.md#config-check` that it lacks: the line `estimate`, the relays that collect would read, and the warning of a `memory` that the machine does not have.

**Context.** `docs/spec/config.md#config-check` (the default example: `discovered → 1,812 active relays` and `estimate`), `#init-files` (the header of `config/seeds.txt` and its arithmetic), `#detection` (a `memory` above the available RAM), `#which-relays` (listed relays that are not active), `docs/spec/flow.md#disk`. Today `config check` prints none of the three. `init` (#615) builds the estimate per kind group from the header and reads the memory of the machine; the traffic and the days of history are #2130. The table of `#config-check` (#2416) names #2130 for the line `estimate`: this issue builds it and takes it out of that row; #2130 keeps the lines of `traffic` and of the guard.

**Design.** The line `estimate` is the function of #615 on the values of the file: bytes per event, the disk for history once, the disk per month, the time to the history guard, the date of the header. The relay count, with the registry readable: the `active` relays in `networks`, by the read of collect for `"discovered"` (#645); else the lines of the seed list, and the text says `seed list`. With a list, each listed relay whose registry state is not `active` is a warning with its state. A `memory` above the smaller of `MemAvailable` and the cgroup limit is a warning with both values. `--json` holds each, the estimate in `estimate`, beside `history_download` of #2130. A header line that does not parse prints `estimate not read`; an unreadable `/proc/meminfo` is a note.

**Acceptance**
- [ ] `check::estimate_line`: on the default file and a fixture header the line equals the test's own arithmetic of `docs/spec/config.md#init-files`; a header line that does not parse gives `estimate not read`
- [ ] `check::registry_relays` (real engines): a registry with active, blocked and dormant relays in two networks gives the active count of the networks of the file; a list names its blocked and its dormant relay as warnings; with PostgreSQL stopped the count comes from the seed list and says so
- [ ] `check::memory_above_ram`: with a fixture `/proc/meminfo` and `memory.max`, a `memory` above the smaller warns and names both values (exit 3 with `--strict`); at or below it there is no warning; with no cgroup limit `MemAvailable` alone counts
