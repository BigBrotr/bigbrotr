Title: The guide says how each number is counted, what one installation cannot know, and how to cite; the recipes run on both engines
Type: Feature
Labels: critical
Milestone: v0.4
Lane: data
Locks: docs
Depends on: #708, #700, #712, v04-io-manifest-dataset, v03-store-schema-view-names, v04-core-statistics-document-names

**Goal.** A researcher finds, in one place each, the definition of every statistic, the limits of what one installation observes, the words to cite a number or a folder, and SQL that runs on the instance and on an export.

**Context.** `docs/spec/api.md#sql-recipes`, `#sql-views` ("A view has the names and the types of the documents"), `#mcp` (the three facts), `#cut` (`cite`), `docs/spec/data.md#export` (`README.md`, `cite`), `docs/spec/README.md#claims`. Today the limits are spread over six files of the specification; recipes 8, 12 and 13 use functions that only ClickHouse has (`uniqExact`, `toUInt16(toDate(…))`), so the promise "a query on the instance runs on the export" holds for the reference analyses only; no recipe joins events with their sightings. The SQL reference: #708.

**Design.** Four pages of `docs/guide/`, each generated where a source exists. "How it is counted": one block per statistics question, from the `meaning` of its document and its section of `docs/spec/statistics.md`, with its denominator and the cases left out. "What one installation cannot know": one point of view; a count is what was asked for; `created_at` is the author's claim and `first_seen` this host's clock; levels; the relay map; imports; restricted kinds; marks. "How to cite": the `cite` line of a document and of a folder, with one example each. The SQL page groups the recipes by family (lookup, statistics, scan), writes each recipe that reads only exported views in the dialect that both engines read (`count(DISTINCT …)`, `insert_day <= DATE '2026-12-01'`), marks the others "ClickHouse only", and gains three: the events of a month with their relays (the join on `(created_at, id)`), the rows that entered after an insert day, a uniform sample by id prefix. The MCP page says the three facts of `api.md#mcp`. Out of scope: the HTTP pages.

**Acceptance**
- [ ] `recipes::run_on_both_engines`: every recipe not marked "ClickHouse only" gives equal rows as `reader` and in DuckDB over the export of the same fixture; the three new recipes are among them
- [ ] `docs/guide/check` exits 0, and every statistics question of `bigbrotr stats` has one block on "How it is counted" whose first sentence is the `meaning` of its document
- [ ] The pages "What one installation cannot know" and "How to cite" exist, each `cite` example is the output of a command of the docs job, and the MCP page holds the three facts
