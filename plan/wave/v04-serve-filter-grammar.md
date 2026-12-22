Title: One time grammar for the filter and the flags, month on the event list, sort by field name, and not_found on a batch of ids
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: #685

**Goal.** A reader asks "kind 1 of May" with a date, on the CLI and in a filter, and a batch of ids says which ids are not stored.

**Context.** `docs/spec/api.md#time-values` (the forms; both ends included; the two axes), `#query-encoding` (the parameters; the body of the POST), `#pagination` (`sort` is a field name; `not_found`; a `limit` above the maximum), `#names` (the row of the filter keys). Today `crates/query/src/filter.rs` reads `addresses` and `order` and takes `since` and `until` as integers; `crates/bigbrotr/src/date.rs` parses the time flags in its own forms. The texts of the `query` flags are in `docs/spec/cli.md#author-coverage-query`, which the plan of the operator surface writes.

**Design.** `core::time::parse(text, End)` reads the forms; the filter and the time flags of the read commands call it, and `date.rs` keeps the forms of the other commands (`init --since`, `--window`, `--before`). The filter keys become `coordinates` and `sort` (`created_at`, `arrived_ms`); `month` is read at the edge into `since` and `until`; an earlier key is `400 invalid-filter` like any unknown key. A page of a filter with `ids` or `coordinates` has `not_found`. `bigbrotr query` takes the flags or one JSON filter: a flag that is a filter key is refused beside a JSON filter; `--sort`, `--limit`, `--cursor`, `--all` and `--count` go with both. Ordinary cases: a month of 28 days; an instant in milliseconds (refused with the hint); an instant with a fraction on `created_at` (refused); `since` after `until`. Out of scope: the walk by arrival and the window of a walk (#v04-serve-walk-window-arrival); HTTP (#787); `with=relays`.

**Acceptance**
- [ ] `time_values_one_grammar`: each form, as a flag of `query` and `relay show --checks` and in a JSON filter, gives the same instant; `until=2026-11-30` includes the last second of that day, and on the checks its last millisecond; `stats` takes the day and the month and refuses each other form (exit 2)
- [ ] `filter::keys_of_the_vocabulary`: `coordinates` and `sort` are in the canonical JSON; `addresses` and `order` are refused with their field in `errors[]`; `month=2026-11` gives the canonical JSON and the page of `since=2026-11-01&until=2026-11-30`, and is refused beside `since`
- [ ] `page::not_found_and_limit`: a batch of ids with two unknown ids lists the two in `not_found`; a `limit` of 501 is `invalid-filter`
- [ ] `read::query_flags_equal_filter`: `query --kinds 1 --month 2026-11 --relay <url>` and the same filter as JSON print the same document; `--kinds` beside a JSON filter exits 2; `--limit` and `--cursor` go with both
