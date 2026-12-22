Title: One time grammar for the filter and the flags, month on the event list, sort by field name, and a walk by arrival from an instant
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: #685

**Goal.** A reader asks "kind 1 of May" and "everything that arrived since yesterday" with a date, on the CLI and in a filter, and a batch of ids says which ids are not stored.

**Context.** `docs/spec/api.md#time-values` (the six forms, `until` includes its end), `#query-encoding` (the parameters `coordinates`, `month`, `sort`, `arrived_since`, `arrived_until`), `#pagination` (`sort` is a field name; `not_found`; a `limit` above the maximum is `400`), `#arrival` ("Where the walk starts"; the open point on `batch`). Today `crates/query/src/filter.rs` reads `addresses` and `order` and takes `since` and `until` as integers; `crates/bigbrotr/src/date.rs` parses the time flags in its own forms; the walk by arrival starts at the first epoch (`crates/query/src/walk.rs`, #685).

**Design.** `core::time::parse(text, End)` reads the six forms; the filter and every time flag of the read commands call it, and `date.rs` keeps no parser of its own. The filter keys become `coordinates` and `sort` (`created_at`, `arrived_ms`), with `month`, `arrived_since`, `arrived_until`; an earlier key is `400 invalid-filter` like any unknown key. `arrived_since` maps an instant to its epoch through `batch`; `now` gives an empty page and a cursor. This issue writes into `docs/spec/data.md#postgresql` how long `batch` keeps a row. A page of a filter with `ids` or `coordinates` has `not_found`. `bigbrotr query` takes the flags of the parameters, or one JSON filter, never both. Ordinary cases: a month of 28 days; `arrived_since` before the first epoch; an instant in milliseconds (refused with the hint). Out of scope: HTTP (#787); `with=relays`.

**Acceptance**
- [ ] `time_values_one_grammar`: each form, as a flag of `query`, `stats` and `relay show --checks` and in a JSON filter, gives the same instant; `until=2026-11-30` includes the last second of that day and not the next
- [ ] `filter::keys_of_the_vocabulary`: `coordinates`, `sort` and `month` are read and are in the canonical JSON of the filter; `addresses` and `order` are refused with their field in `errors[]`; `month=2026-11` gives the page of `since=2026-11-01&until=2026-11-30`
- [ ] `arrival_starts_at_an_instant` (real engines): with epochs before and after an instant, `arrived_since` gives every id of the later epochs once and none of the earlier; `now` gives no item and a cursor that brings the next epoch
- [ ] `page::not_found_and_limit`: a batch of ids with two unknown ids lists the two in `not_found`; a `limit` of 501 is `invalid-filter`
- [ ] `read::query_flags_equal_filter`: `query --kinds 1 --month 2026-11 --relay <url>` and the same filter as JSON print the same document; both forms together exit 2
