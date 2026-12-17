Title: collect gives the chain its epoch length, hot months, cold quota and clock, and the cold total holds history end to end
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect
Depends on: #590, #1388, #1438

Replaces: #1333

**Goal.** collect gives its chain the inputs of #590 through `Writer::with_inputs(chain::Inputs { epoch, hot, cold_quota, clock })`, and `chain::cold_total_holds_history` passes on the role.

**Context.** #1333 with the box `chain::cold_total_holds_history`, moved from #1388 (spec answer on PR #1536): the test needs history that the role drives (#1438) and a chain with hot months and the cold quota (this issue), and #1388 gives the collect side of the hold (`collect::flow::tests::cold_hold_keeps_the_governor_credit`). Today collect builds the writer without the inputs, so the chain runs as at v0.1: 2 s epochs, every month hot (`Hot::Every`), no cold buffer, no `pinned` move.

- `epoch`: the receiver of the epoch-length channel that `Governor::new` sends on (`docs/spec/flow.md#epoch`, "The epoch length").
- `hot`: a `watch` channel of `Hot::History(months)`, the months of the history windows in flight that the scheduler gives (`docs/spec/collect.md#scheduler`, `docs/spec/flow.md#epoch`, "Hot and cold months").
- `cold_quota`: 1/8 of the rest of the collector share, at most `chain::COLD_QUOTA_MAX` (`docs/spec/flow.md#permits`, from `Derived`).
- `clock`: `chain::Wall`.

A collect test that needs old-month live events at once gives its writer a clock it moves (`testkit::Manual`), or keeps `Hot::Every`.

**Design.** `collect/mod.rs` builds the inputs and passes them to the collect writer; the scheduler of #1438 sends the months of its windows in flight on `hot`. Out of scope: the crash drill and the staging run with cold months (#1334).

**Acceptance**
- [ ] `collect` builds its writer with the governor's epoch channel, the scheduler's hot months, the cold quota of `Derived` and `chain::Wall`. A collect test with one history window of an old month and one live relay that sends events of a third old month shows: the rows of the window's month land in the next epoch; the rows of the third month wait, with the relay's live `pinned` set by SQL; and both are in the record after the clean stop, with `pinned` NULL
- [ ] `chain::cold_total_holds_history` as `docs/spec/flow.md#epoch` states it, on the role
- [ ] Hostile: one replay relay sends events of 242 months live beside 3 relays of the current month: only it reaches 32 MB of cold bytes and stops its reads; its live session ends by the pause limit and its gap is asked as `req`; no live session of the other relays ends. Oracles: the replay log (old-month bytes sent per relay, the gap's `req`) and `sessions FINAL` by SQL
