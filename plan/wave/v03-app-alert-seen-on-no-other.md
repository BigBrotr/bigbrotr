Title: The share of new events that only one relay gave is seen_on_no_other, and its alert is SeenOnNoOtherHigh
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, store, collect, app, measure
Depends on: #1005

**Goal.** The operator's number and the reader's statistic for "events that only this relay gave" have one root, `seen_on_no_other`, so no surface calls a relay the source of an event.

**Context.** `docs/spec/README.md#vocabulary` ("seen on no other"; rule 11: a name claims no more than was observed), `docs/spec/api.md#names` (the row of `sole_source`), `DECISIONS.md` (the row of the share). Today `docs/spec/flow.md#sole-source` defines the sole-source share, the PostgreSQL column `relay_status.sole_source` holds it (`docs/spec/data.md#postgresql`), the alert `SoleSourceHigh` reads it (`docs/spec/flow.md#alerts`), the give-up step `sole_closed` uses it (`docs/spec/flow.md#give-up-order`), and `docs/spec/cli.md#relay` and `alerts` of `bigbrotr.relay/1` name the alert. The column is read in `crates/store/src/lookup/registry.rs` and `relay.rs` and in the SQL of `crates/replay/src/loadtest/row7.rs`. The test `alerts::tests::rules_match_spec` reads the alert table of `flow.md`; the settled-schema test reads the PostgreSQL block of `data.md`.

**Design.** One rename with every consumer, the measurement unchanged (the last 24 h, live, on the 1-in-64 sample): the column `seen_on_no_other` in the schema file of PostgreSQL, edited in place (one file per engine after #1005), and in the PostgreSQL block of `data.md`; the alert `SeenOnNoOtherHigh` with the anchor `#seen-on-no-other-high`; the step `no_other_closed`; the section `flow.md#seen-on-no-other` with its text ("the share of the bodies that a live event made new and that no other relay gave"); the lookups of `store`; the load test SQL; the fix and the words of `status relay <relay>` and of `cli.md#relay`. No earlier name stays beside the new one, and the row leaves `api.md#names`. Ordinary cases: fewer than 1,000 ids in the sample (no share, no alert); one relay above 25%; a relay with a share and no live socket. Out of scope: the statistic `seen_on_no_other` of a month (#697).

**Acceptance**
- [ ] `alerts::rules_match_spec` reads the row `SeenOnNoOtherHigh` of `docs/spec/flow.md#alerts` with its severity, what it says and its fix, and no rule, text or SQL of `crates/` holds `SoleSource` or `sole_source`
- [ ] `alerts::seen_on_no_other_fires` (real engines): a relay whose share is above 25% on a sample of at least 1,000 ids fires `SeenOnNoOtherHigh` with the relay as its subject; below 1,000 ids no alert fires and the column is NULL
- [ ] `tables_match_data_md` passes with the column `seen_on_no_other`, and `status relay <relay> --json` prints the share under that name
- [ ] `relay show <relay> --json` lists the firing alert by its new name in `alerts`
