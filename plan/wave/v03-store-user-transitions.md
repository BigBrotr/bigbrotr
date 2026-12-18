Title: relay add, block and unblock write the user's transitions through store, each under the lock of its registry row
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema
Depends on: v03-store-census-writes

**Goal.** `Store` writes the user's transitions of `relay add`, `relay block` and `relay unblock` (#v03-app-relay-cmds), so `crates/bigbrotr` writes the registry with no engine client (`docs/spec/code.md#dependency-rules`, rule 7).

**Context.** A user transition is no judgement and runs on the CLI's session (`docs/spec/data.md#postgresql`); `docs/spec/census.md#registry-writes` keeps the census off it. `relay add` makes the first attempt (`docs/spec/census.md#validation`). `docs/spec/census.md#life-cycle`, `docs/spec/data.md#relays`.

**Design.** Methods of `Store`; each is one transaction that first locks the `relay` or `candidate` row of the URL, then the ClickHouse copies through a census epoch:
- `relay_add(url, at) -> Added`: a relay: `Known` with id and state, nothing written; a candidate: `waiting` again; else a candidate, source `operator`. `next_attempt_at` = at + 10 min (the ladder's second step), so the census never tries a URL during the CLI's attempt, and tries it after a CLI that stopped.
- `relay_added(url, at, Validation)`: its result, as `CensusLock::validated` writes it.
- `relay_block(url, at)`: a relay in another state becomes `blocked`, health `unknown`; a candidate gives way to a `blocked` relay with its discovery columns; an unknown URL: host if new, a `blocked` relay (source `operator`); each with a `relay-block` log row.
- `relay_unblock(url, at)`: `blocked` becomes `dormant`, same id, `recheck_at` = at, a `relay-unblock` log row.

A failed copy is the call's error; the same call again writes the copy that the newest log row lacks. No new `store::Error` variant. Out of scope: text, confirmation (#v03-app-relay-cmds), `relay alias`.

**Acceptance**
- [ ] `user_transitions::add`: a new, an `expired`, a `waiting`, a known and a `blocked` URL give their `Added`, `next_attempt_at` = at + 10 min, no write for the last two; `relay_added` with `Passed` enters the relay as `CensusLock::validated` does
- [ ] `user_transitions::block_and_unblock`: block of an `active` relay, a `dormant` one, a candidate and an unknown URL, then unblock: states, ids, `recheck_at` and log rows follow `docs/spec/census.md#life-cycle`; copies equal the PostgreSQL rows
- [ ] `user_transitions::block_beside_a_judgement`: a `judge` that waits on the row lock of `relay_block` gives `Stale`; a `relay_block` that waits on a `judge` logs the judged state as `from_state`
- [ ] Hostile and restricted: a URL that the URL rules refuse is `Error::Url` before any write; a block keeps `secret_path`; with the copy table renamed the call fails, the PostgreSQL change stays, and the same call after the rename back writes the copy
- [ ] Fault injection: a backend killed between the statements of each transaction leaves the state before it
