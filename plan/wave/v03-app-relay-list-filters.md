Title: relay list filters by socket state and by what a relay requires and lists the candidates, and a command that this build does not have exits 2
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #2419, #2425

**Goal.** `relay list --socket`, `--requires` and `--candidates` print what they ask, and `unbuilt` has the exit code of a retry that cannot succeed.

**Context.** `docs/spec/cli.md#relay` (the filters; `--socket <state>` shows the socket columns), `docs/spec/collect.md#backoff` (the two examples of these columns), `docs/spec/census.md#validation` (a candidate: `waiting` or `expired`), `docs/spec/cli.md#exit-codes` (`unbuilt` is in row 2). `crates/bigbrotr/src/relay/mod.rs` refuses the three flags as `unbuilt`, while the store reads them all: `RelayFilter::{socket, requires}` (`crates/store/src/lookup/relays.rs`) and the page of `crates/store/src/lookup/candidates.rs`. `Failure::unbuilt` (`crates/bigbrotr/src/cli/fail.rs`) is `Class::Runtime`, exit 1, "a retry later can succeed"; only another build changes its answer.

**Design.** The flags fill the fields of `RelayFilter`; text, `-q`, `--all` and `--json` work as with every other filter. `--socket` and `--health down` print the socket columns in place of the default ones, in the 80 columns of #2425. `--candidates` prints the page of the queue as its own document `bigbrotr.candidates/1` (URL, network, source, status, attempts, next attempt, last reason), because a candidate is not a relay (`docs/spec/api.md#res-relays`); with another filter of relays it exits 2. A candidate URL prints inert. `Failure::unbuilt` becomes `Class::Usage`, with its tests; its problem keeps the type `unbuilt` and the fix `bigbrotr --version`.

**Acceptance**
- [ ] `relay_list::socket_filter` (real engines): relays in the states `connected`, `backoff` and `refused`: `--socket connected` lists the first, `--socket backoff,refused` the two others with the columns of the examples, equal to the test's own SQL on `relay_status`; `--socket nope` exits 2
- [ ] `relay_list::requires_filter`: `--requires auth` lists the relays with `auth_required`; `--requires payment` lists none before v0.5
- [ ] `relay_list::candidates`: `--candidates` lists every `candidate` row once over its pages, with source and status; with none it prints `no candidates`; `--candidates --state active` exits 2
- [ ] `unbuilt` exits 2: each command that is still a stub exits 2 with the problem `unbuilt`, and the three flags no longer give it
