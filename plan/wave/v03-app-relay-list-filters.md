Title: relay list filters by socket state and by what a relay requires, lists the candidates, and a command that this build does not run exits 2
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #2165

**Goal.** `bigbrotr relay list --socket`, `--requires` and `--candidates` print what they ask, and `unbuilt` has the exit code of a retry that cannot succeed.

**Context.** `crates/bigbrotr/src/relay/mod.rs:63-71` refuses the three flags as `unbuilt`; the store filter for them is a box of #2165 (`RelayFilter`, `crates/store/src/lookup/relays.rs:50`). Spec: `docs/spec/cli.md` (the `relay list` row: `--socket probe|connected|backoff|refused|revisit`, `--requires auth|payment`, `--candidates`; v0.3), `docs/spec/cli.md#relay` (`--socket <state>` shows the socket columns: state, attempts, next attempt, last error or refusal; the examples in `docs/spec/collect.md#backoff`), `docs/spec/api.md#res-relays`. `Failure::unbuilt` (`crates/bigbrotr/src/cli/fail.rs:76-88`) is `Class::Runtime`, exit 1 ("a retry later can succeed"); only a newer build changes its answer, so `docs/spec/cli.md#exit-codes` now lists it under 2 (this plan).

**Design.** The three flags fill the fields of `RelayFilter` of #2165; text, `-q` and `--json` as the other filters. `--socket` prints the socket columns in place of the default ones. `--candidates` pages the candidates with their source and validation state. `Failure::unbuilt` becomes `Class::Usage`; it goes with its last caller (`upgrade` #638, `config env` and `completions` #559). Hostile, race and restricted cases: a candidate URL with control characters (printed inert, `docs/spec/security.md#output`); a relay whose socket state changes between the page and the next (the cursor holds); a reader with no grant on `candidate` (exit 1 with the problem). Out of scope: the store filter (#2165).

**Acceptance**
- [ ] `relay_list::socket_filter` (real engines): relays in the states `connected`, `revisit` and `backoff`; `--socket connected` lists only the first, `--socket connected,backoff` both, each with the socket columns, equal to the test's own SQL on `relay_status`
- [ ] `relay_list::requires_filter`: `--requires auth` lists the relays with `auth_required`; `--requires payment` lists those whose last `nip11` check declares payment, none before v0.5; an unknown value exits 2 before any read
- [ ] `relay_list::candidates`: `--candidates` lists the `candidate` rows with source and state, pages with `--cursor`, and with no candidate prints "no candidates"
- [ ] `unbuilt` exits 2: the unit test of `main::exit_code` gives 2 for `Failure::unbuilt`, whose problem keeps the type `unbuilt` and the fix `bigbrotr --version`; the three flags no longer give it
