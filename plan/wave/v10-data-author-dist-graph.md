Title: author_dist gains the graph metrics: followers, follows, list age, mutual edges, and mutes and reports as distributions, each equal to a direct count
Type: Feature
Labels: critical
Milestone: v0.10
Lane: data
Depends on: #879, #880, v04-data-author-cohort-dist

**Goal.** The month-end run of `author_dist` also writes the facts of the follow graph that need no seeds, so the size of the graph, its degrees, its mutual edges and the age of its lists are rows, and mutes and reports are shown as distributions over keys.

**Context.** `docs/spec/statistics.md#author-dist` (the metrics `followers`, `follows`, `list_age`, `mutual`, `muted_by`, `reports_recd`, and the rule that the table holds counts of keys, never a key), `#follows`, `#mutes`, `#author-counts`, `#rank` (`rank_runs` has nodes, edges and aged lists only with seeds). Inputs: `follows`, `mutes` (#879), `current`, `author_counts` (#880).

**Design.** Four statement files in `crates/jobs/sql/`, run by the whole step of #v04-data-author-cohort-dist after its first statements: in-degrees in the order of the `follows` and `mutes` keys; out-degrees by a `GROUP BY` of the source; `mutual` by a `GROUP BY` of the two keys of an edge in byte order, which goes to disk above the limit of a job; `list_age` from the kind 3 winners of `current` at the cut, in whole years as the specification defines them; `reports_recd` from the sums of `author_counts` per key. The keys with no follower are the keys of an edge that are never a target: the row `followers` 0. Ordinary edges: an empty graph (no row), a key that follows itself (no edge in `follows`), a list of 50,000 follows, a pair that follows each other (2 edges under `mutual` 1). Out of scope: the view text, the documents, a graph page.

**Acceptance**
- [ ] `author_dist::graph_metrics_equal_direct`: a fixture graph of 8 keys with a mutual pair, a key with no follower, a key with no list, a list two years old and a list of one follow; every row of the six metrics equals a count by hand
- [ ] `author_dist::edges_add_up`: the sum of `mutual` over `b` equals the rows of `follows`, and the sum over `b` of `followers` equals the keys of an edge
- [ ] `author_dist::counts_not_keys`: no column of the table or of its view holds a key, and the rows of `muted_by` and `reports_recd` have only a bucket and a count
- [ ] `author_dist::v04_rows_stay`: after the run the rows of `events`, `kinds`, `lifetime`, `first_ins`, `gift_wrap_keys` and `seen_on_relays` are those of the run without the graph statements
