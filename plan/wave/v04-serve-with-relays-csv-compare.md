Title: query --with relays gives each event its relays, and --format csv and --compare give a statistic as a file and against another period
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: #685, #700, v04-core-statistics-index

**Goal.** A researcher gets "event and relay" for a moderate set in one read per page, takes the rows of a statistic as a file that says where it came from, and reads a change with both values and its coverage.

**Context.** `docs/spec/api.md#res-events` (`with=relays`), `#res-stats` ("As a file, and against another period": the header, an array in a cell, the file name, `compare`). Today an event list has no relay, no document has a change, and only the relay list has a CSV.

**Design.** `with: [relays]` in the filter of the query core and `query --with relays`: one read on the `sightings` key for the events of the page, inside the estimate; the maximum `limit` is 100 with it; each item gains `relays` (`relay`, `method`, `first_seen_ms`). This issue measures that read at 1 and 128 clients and writes it into `docs/spec/api.md#read-paths`. `--format csv` on every `stats` command and on `relay list`: one row per item; the header is the field names, a nested field as its path with `.`; an array as its JSON text; cells made safe for spreadsheets (`docs/spec/security.md#output`). `--compare previous|year` on a question with periods: the core reads the second period of the same table and adds `compared`, `change` (of the headline field of the question) and `coverage_changed` to each item. Ordinary cases: an event with no sighting; provenance `off` (`relays` `null` with its word); a month with `low_coverage`; the running month (`change` `null`); the other value 0. Out of scope: HTTP and the file name (#v06-serve-csv-compare-with-relays); CSV of an event list.

**Acceptance**
- [ ] `events::with_relays_equals_sightings` (real engines): each item's `relays` equal `bb.sightings_of` of its id; `--limit 101` with `--with relays` is `invalid-filter`; `query --with relays` prints the column `relays`
- [ ] `stats::csv_equals_json`: for each v0.4 question the CSV has one row per item of the JSON page with the same values, its header is the field names, and a cell that starts with `=` comes out with a leading `'`
- [ ] `stats::compare_has_both_values` (real engines): `--compare previous` on `events` per month gives `compared` equal to the item of the month before and `change` equal to the test's own division; a month with `low_coverage` sets `coverage_changed`; the running month has `change` `null`
- [ ] `stats::compare_and_with_refusals`: `--compare` on `overlap` and on a question with no period, and `--with fields`, exit 2 with `invalid-filter` and their field in `errors[]`
