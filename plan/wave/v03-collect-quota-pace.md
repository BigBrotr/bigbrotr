Title: collect stops a relay at the per-relay cold quota of Derived and opens its connections at 3/4 of [resources] new_connections_per_second
Type: Task
Labels: critical
Milestone: v0.3
Lane: collect, app
Depends on: #1827, #1828, v03-net-pace-gap

Replaces: #1803

**Goal.** The per-relay cold quota scales with the cold total, and new connections have a global pace, so small machines and narrow network paths keep the rules working.

**Context.** #1803, with the pace as `DECISIONS.md` now has it (the row of `[resources] new_connections_per_second`; `docs/spec/collect.md#limits`, "New connections of the host"): the key is the total of the host, and collect opens at 3/4 of it, one open every ⌈4,000 / (3 × value)⌉ ms. The per-relay cold quota is an absolute 32 MB while the cold total scales: at memory 6 to 11 GB the total is 28 to 30 MB, so the per-relay rule never fires (tuned at "24GB"). New connections have no global pace, and a discovered start opens about 2,200 sockets. Report: /work/scratch/studies/machine-tuned-2026-12-19.md on the development host. `config::Derived` holds the quota and the collect gap (#1828). `Table::pace(gap)`: #v03-net-pace-gap. The comment of 2026-12-20 09:23 on #1803 (`pace(n)`) no longer holds.

**Design.** The per-relay quota is a fraction of the cold total with a floor, read from `Derived`. collect calls `table.pace(gap)` once on its one `addr::Table`, with the collect gap of `Derived`, before its first dial. Lane app, in the same PR, so that no output is false and no code is dead: the note of `config check` that collect does not apply the key goes (`not_applied`, from #1828) with the test line that reads it, and so does each `config` item that only the old rule of collect used. Out of scope: the per-host limits that exist; the census part and `relay add`.

**Acceptance**
- [ ] A test at a small memory shows the per-relay quota firing for one heavy relay; it fails before.
- [ ] A test shows the start of many relays paced under the limit.
- [ ] `tools/gate full` is green.
- [ ] `collect::start_paced`: at the key 20, a start of 60 replay relays on distinct addresses opens them at least 67 ms apart and at most 15 in any second; at the key 1, at least 1,334 ms apart (test clock). The replay relays' own list of upgrade instants is the oracle
- [ ] `config check --json` of the example file has no `not_applied` on `resources.new_connections_per_second`
