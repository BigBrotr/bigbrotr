Title: bb.presence proves no absence of an id that a covering NIP-77 session counted unserved
Type: Task
Labels: critical
Milestone: v0.2
Lane: store-schema

**Goal.** `bb.presence` and `bb.presence_of` answer `unknown` with `not_provable`, never `absent`, for an id that the `neg` session covering its time counted unserved (`docs/spec/data.md#presence`).

**Context.** By the owner's decision of 2026-12-15 (`docs/spec/collect.md#nip77`, "Unserved ids"; `DECISIONS.md`), a `neg` session ends `ok` and covers its window with unserved ids, unless they are above 1% of its need ids and at least 10: announced by the relay, never served, with no sighting, counted in `missing`, the first 100 in `unserved`. On `dev`, `bb.presence` (`migrations/clickhouse/0006_reader.sql`, the CTE `sess`) makes such a session prove absence: when the body of an unserved id comes later from another relay, the announcer reads `absent`. The relay said it holds the id, so that is a false absence. #collect-neg-unserved writes such sessions.

**Design.** In the CTE `sess`, a flag `unserved_e`: `method = 'neg'` and (`has(unserved, <the id>)` or `missing > length(unserved)`). `proves` is false when it is set; with `asked`, it counts in `unprovable` and names its session as the proof of `not_provable`. The `COMMENT`s of `missing` and `unserved` in `bb.session` take the words of `docs/spec/data.md#sessions`. Out of scope: the lookup code (#628), the samples.

**Acceptance**
- [ ] `schema::presence_unserved_not_absent`: an `ok` `neg` session whose `unserved` holds E, covering `created_at(E)`, and a sighting of E on another relay only: E on the session's relay is `unknown`, `not_provable`, with that session as its proof; an id of the window not in `unserved` is `absent`
- [ ] `schema::presence_unserved_above_100`: hostile: `missing` 150 with 100 ids in `unserved`: every id of that window is `not_provable` on that relay; `missing` 100 with 100 ids: only those 100 are
- [ ] `schema::presence_unserved_later_session`: race: a later `ok` `neg` session of the same window where E is not unserved: before its `ended` E is `not_provable`, after it `absent` with that `ended`. Restricted: these cases and `schema::presence_view_cases` run as the SQL user `reader`, with its grants and profile
