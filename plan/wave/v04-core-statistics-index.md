Title: bigbrotr stats lists every statistics question with its meaning and its headline value, and stats summary gives the headline numbers over time
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: v04-serve-kinds-and-author-volume

**Goal.** A reader finds every statistic of an installation, what it means and its value now, from one document, and reads again in June the number that was shown in March.

**Context.** `docs/spec/api.md#res-stats-index` (`bigbrotr.stats/1`; the table "Which number stands for a question"), `#res-stats-summary` (`bigbrotr.stats.summary/1`: `first`, `last`, `compared`, `change`, `changes`), `docs/spec/statistics.md#headline-log` (a row is written for the last ended period and the one before it, and never again), `docs/spec/web.md#stats-index` (the tokens of `theme`). The view `bb.headline_log`: #2358; the job that fills it: #2359. Today the statistics have no list: the pages, `openapi.json`, the page "How it is counted" and `bb.help` would each write their own.

**Design.** One list in `core` declares each question once: `question`, `theme`, `meaning` (the texts that #700 wrote move here), `axis`, `periods`, `params` with defaults, `denominator`, the kind of `as_of`, `views`, and the headline, its field and its item from the table. `Query::stats_summary` pages the log; `Query::stats_index` fills `available`, `complete_to` and the `missing` words, and `now` from the newest item of the same read. `bigbrotr stats` with no question and `bigbrotr stats summary` print the two documents. Ordinary cases: a question that the installation cannot answer; a question with no headline (`now` `null`); an empty log; a period with one row (`first` equals `last`); a headline of all time (`start` `null`); a day with no row; `--as-of` before the first row (`cut-not-kept`). Out of scope: HTTP (#787); the pages.

**Acceptance**
- [ ] `stats_index_is_the_list`: `bigbrotr stats --json` has one item per question of `stats`, each with the `meaning` of its document and a `theme` of the closed list; with the census off the questions that need it have `available` false and their word
- [ ] `stats_index::now_is_the_newest_item` (real engines): `now` of each question with a headline equals the newest row of `bb.headline_log`, and the item of `links.now` holds the same value in `field`; the index reads the log once
- [ ] `stats::summary_keeps_what_was_shown` (real engines): a period with rows at two cuts has both in `first` and `last`; after an import changes that month and no row is written, both stay and the question itself gives the new number; `--as-of` between the two cuts gives the first as `last`
- [ ] `stats::summary_changes`: a period that moved by 1% within 7 days is in `changes` as `revised`, one by 0.9% is not; a last month covered 6 points less than the one before is `coverage_fell`
