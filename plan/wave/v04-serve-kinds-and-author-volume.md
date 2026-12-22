Title: bigbrotr kinds prints the kind registry, and the statistics count events and authors by kind, NIP and family
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, serve, app
Depends on: #702, #2358

**Goal.** A reader who meets a kind number finds its name, its NIP, its family and whether this installation keeps it, and how many events and how many authors it has.

**Context.** `docs/spec/api.md#res-kinds` (`bigbrotr.kinds/1`), `#res-stats` ("The key of an item", `author-volume`, "One item, one month and kind"), `docs/spec/statistics.md#author-volume-month`, `#summary-views`. The registry in the code: `core::kinds` (#2354). The views `bb.kind_day` (with `name`, `nip`, `family`), `bb.author_volume_month` and `bb.replication_summary`: #2358. The commands of the questions: #702. Today an item of `replication` is one bucket (`crates/core/src/doc/stats/`), so its headline has no field.

**Design.** `Query::kinds` gives the registry with the level and the class of each kind from the running configuration, no engine; `bigbrotr kinds [--kinds] [--family]` prints it. `stats events` takes `by` (`kind`, `nip`, `family`, `all`), `family` and `sort` (`start`, `events`). The question `author-volume` (`bigbrotr.stats.author_volume/1`, `stats author-volume`) reads `bb.author_volume_month` in the scope of `by`. An item of `replication` becomes one month and kind with `one_relay_share`, `relays_p50` and the other headline fields, and its histogram in `buckets`; the type of `delay` takes the same form, which #746 fills. The rows leave `docs/spec/api.md#names`. Ordinary cases: a kind with no line in the registry; a kind at `skip`; a range whose levels differ; a month with no author; `family` with `by=nip` (refused); `sort=events` over two periods (refused); an `as_of` for `author-volume` (`cut-not-kept`). Out of scope: HTTP (#787); the relays of a kind (the SQL view `bb.relay_kind_month`).

**Acceptance**
- [ ] `kinds::document_equals_registry`: `bigbrotr kinds --json` has one item per line of the registry, a range split where its level changes; `--kinds 1,65000` gives two items, the second with `name` `null` and the family `other`
- [ ] `kinds::level_is_the_running_one`: with `encrypted = "lean"` and kind 7 at `skip`, `bigbrotr kinds --kinds 7,1059` says `skip` and `lean`
- [ ] `stats::events_by_key` (real engines): for each `by`, `stats events` equals the test's own `GROUP BY` on the events of the fixture; `--by all` equals the sum of `--by family`
- [ ] `stats::author_volume_counts_once` (real engines): an author with events of two kinds of one family is one author in `--by family` and one in each kind; the shares and the `buckets` equal a direct query
- [ ] `stats::replication_item_is_a_month_and_kind`: `buckets` add up to `events`, `one_relay_share` equals the first bucket over `events`, and `--limit 1` gives one whole histogram
