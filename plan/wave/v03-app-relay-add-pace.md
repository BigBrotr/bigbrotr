Title: relay add of more than one URL opens its connections at the census gap of [resources] new_connections_per_second
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #1756, v03-net-pace-gap, #1828

Replaces: #635

**Goal.** A `relay add` of a list validates its URLs in the CLI process with one open every ⌈4,000 / value⌉ ms, so a list of thousands of URLs never opens them at once beside collect and the census.

**Context.** A part of the validation of `relay add` (#635) beside #1753, which keeps its boxes: what waits for #635 waits for this issue too (`tools/next`, "Replaces:"). `DECISIONS.md`, the row of `[resources] new_connections_per_second`; `docs/spec/config.md#resources`, the table of gaps. `relay add` makes the first attempt of each URL in the CLI process (`docs/spec/census.md#validation`), and staging builds the first seed list with `relay add --file` of every known URL (`docs/spec/census.md#seeds-first`; the test corpus has 19,286). `Table::pace(gap)`: #v03-net-pace-gap. The census gap of `config::Derived`: #1828. The command: #1756.

**Design.** `relay add` with more than one URL (arguments, `--file F` or `-`) reads the configuration file as `config check` does and calls `table.pace(gap)` once on the `addr::Table` of the CLI process, with the census gap of `Derived`, before its first attempt. With one URL it sets no pace. The wait for a turn is outside the timeouts of an attempt. Out of scope: the census role and collect (their own issues), a count shared between processes (`DECISIONS.md`: while a list runs, the host can pass the value by a quarter).

**Acceptance**
- [ ] `relay::add_list_paced`: at the key 20, `relay add --file` with 12 replay relays on distinct addresses opens them at least 200 ms apart, and all 12 validate (test clock; the replay relays' own list of upgrade instants is the oracle)
- [ ] `relay::add_list_late_not_failed`: at the key 1 the same 12 open at least 4 s apart, and all 12 validate: no attempt fails for its wait (test clock)
- [ ] `relay::add_one_unpaced`: at the key 1, `relay add` of one URL whose host name has both address families upgrades at the instant of its start (test clock): it waits for no turn
- [ ] `bigbrotr relay add --file` with `new_connections_per_second = 0` in the configuration file exits 2 with the rule of `config check` and dials nothing
