Title: The lookup transitions check keeps the 1 s pace and marks a URL it did not measure
Type: Bug
Labels: correctness
Milestone: v1.0
Lane: gates

**Goal.** `gates/transitions/run check` keeps its rule in the row "A probe of live relays" of `DECISIONS.md`: at most one new IPv4 connection a second, and a line that says `not measured` for a URL that failed while the IPv4 path of the host failed.

**Context.** The code of `dev` at 606f212, not run. `check` reads candidate URLs and prints one line a URL; it chose the relays of `relays.tsv`.

- It runs 16 workers, and its only pace is per URL (`DIAL_MS` in `Conn.open`).
- The socket resolves the name and tries the addresses in turn: one dial can open more than one IPv4 connection.
- It makes no control connect. Every failure is a state of its URL, such as `interrupted: no connection`.

While another probe breaks the IPv4 path, a relay that serves prints that state, and the planner drops the candidate. `collect` shares `Conn.open` and keeps the row.

**Design.** In `check` only.

- One pace for all URLs: a dial starts 1 s or more after the dial before it, and n s or more when the host of that dial has n IPv4 addresses (`guard` resolves them).
- After a dial with no connection, one control connect to `1.1.1.1:443` takes the next slot. When it fails too, the state of that line is `not measured`.
- The order of the resolver stays, and there is no 5% rule: the row.

Out of scope: `collect` and its running container; `alias` and `nip77-share`; a run on live relays.

**Acceptance**
- [ ] A test of `gates/transitions/run check`, with a clock and a resolver of the test: the dials of 5 URLs with 16 workers start 1 s or more apart
- [ ] The same test: the dial after a host with 2 IPv4 addresses starts 2 s or more after the dial of that host
- [ ] The same test: after a dial with no connection the control connect takes the next slot; that line says `not measured` when the control fails and `interrupted: no connection` when it passes
