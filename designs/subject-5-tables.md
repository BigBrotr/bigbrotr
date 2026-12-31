# Subject 5, the tables

Part of `subject-5.md`. How rows count (`fill`, `counted`) stands there in 3.2.

M: month of the event. All have `day`, `fill`. "Set": not a count; written twice it is the same, and equal rows merge.

| Table | Columns and numbers | Note |
|---|---|---|
| `kind_day` | date, kind; events, bytes | bytes on disk of a kind go. Events stored per day of arrival are its sum by `day`, so `seen_day` goes |
| `relay_day`, `relay_kind_month` | relay, date / relay, M, kind; events | |
| `replication` | M, kind, relays; events +1 / -1 | "only on one relay" is its row 1 |
| `holder_month` | M, by (cover, host, network, country, software), key, place; events, notes | `cover` gives `needed` |
| `overlap` | M, a, b; shared; group | the 1,000 largest relays, pairs with 10 shared or more; groups made here once |
| `author_day` (set) | key, date; bit `did`, day of arrival | |
| `active_authors` | period, start; all, did | an author counts on the day of its first event of the period |
| `known_authors` | period, start; authors; ranking | after each ranking |
| `author_volume_month` | M, kind, step; authors, events; top 1, 10, 100, 1,000; the largest key | kinds only, no families |
| `author_cohort` | first M, flow, days; authors | by `did` |
| `author_kind`, `author_relay`, `author_counts` | author, ...; events, first, last | no month, so `from` uses month 0. `author_relay` and `author_counts` have no `day`; the daily fills of a month are folded into one, so an author has one row for each month of arrival and not for each day (one day of staging: 30 M rows, 450 MB) |
| `facet_month` | facet, M, kind, value; events, keys, known | one table in place of two. `keys` of a month is a range: largest day to sum of days |
| `cited_day` | kind of answer, event; keys, known | 1,000 a day and kind |
| `arrival` | what (delay, spread, first, lag), M, kind, relay, relays, step; events | one table in place of four; from the first live month |
| `gone_month`, `id_checks`, `obeyed_month` | M, relay, kind, cause / claim, outcome / outcome | counted from audit rows |
| `zap_month`, `zap_signer_month` | M, receiver, event, sender / signer; receipts, sum, middle step | no table of invoices |
| `current` (set), `deletion` (set) | newest version; request and what it names | `versions` goes. A key that asked to vanish is one row in `deletion` |
| `follow` (set) | author, followed; first and last day | newest list. `follow_month`: author, M; gained, lost |
| `write_relay_span` (set) | author, relay, from, to | the only list with ranges |
| `session_span` | relay, M, name of the kinds, session, day; from, to, holes | `AggregatingMergeTree`, filled by a view on `sessions`, no job |
| `coverage_month` | M; relays asked, read whole; the three largest that are not | N.22, once a night |
| `relay_state_day` | relay, date (from `relay_state_log`, `checks_trusted`, `sessions`); seconds up, down, not judged; middle times; refused, wrong signature, wrong id | one table in place of `relay_reach` and `relay_health_day` |
| `relay_census_day` | date, fact, value; relays known, answered | |
| `rank`, `rank_runs`, `rank_edges` | as today | the rows of a run count when the run is named |
| `headline_log` | question, date; number, or one word | what was shown on a day. Never counted again |


## Size at ten billion events

Linear from the old corpus of 167 M events (C; nobody has run it): `author_kind` 74 GB, `author_relay` 80 GB, `current` 87 GB, `deletion` 29 GB, `author_day` 12 GB. All other tables grow with days, kinds and relays: some GB together.
The first count of a whole past, at 4.35 µs of CPU for one copy (2,700 s for 621 M) and 4 to 10 copies for each event: 50 to 120 hours of CPU, spread over the weeks in which the history arrives.

## Hidden kinds

A table with a kind beside a key or an id gets the row policy of the visitors' engine user: `author_kind`, `current`, `deletion`, `cited_day`, `zap_month`. The test `policy_on_each_table` reads the columns, so a new table cannot be forgotten. `in_value` leaves out hidden kinds and kinds of one-time keys. The `Null` tables are readable by nobody.

## The views that readers use

One view `bb.<table>` for each table above, made from its `Count`. It shows only rows that count and has the column texts. Beside them: `bb.current_event(kind)` (one public view in place of three), `bb.follows`, `bb.relay_cover` (from `holder_month`), `bb.replication_summary`. The views of the record itself stand in `subject-6.md`.
