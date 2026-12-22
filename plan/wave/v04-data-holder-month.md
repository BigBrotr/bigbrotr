Title: holder_month counts each event of a month by its set of relays: the relays in the order of size against the events seen, and the events seen only on one host or in one network
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #1995, #697, #689, v04-schema-questions

**Goal.** The monthly runner fills `holder_month` for a month from the slices of `seen_only_here`, so "how many relays hold half of the events" and "how many events depend on one host" are rows of a table.

**Context.** `docs/spec/statistics.md#holder-month` (the statement, the dims `rank`, `cover`, `no_other_host`, `no_other_network`, the fixed-size states in key order, the measured cost: 26.3 s and 584 MiB for 210 M sighting rows), `#monthly`, `#seen-only-here` (the restricted kinds, the limits of the name). The rank of the month comes from `relay_day` (#689).

**Design.** `crates/jobs/sql/holder_month.sql` (one closed slice `[{a}, {b}]`, the restricted kinds as the parameter `{restricted}`) and `holder_month_rank.sql` (the rank rows, once before the slices). The job reads the rank rows that it wrote and the hosts and networks of `relays` into four arrays and passes them as parameters; no statement joins the sightings with a table. The table joins the run of the monthly runner after `seen_only_here`, with the partition replace of #1995; `month` is a `Date` here, so the id of the partition that the job gives `place::replace_partition` is `YYYYMMDD`, the first day of the month, not `YYYYMM` (`docs/spec/statistics.md#month-replace`). The key of `no_other_network` is the name of the network. Ordinary edges: a month with one relay (every event `on_one_relay`), an event on a relay and its alias (one relay), a tie of two relays by pairs (the lower id first), a relay outside the first 1,000 (still a row), an event of 2019 (no row: the overflow values of `mon` have none). Out of scope: the census dims (#v05-data-holder-month-census), the views.

**Acceptance**
- [ ] `holder_month_equals_direct`: the fixture of `docs/spec/statistics.md#claim-tests`; the rows of `rank`, `cover`, `no_other_host` and `no_other_network` equal a direct query on `sightings`, `relays` and the relay map
- [ ] `holder_month::slices_sum`: the month in two slices gives, summed by the key, the rows of the month in one slice, with an event at the last second of the first slice counted once
- [ ] `holder_month::cover_counts_each_event_once`: the sum of `events` over the `cover` rows equals the events of the month with a holder, restricted kinds left out, and no `cover` row has a relay without a `rank` row
- [ ] `holder_month::month_replaced`: a run through `place::replace_partition` leaves the rows of the month in the table; a second run after a new sighting on a second host moves the event out of `no_other_host`, and no row of the first run stays
