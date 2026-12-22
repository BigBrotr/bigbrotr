Title: query --with relays gives each event its relays, and --format csv and --compare give a statistic as a file and against another period
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: v04-core-statistics-index

**Goal.** A researcher gets "event and relay" for a moderate set in one read per page, takes a statistic as a file that says when it is not whole, and reads a change with both values.

**Context.** `docs/spec/api.md#res-events` (`with=relays`), `#res-stats` ("As a file, and against another period": the one CSV rule, the sign of a next page, `compare`), `#res-stats-index`. Today only the relay list has a CSV, by a rule of its own.

**Design.** `with: [relays]` in the filter of the query core and `query --with relays`: one read on the `sightings` key for the events of the page, inside the estimate; the maximum `limit` is 100 with it; each item gains `relays` (`relay`, `method`, `first_seen_ms`). Measure that read at 1 and 128 clients and write it into `docs/spec/api.md#read-paths`. `--format csv` on every `stats` command that prints items and on `relay list`: one row per item, one writer for all. A page that has a next one prints one line `more:` on stderr with the cursor; `--all` writes every row under one header. `--compare previous|year`: the core reads the second period of the same table and adds `compared`, `change` and `coverage_changed` to each item. Ordinary cases: an event with no sighting; provenance `off` (`relays` `null` with its word); a `null` cell and an empty text; the running month (`change` `null`); the other value 0. Out of scope: HTTP and the file name (#v06-serve-csv-compare-with-relays); CSV of an event list.

**Acceptance**
- [ ] `events::with_relays_equals_sightings` (real engines): each item's `relays` equal `bb.sightings_of` of its id; `--limit 101` with `--with relays`, and `--with fields`, exit 2 with `invalid-filter`
- [ ] `csv::equals_json`: for each v0.4 question and `relay list`, one row per item of the JSON page with the same values under the field names, a nested field as its path with `.`; `null` is an empty cell, an empty text is `""`, and a cell that starts with `=` gets a leading `'`
- [ ] `csv::says_when_more_follows`: 120 items with `--limit 100` print 100 rows and one line `more:` on stderr; `--all` prints 120 rows, one header and no such line
- [ ] `stats::compare_has_both_values` (real engines): `--compare previous` on `events`, `replication`, `authors` and `deletions` gives `compared` equal to the item of the month before and `change` of the field of the table; a month with `low_coverage` sets `coverage_changed`; on `overlap` it exits 2 with `invalid-filter`
