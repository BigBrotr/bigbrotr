Title: relay_day counts the pairs of a withheld kind apart, and the other statistics of one relay are built without the withheld kinds
Type: Feature
Labels: critical
Milestone: v0.6
Lane: store-schema, data
Depends on: #689, #697, #698, #744, #745, #1989

**Goal.** A number of one relay can be given to an anonymous reader with no event of a withheld kind in it, from its table, with no second read.

**Context.** `docs/spec/api.md#withheld` (point 2: "No number of one relay holds them"), `docs/spec/statistics.md` (`relay_day`, `seen_only_here`, `overlap`, `relay_removal_month`, `relay_lag`; `author_relay`, which leaves the withheld kinds out with `kind NOT IN ({withheld})`). `relay_day` has no kind, so `days` of a relay less the count of the other kinds is the withheld events of one relay on one day; the four other tables have no kind either, and for a relay that holds only gift wraps each of their numbers is a count of them. The removal statistics already leave the restricted kinds out.

**Design.** The schema files are edited in place (`docs/spec/data.md#fold`), and the tables are derived: a rebuild fills them. `relay_day` gains `withheld UInt64` (of `n`, the pairs of a withheld kind: `countIf(readded = 0 AND kind IN ({withheld}))` from `day_pairs`), and `bb.relay_day` gains `withheld`. The jobs of `seen_only_here`, `overlap`, `relay_removal_month` and `relay_lag` read with `kind NOT IN ({withheld})`, for every caller; a reader with a token has the kinds of a relay in `relay_kind_month`. The same pull request changes the DDL and the job SQL blocks of `docs/spec/statistics.md` and the sentence of each table that says what it counts (a `Spec change:` line). The tables of v0.8 that count per relay take the same clause when they are built. Ordinary cases: a relay with only withheld kinds (`n` = `withheld`; no row in the four tables); a relay with none; a month that is rebuilt. Out of scope: the reads (#v06-serve-withheld-kinds).

**Acceptance**
- [ ] `stats::relay_day_withheld_apart` (real engines): on a fixture with kind 1 and kind 1059 pairs on one relay and day, `n` is all of them and `withheld` the kind 1059 pairs, equal to the test's own SQL over `sightings`
- [ ] `stats::relay_tables_without_withheld` (real engines): `seen_only_here`, `overlap`, `relay_removal_month` and `relay_lag` of a fixture equal their direct queries with the withheld kinds left out, and a relay that holds only gift wraps has no row in any of them
- [ ] `tables_match_data_md` passes with the column `withheld`, and `stats_as_of_after_rebuild` passes on the five tables
