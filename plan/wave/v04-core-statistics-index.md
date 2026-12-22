Title: bigbrotr stats lists every statistics question with its meaning and its headline value, and stats summary gives the headline numbers over time
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: #700, v04-core-statistics-document-names

**Goal.** A reader finds every statistic of an installation, what it means and its value now, from one document, and reads again in June the number that was shown in March.

**Context.** `docs/spec/api.md#res-stats-index` (`bigbrotr.stats/1`: `question`, `theme`, `meaning`, `axis`, `periods`, `params`, `denominator`, `as_of`, `views`, `available`, `complete_to`, `now`; "The headline numbers over time": `bigbrotr.stats.summary/1`), `docs/spec/statistics.md#headline-log` (the list of the headlines, the one home of "which field is the headline of which question"; its issue in the plan of the statistics builds the table and `bb.headline_log`), `docs/spec/web.md#stats-index` (the tokens of `theme`). Today the statistics have no list: the pages, `openapi.json`, the page "How it is counted" and `bb.help` would each write their own.

**Design.** One list in `core` declares each statistics question once: `question`, `theme`, `meaning`, `axis`, `periods`, `params` with defaults, `denominator`, `as_of` kind, `views` and its headline name. `Query::stats_index` fills `available`, `complete_to` and the `missing` words from the sources of the documents, and `now` (`start`, `field`, `value`, `unit`, `change`, `coverage_changed`, `series` of at most 13 ended periods, `low_coverage`) from one read of `bb.headline_log` for all questions. `Query::stats_summary` pages the log: `name`, `start`, `value` at the cut, `first {value, as_of}`, `coverage`. `bigbrotr stats` with no question and `bigbrotr stats summary` print the two documents; #700 takes each `meaning` from the list. Ordinary cases: a question that the installation cannot answer (`available` false with its word); a question with no headline (`now` `null`); a day with no row in the log; `--as-of` on the summary. Out of scope: HTTP (#v06-serve-index-stats-index-resolve); the pages.

**Acceptance**
- [ ] `stats_index_is_the_list`: `bigbrotr stats --json` has one item per `stats` command, each with the `meaning` that the document of the question carries and a `theme` of the closed list; with the census off the questions that need it have `available` false and their word
- [ ] `stats_index::now_is_one_read` (real engines): `now` of each question equals the row of `bb.headline_log` for its headline, `change` equals the test's own division of two ended periods, and the index runs one statement on ClickHouse
- [ ] `stats::summary_keeps_what_was_shown` (real engines): after a rebuild that changes a past month, `stats summary` gives the new `value` and the unchanged `first`; `--as-of` an earlier day gives the value of that day
- [ ] `doc::stats_index_golden`: the golden documents of `stats` and `stats.summary` validate, and `text_renders_from_document` passes for both commands
