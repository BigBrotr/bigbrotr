Title: relay_first counts the relay of the first live arrival of each new event, by whether its author declares the relay, and restricted_served counts restricted kinds that a relay gave with no AUTH
Type: Feature
Labels: critical
Milestone: v0.5
Lane: data
Depends on: #1994, #696, #745, v05-schema-questions

**Goal.** Two step files fill `relay_first` and `restricted_served` from the working tables of each insert day: which relay delivered an event first to this host, and which relays gave direct messages and gift wraps to a reader that did not authenticate.

**Context.** `docs/spec/statistics.md#relay-first`, `#restricted-served` (the statements, the names and their limits), `#day-job` (the pass columns `day_events.pubkey`, `day_events.lr` and `day_pairs.la`, which #1994 fills), `#write-relay-span` (#696), `#delay-first` (the live-only rule, #745). `docs/spec/collect.md#restricted`.

**Design.** `crates/jobs/sql/relay_first.sql` and `restricted_served.sql`, written for a range of insert days so the rebuild runs them; `relay_first` in the step order after `write_relay_span`. `relay_first` reads `day_events` only (the rows with `k_before = 0` and a live arrival) and the list versions of the day's authors; the restricted kinds come from `core::kinds` as the parameter `{restricted}`; `restricted_served` counts only pairs with `la` above 0. Both tables join the rebuild list and the tables that a relay map reload rebuilds. Ordinary edges: an event with one live relay (`arrived_first` 1 of `arrived_live` 1), two arrivals in the same millisecond (the lower relay id), an event with no live arrival (in no row), a kind 1059 event (not in `relay_first`), a restricted event on an alias address (its canonical relay). Out of scope: the views and documents.

**Acceptance**
- [ ] `relay_first_live_only`: the fixture of `docs/spec/statistics.md#claim-tests`; the table equals a direct query on `sightings`, `events` and the kind 10002 versions
- [ ] `relay_first::first_within_live`: for every row `arrived_first` ≤ `arrived_live`, and over the relays the sum of `arrived_first` equals the new events of the day with a live arrival
- [ ] `relay_first::declared_at_created_at`: an author whose list named the relay only in a later version reads `no`; a version stored at `meta` reads `unknown`
- [ ] `restricted_served_anon_only`: the fixture of `#claim-tests`; a pair counts once, on the insert day of its first anonymous served row, also when a `req` row follows a `neg` row a day later; a rebuild gives the rows of the day job, with no row of insert day 0
- [ ] `stats::first_and_restricted_as_of`: the sums with `ins ≤ T` of both tables give the rows of the first of two insert days alone
