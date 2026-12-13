Title: Every probe of live relays counts each new IPv4 connection in one pace of 1 s
Type: Bug
Labels: correctness
Milestone: v1.0
Lane: gates

**Goal.** Each probe under `gates/` that dials public relays keeps the row "A probe of live relays" of `DECISIONS.md`.

**Context.** The code of `dev` at 606f212, not run:

- `gates/alias/run`: `ALL_SPACING = 0.3` (up to 3.3 starts a second); `resolve` sorts IPv4 first; no control connect; the report counts `fail: local` under `down`.
- `gates/nip77-share/src/main.rs`: relay opens wait for `turn`, 1 s apart. `canary` (one connect in 15 s) and `Canary::control` (one after an IPv4 open that fails at TCP) do not: 1.07 + q connects a second for a share q of failing opens.
- `gates/transitions/run check`: 16 workers, a pace per URL only. `collect` keeps the row.

**Design.** One pace per probe; every IPv4 connect takes a slot of it.

- `alias`: `ALL_SPACING = 1.0`. IPv6 first, IPv4 when that fails at TCP. After an IPv4 connect that fails at TCP, one control connect to `1.1.1.1:443` through the pace: when it fails too, the fault is local. An endpoint that ends on a local fault is `not_measured`, apart from `down`. Over 5% of the endpoints not measured: the line `NOT VALID` and exit 1.
- `nip77-share`: `canary` and `Canary::control` take a slot of the IPv4 pace; a control takes the next slot, before the relay opens that wait.
- `transitions check`: its dials start 1 s apart, all URLs together.

Out of scope: `tools/longrun` and the job limits (a run that no longer fits: a leftover under the lock `process`); a run on live relays.

**Acceptance**
- [ ] `gates/alias/run --self-test`, with a clock of the test: the starts of 3 endpoints and one control connect are each 1.0 s or more apart; a host with both families is dialled on IPv6 first; a report with 6% of the endpoints `not_measured` prints `NOT VALID`, and none of them is in a `down` count
- [ ] `cargo test --manifest-path gates/nip77-share/Cargo.toml`, under paused time: 5 relay opens, 3 controls and 2 canary connects start pairwise `OPEN_GAP` or more apart, and a control asked while 5 opens wait starts before the second of them
- [ ] A test of `gates/transitions/run check`, with a clock of the test: the dials of 5 URLs with 16 workers start 1 s or more apart
- [ ] The PR lists every call that opens a connection (`grep -rnE 'open_connection|TcpStream::connect|new WebSocket|urlopen' gates/`) with the line of its slot, or why it needs none
