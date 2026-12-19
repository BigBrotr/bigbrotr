Title: relay add, block and unblock write the user's transitions in PostgreSQL alone, each under the lock of its URL and of its row
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store, store-schema
Depends on: v03-store-census-writes, v03-store-url-lock

**Goal.** `Coordination` writes the user's transitions of `relay add`, `relay block` and `relay unblock` (#v03-app-relay-cmds) in PostgreSQL, so `crates/bigbrotr` writes the registry with no engine client (`docs/spec/code.md#dependency-rules`, rule 7).

**Context.** A user transition is no judgement: the CLI's session writes it (`docs/spec/data.md#postgresql`, `docs/spec/census.md#registry-writes`). The `cli` service may insert nothing in ClickHouse (`docs/spec/deploy.md#services`): the census copies the log rows (#v03-store-census-log-copies). `docs/spec/census.md#validation`, `#life-cycle`, `docs/spec/data.md#relays`.

**Design.** Methods of `Coordination`, PostgreSQL only, each one transaction: the URL lock of #v03-store-url-lock, then the row lock (`FOR NO KEY UPDATE`), then its `at` from its clock:
- `relay_add(url, clock) -> Added`: a relay: `Known` with id and state, nothing written; a candidate: `waiting` again; else a candidate, source `operator`. `next_attempt_at` = at + 10 min, so the census never tries a URL during the CLI's attempt, and tries it after a stopped CLI.
- `relay_added(url, clock, Validation)`: its result, as `CensusLock::validated` writes it.
- `relay_block(url, clock)`: a relay in another state becomes `blocked`, health `unknown`; a candidate gives way to a `blocked` relay with its discovery columns; an unknown URL: host if new, a `blocked` relay (source `operator`); each with a `relay-block` log row.
- `relay_unblock(url, clock)`: `blocked` becomes `dormant`, same id, `recheck_at` = at, a `relay-unblock` log row.

No new `store::Error` variant. Out of scope: `relay alias`.

**Acceptance**
- [ ] `user_transitions::add`: a new, an `expired`, a `waiting`, a known and a `blocked` URL give their `Added`, `next_attempt_at` = at + 10 min, no write for the last two; `relay_added` with `Passed` enters the relay as `CensusLock::validated` does
- [ ] `user_transitions::block_and_unblock`: block of an `active` relay, a `dormant` one, a candidate and an unknown URL, then unblock: states, ids, `recheck_at` and log rows follow `docs/spec/census.md#life-cycle`
- [ ] `user_transitions::one_row_per_url`: a block and an add, a block and a `seed`, and an add and a listed URL (`Store::relay_id`) of one new URL at once give one row in `relay` or `candidate`; an add, then the listed URL, and the reverse: the relay alone
- [ ] `user_transitions::block_beside_a_judgement`: a `judge` that waits on the row lock of `relay_block` gives `Stale`; a `relay_block` that waits on a `judge` logs the judged state as `from_state` and an `at` after the judged row's
- [ ] Hostile and restricted: a URL that the URL rules refuse is `Error::Url` before any write; a block keeps `secret_path`; a backend killed between the statements of each transaction leaves the state before it
