Title: net::addr::Table::pace spaces the new connections of a process by a gap, so each role paces at its part of the host's key
Type: Task
Labels: critical
Milestone: v0.3
Lane: net

**Goal.** `Table::pace(gap)` starts each new connection over all addresses of the table at least `gap` after the one before, so collect and the census each pace at their part of `[resources] new_connections_per_second`, also below one a second.

**Context.** `DECISIONS.md`, the row of the key `[resources] new_connections_per_second` (plan PR #1904): the key is the new connections a second of the whole host; collect paces its table at 3/4 of it and the census at 1/4, each as a gap between two opens. The bottom of the key is 1 (the NAT path of the development host held 1.22 a second for 3,446 s, study #952), so a part can be under one a second (collect 0.75, census 0.25 at 1). Today `Table::pace(per_s: usize)` (`crates/net/src/addr.rs`, from #1850) allows `per_s` opens in any second: it cannot hold a part under 1, and it lets a part open its whole second at once. `NEW_CONNECTIONS_PER_SECOND` (20) is the default of the key, which `config` owns from #1828. Callers: collect, the census and `relay add` of a list, each in its own issue of plan PR #1904 that waits for this one.

**Design.** `Table::pace(gap: Duration)`: the state holds `Option<Duration>`, and `try_open` checks `all_opens.room(now, gap, 1)` beside the limit of each address. A `gap` of zero is no pace. The doc comments of `Table::pace`, `State` and `NEW_CONNECTIONS_PER_SECOND` (now the default of the key that `config` reads, #1828) and the text of `Shared` in `docs/spec/code.md` say the gap. `Spec change:` line for `docs/spec/code.md`. Out of scope: which part each role takes (the key's row; `config::Derived`), the callers.

**Acceptance**
- [ ] `evidence::new_connections_keep_the_global_pace`: 40 relays on 4 addresses that start at once, with a gap of 200 ms, open at least 200 ms apart and at most 5 in any second; without a pace the limit of each address alone lets 16 through in the first second. The test's own list of upgrade instants is the oracle
- [ ] `evidence::pace_below_one_a_second`: with a gap of 4 s (the census part at a key of 1), 6 relays on 6 addresses open at 0, 4, 8, 12, 16 and 20 s (injected clock)
- [ ] `addr::pace_gap_with_address_limit`: on one address, a gap of 100 ms still opens at most 4 in any second; a gap of zero opens what the address allows; no stamp of a refused open is counted
- [ ] `cargo test -p bigbrotr-net` passes
