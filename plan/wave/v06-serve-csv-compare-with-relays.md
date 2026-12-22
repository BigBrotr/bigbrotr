Title: A statistic comes as CSV and against another period, and an event list comes with its relays
Type: Feature
Labels: critical
Milestone: v0.6
Lane: core, serve, app
Depends on: #787, #700, #685

**Goal.** A researcher takes the rows of a statistic as a file that says where it came from, reads a change with both values and its coverage, and gets "event and relay" for a moderate set in one read per page.

**Context.** `docs/spec/api.md#res-stats` ("As a file, and against another period"), `#res-events` (`with=relays`), `#res-relays` (`format=csv`). Today only the relay list has `format=csv`, no document has a change, and an event list has no relay, so a feed that shows "seen on" makes one request per event.

**Design.** `format=csv` on every statistics route and the relay list, and `--format csv` on their commands: one row per item, the header from the field names, nested objects flattened with `_`, cells made safe for spreadsheets (`docs/spec/security.md#output`); the file name `bigbrotr-<name>-<question>-<filter>-as-of-<as_of>.csv` in `content-disposition`. `compare=previous|year` on a question with periods: the core reads the second period of the same table and adds `compared`, `change` and `coverage_changed` to each item; `null` change when a period is not closed or the other value is 0; `400 invalid-filter` on a question with no period. `with=relays` on the event list and `query --with relays`: one read on the `sightings` key for the events of the page, inside the estimate; the maximum `limit` is 100 with it; each item gains `relays` (`relay`, `method`, `first_seen_ms`). This issue measures that read at 1 and 128 clients and writes it into `docs/spec/api.md#read-paths`. Ordinary cases: a month with `low_coverage`; the running month (no change); an event with no sighting; provenance `off` (`relays` `null` with its word). Out of scope: CSV of an event list.

**Acceptance**
- [ ] `stats::csv_equals_json`: for each v0.4 question the CSV has one row per item of the JSON page with the same values, and its file name holds the source name and `as_of`; a cell that starts with `=` comes out with a leading `'`
- [ ] `stats::compare_has_both_values` (real engines): `compare=previous` on `events` per month gives `compared` equal to the item of the month before and `change` equal to the test's own division; a month with `low_coverage` sets `coverage_changed`; the running month has `change` `null`
- [ ] `events::with_relays_equals_sightings`: each item's `relays` equal `bb.sightings_of` of its id; `limit=101` with `with=relays` is `invalid-filter`; `query --with relays` prints the column `relays`
- [ ] `compare` on `overlap` and `with=fields` are `400 invalid-filter` with their field in `errors[]`
