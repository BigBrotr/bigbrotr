Title: relay_list_stats counts what the current relay lists declare, and relay_declared counts the authors seen on each relay and those that declare it
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Depends on: #695, #696, v04-schema-questions

**Goal.** After each `relay_list` step one more whole table says how many authors publish a relay list, how long and how old the lists are, which relays they name, and how many declared relays do not answer or are not known; and `relay_declared` has its two author counts.

**Context.** `docs/spec/statistics.md#relay-list-stats` (the classes and their rows), `#relay-declared` (the columns `authors_seen`, `declared_authors` and the statement), `#follows` (the swap). `relay_list` and `current`: #695; `relay_declared`: #696. State and health are those of the latest `relay_state_log` row with `at` before the end of insert day *d*, so a second run for the day writes the same rows.

**Design.** `crates/jobs/sql/relay_list_stats.sql`: one statement per class into `relay_list_stats_next`, then the exchange; in the step order after `relay_list`. Class `relay` maps a URL to its canonical relay through `relays.url` and the relay map; a URL with no relay counts in `known` under `not_known`. Class `active` reads the last ended month of `author_day` by `pk8`. The test of `relay_declared` checks the two counts that the statement of #696 writes. Ordinary edges: an author with an empty list (size 0), a list of one URL twice (one pair), a URL that is an alias (its canonical relay), a list dated in the future (age 0), no ended month yet (no `active` row). Out of scope: the view, the health of v0.5 checks (the same statement reads them when they exist).

**Acceptance**
- [ ] `relay_list_stats_equals_direct`: a fixture with five lists (markers `read`, `write` and none; an alias URL; a URL of no relay; a relay that is `down`; a `dormant` relay; a list with no URL, size 0 from `current`); every row of the five classes equals a direct query on the kind 10002 winners, `relays` and the registry state
- [ ] `relay_list_stats::active_share`: of three authors active in the last ended month, the two with a list count under `listed` and one under `not_listed`; a gift-wrap key is in neither
- [ ] `relay_declared_counts_authors`: on the fixture of `stats::relay_declared` of #696, `authors_seen` is the authors seen on the relay and `declared_authors` those of them whose current list names it, any marker; an author with only a kind 4 event on the relay is in neither
- [ ] `relay_list_stats::swapped_whole`: after a new kind 10002 version that drops a relay, the next step gives the new counts and no row of the old table stays
