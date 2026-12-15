Title: Store gives collect the refused history sessions of each relay: status, method, access, top, asked bottom and start
Type: Task
Labels: critical
Milestone: v0.2
Lane: store

**Goal.** One `Store` call gives collect each history window that a relay refused (`refused_auth`, `refused_size`, `refused_age`), so the plan stops at a refused window also after a restart.

**Context.** #collect-history-stops fills `plan::Relay.refused` from the record when collect starts. collect cannot read it: only `store`, `query` and `jobs` name an engine client (`docs/spec/code.md#dependency-rules`, rule 7). The written windows of #1379 are not enough: a refused row writes `t_from = t_to` (`docs/spec/data.md#sessions`), as an `inconsistent`, a `violation` and an unchecked `req` row do. `store-scheduler-doors` of plan PR #1383 asks for the newest `t_to` and `ended` only. Missing there: `started` (the rule compares it with `relay_status.probed_at`, `docs/spec/collect.md#history-asks`), a row per refused window, `method`, the asked bottom. This call is the one path to the refused rows; a newest top is a fold of them.

**Design.** `Store::refused_sessions() -> Vec<Refused>`, every relay in one call: one statement on `sessions FINAL` as the user `collect`, with `status IN ('refused_auth', 'refused_size', 'refused_age')` and `method IN ('req', 'neg')`. One row per relay, status, method, access and `t_to`: the session with the newest `started`. So a window refused once per probe stays one row: about 3 rows per relay, 58,000 at the 19,286 URLs of `docs/EXIT.md#v0.2` row 8. `Refused`: `relay`, `status`, `method`, `access`, `t_to`, `asked_from`, `started_ms`. `asked_from` is `since` of `filter` (the asked window, `docs/spec/data.md#sessions`); a `filter` that gives none, or one above `t_to`, gives `asked_from = t_to`: an unknown asked window is an empty one. Out of scope: the caller; the written windows and the bytes served (#1379).

**Acceptance**
- [ ] `refused::rows_equal_model`: a property over generated final rows of 3 relays, with each of the eleven statuses, `live`, `req` and `neg`, both accesses and `t_from = t_to` on rows that are not refused: the call, through the store of the user `collect`, equals a fold of the generated rows in the test
- [ ] `refused::newest_final_row_per_window`: the `open` row and the `refused_age` final row of one session, written in two inserts with no merge, give one row; a session that is still `open` gives none; three `refused_auth` sessions on one top give the row of the newest start
- [ ] `refused::asked_from_of_filter`: `asked_from` equals `since` for the `filter` text that `crates/net` writes for a `neg` and for a `req` history session; a `filter` that is not JSON, has no `since`, or has `since` above `t_to` gives `asked_from = t_to`, and the call still gives every other row
