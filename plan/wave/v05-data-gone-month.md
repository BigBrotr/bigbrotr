Title: gone_month sums the copies gone over all relays per audit month and month of the event, with the audited ids of each relay counted once
Type: Feature
Labels: critical
Milestone: v0.5
Lane: data
Depends on: #744, v05-schema-questions

**Goal.** One step keeps `gone_month` equal to the sum of `relay_removal_month` over the relays, so "what did the audited relays stop serving, by cause and by the age of the events" is a read of a few rows.

**Context.** `docs/spec/statistics.md#gone-month` (the statement), `#relay-removal-month` (the rule of `audited`: per relay the ids of one pass, then the sum), `#removal-causes`. `relay_removal_month` and its step: #744. The table has the relay first in its key, so the same answer from it reads the whole table.

**Design.** `crates/jobs/sql/gone_month.sql`, in the step order after `relay_removal_month`: for the audit months that the insert days of the range wrote, it reads every row of those months and writes each (month, window month) cell again with `as_of`; the latest `as_of` replaces the cell (`ReplacingMergeTree(as_of)`). A rebuild runs it once over every audit month; a relay map reload rebuilds it after `relay_removal_month`. Ordinary edges: an audit month with rows of a paged relay only (`audited` 0, `relays` 0, the counts by cause kept), a relay audited on two days of one month (its largest `audited`), a `back` row with no `gone` row in the month. Out of scope: the view, the document.

**Acceptance**
- [ ] `gone_month_equals_relay_sum`: on the fixture of `removal_table_equals_audit_rows` with a second relay, each cell equals the sum over the relays of the rows of `bb.relay_removal_month` cut by window month, `relays` is the relays with `audited` above 0, and `unexplained_audited` leaves out the unexplained rows of a paged relay with `audited` 0 (5 of it and 1 of an audited relay with 100 ids give 6, 1 and 100)
- [ ] `gone_month::audited_once_per_relay`: a relay audited on 30 days of one month adds the ids of one pass, not 30
- [ ] `gone_month::touched_months_only`: a day that writes rows of one audit month changes the `as_of` of the cells of that month only, and a second run of the step writes the same rows
