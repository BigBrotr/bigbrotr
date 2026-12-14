Title: The alias test decides a pair with no event to compare by the document rule, and makes step 1 in the parent path of the URL
Type: Task
Labels: critical
Milestone: v0.5
Lane: census
Depends on: #1098, replay-paths-below-and-default

Replaces: #750

**Goal.** The alias test says alias for a URL with no event to compare when the documents and the random path agree, and step 1 runs below the parent path of the URL.

**Context.** `docs/spec/census.md`: `#alias-test`, `#document-rule`, `#alias-no-event`, `#alias-row`, `#alias-retest`. `docs/spec/data.md#postgresql`: `endpoint` with `parent` and the three `random_*` columns (row functions: #557). The `DECISIONS.md` row "the document rule" (study #1099). #1098 builds the test. Replay: `docs/spec/code.md#replay-paths`.

**Design.** Step 1 opens `<parent>/bb-<16 random hex>`. After a valid answer it fetches the document of that path and writes `catch_all` and the `random_*` values to the `endpoint` row of that endpoint and parent path. The pure decision of `census::alias` gets these answers: a comparison with equal access answers and fewer than 10 events on a side says alias only when the three conditions of `#document-rule` hold; its row has `step = 'document'`. The endpoint test runs at the root and in each parent path that holds an `active` path relay or a path alias. Out of scope: the reference of the endpoint; AUTH with a key of the installation.

**Acceptance**
- [ ] `alias::document_rule` (recorded answers; source of truth: the table of `#alias-no-event`): `CLOSED` on the three URLs with one `doc_norm` is alias with `step = 'document'`, and so are the same 9 ids. Each of these alone gives inconclusive: another `doc_norm` on the URL, no document on the random path, another access answer there, an event there and none on the URL, 3 ids against 3 other ids, 50 events against 6. The pair test, and 10 or more events on both sides, never reach the rule
- [ ] `alias::document_rule_replay` (a default relay, `/inbox` with its own document, fewer than 10 events): `/x` and `/inbox/x` become aliases of the root, each with one mapping version and `alias_tests.step = 'document'`; `/inbox` is `active`, inconclusive
- [ ] `alias::parent_path` (replay: 404 at the root, a relay below `/relay`): `/relay/x` is an alias of `/relay`; `endpoint` holds the row of `/relay` with `catch_all` and the `random_*` values, and after the endpoint test at the root the row of `''` with `catch_all = false`; a second candidate `/relay/y` makes no step 1 connection and no GET
- [ ] `alias::retest_parent_path`: the endpoint test below `/relay` moves `alias_at` of `/relay/x`; when replay then answers 404 below `/relay`, `/relay/x` gets its own test and is validated again with its id
