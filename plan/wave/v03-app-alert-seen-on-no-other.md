Title: The share of new events that only one relay gave is seen_on_no_other, and its alert is SeenOnNoOtherHigh
Type: Feature
Labels: critical
Milestone: v0.3
Lane: store-schema, collect, app

**Goal.** The operator's number and the reader's statistic for "events that only this relay gave" have one root, `seen_on_no_other`, so no surface calls a relay the source of an event.

**Context.** `docs/spec/README.md#vocabulary` ("seen on no other"; rule 11: a name claims no more than was observed), `docs/spec/api.md#names` (the row of `sole_source`). Today `docs/spec/flow.md#sole-source` defines the sole-source share, the PostgreSQL column `relay_status.sole_source` holds it (`docs/spec/data.md#postgresql`), the alert `SoleSourceHigh` reads it (`docs/spec/flow.md#alerts`), the give-up step `sole_closed` uses it (`docs/spec/flow.md#give-up-order`), and `alerts` of `bigbrotr.relay/1` names the alert. The test `alerts::tests::rules_match_spec` reads the alert table of `flow.md`; the settled-schema test reads the PostgreSQL block of `data.md`.

**Design.** One rename with every consumer, the measurement unchanged (the last 24 h, live, on the 1-in-64 sample): the column `seen_on_no_other` in `migrations/postgres/0001_record.sql`, edited in place, and in the PostgreSQL block of `data.md`; the alert `SeenOnNoOtherHigh` with the anchor `#seen-on-no-other-high`; the step `no_other_closed`; the section `flow.md#seen-on-no-other` with its text ("the share of the bodies that a live event made new and that no other relay gave"); the fix and the words of `status relay <relay>`; the Prometheus rules file; the alert page of the guide. No earlier name stays beside the new one. Ordinary cases: fewer than 1,000 ids in the sample (no share, no alert); one relay above 25%; a relay with a share and no live socket. Out of scope: the statistic `seen_on_no_other` of a month (#697).

**Acceptance**
- [ ] `alerts::rules_match_spec` reads the row `SeenOnNoOtherHigh` of `docs/spec/flow.md#alerts` with its severity, what it says and its fix, and no rule or text of the binary holds `SoleSource` or `sole_source`
- [ ] `alerts::seen_on_no_other_fires` (real engines): a relay whose share is above 25% on a sample of at least 1,000 ids fires `SeenOnNoOtherHigh` with the relay as its subject; below 1,000 ids no alert fires and the column is NULL
- [ ] `tables_match_data_md` passes with the column `seen_on_no_other`, and `status relay <relay> --json` prints the share under that name
- [ ] `relay show <relay> --json` lists the firing alert by its new name in `alerts`
