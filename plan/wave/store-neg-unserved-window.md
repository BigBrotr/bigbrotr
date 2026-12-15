Title: The writer keeps the window of an ok NIP-77 session that counted unserved ids, so sessions FINAL covers it
Type: Task
Labels: critical
Milestone: v0.2
Lane: store, core

**Goal.** The stored final row of an `ok` `neg` session keeps its window `[t_from, t_to)` whatever its `missing`, as `docs/spec/data.md#sessions` (the all-or-nothing paragraph) and `docs/spec/collect.md#nip77` ("Unserved ids") say.

**Context.** On `dev`, `crates/store/src/writer.rs:934-936` (`From<SessionRow> for SessionRecord`) writes `t_from = t_to` for a `neg` row with `missing > 0`, also `ok`; `crates/store/tests/chain.rs`, `final_row_covers_what_it_read`, asserts it, and the doc line of `core::session::Status::covers_nothing` says it. So the newest month of a relay with one unserved id is never covered in `sessions FINAL`, which the scheduler reads as its coverage (#collect-neg-unserved). Lane core only for that doc line: it must change in the same PR.

**Design.** The writer drops `|| s.missing > 0`: a closed `neg` row covers nothing unless it is `ok`; `collect` decides `ok` or `violation` by the rule (#collect-neg-unserved). The test follows the changed spec: its expected window is written out from the status table of `data.md#sessions`, not from the writer. The doc line of `covers_nothing` drops "or ends with `missing > 0`". Out of scope: the 1% rule (collect), presence (#store-schema-presence-unserved).

**Acceptance**
- [ ] `chain::final_row_covers_what_it_read`: for every method, every status and `missing` 0, 1 and 3, the `t_from` read from `sessions FINAL` equals the spec table: an `ok` `neg` row with `missing` 1 keeps its window; a `violation` `neg` row with `missing` 10 covers nothing; an `interrupted` `neg` row covers nothing with any `missing`
- [ ] `chain::neg_unserved_row_replaced`: race: an `open` `neg` row, then its final `ok` row with `missing` 1 and `unserved` [E] in a later epoch, then the same final row again (a retried commit): `sessions FINAL` holds one row, the window kept, `unserved` [E]
- [ ] `chain::neg_unserved_hostile_restricted`: hostile: `missing` 1,000 with 100 ids in `unserved`, the window kept as sent and `unserved` stored as sent; restricted: the row written and read back as the SQL user `collect` with its grants
