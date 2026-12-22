Title: CollectionPaused fires when collect stops its live subscriptions at the collection guard, and the role state is paused
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, core
Locks: docs
Depends on: #558, v03-app-status-first-screen

**Goal.** When live collection stops for a full disk, the verdict is `fail`, the heartbeat stops and one `firing` post goes out at that moment.

**Context.** `docs/spec/flow.md#alerts` (the row `CollectionPaused`, the paragraph "Severity and verdict"), `docs/spec/flow.md#disk` (the collection guard at 4/3 of `disk_free_min`), `docs/spec/api.md#res-status` (the role state `paused`), `docs/spec/cli.md#errors` (the screen). By the rules of #558 the alerts at that moment are `DiskLow` and `HistoryCreditZero`, both `warn`: the verdict stays `warn`, the heartbeat goes on, and `InsertRejected` fires only later, at the engine refusal. The role states of today are `running`, `idle`, `stopped`, `stale`.

**Design.** The state needs no writer: the `governor` row has `live = 'closed'` only at the collection guard, so `status::build` gives collect the state `paused` while it holds, and `running` again after. The rule `CollectionPaused`, `critical`, holds while the state is `paused`; its `fix` is `bigbrotr status disk`; its `says` is the cell of the table. No hold time: the pause is the fact. The rule is in the generated Prometheus rules file and in the documentation page as every rule. Out of scope: the guards (v0.2), the text of `status disk`.

**Acceptance**
- [ ] `alerts::collection_paused_is_critical` (real engines, injected free space): below the collection guard the state of collect is `paused`, the next tick of maintain fires `CollectionPaused`, `status --json` has verdict `fail` with that reason and `roles.collect.state` `paused`; above the guard the state is `running` and the rule resolves
- [ ] `alerts::heartbeat_stops_when_unhealthy` holds with `CollectionPaused`: no heartbeat request while it fires
- [ ] `alerts::rules_match_spec` reads the row `CollectionPaused` of `docs/spec/flow.md#alerts` with its severity, what it says and its fix
- [ ] `render::status_paused`: a document with `roles.collect.state` `paused` and a firing `CollectionPaused` renders the verdict line and the collect line of the example of `docs/spec/cli.md#errors` (`○ paused`)
