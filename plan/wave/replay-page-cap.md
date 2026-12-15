Title: The replay server plays a relay that ends each answer to a broad REQ filter at N events, as strfry ends it at 500
Type: Task
Milestone: v0.2
Lane: measure

**Goal.** `Hostile::PageCap { events }` of `crates/replay` cuts each answer to a `REQ` filter without `ids` at its newest `events` events, with or without `limit`, as `docs/spec/code.md#replay` (row `PageCap`) says.

**Context.** `docs/spec/collect.md#recovery-windows`: a live recovery is one `REQ` with no `limit`, and real relays end its answer at 100 to 1,000 events (`DECISIONS.md`, the live gap row, measured on 68 relays). The replay relay takes `f.limit.unwrap_or(usize::MAX)` matching events (`crates/replay/src/lib.rs`, the `REQ` answer), so no replay relay cuts an answer with no `limit`, and no gate test can show a recovery that loses the start of its gap. #collect-recovery-history needs it.

**Design.** One new variant of `Hostile`. A filter without `ids` takes at most `min(limit, events)` matching events, newest first (the stored order, `newest_first`); a filter with `ids`, `COUNT`, the NIP-77 set and the live events are not cut. Each filter of one `REQ` is cut on its own, and the answer is their union, each event once, as today. A hostile relay keeps its class (`Config::classes`), so a `nip77` relay can cut too. Out of scope: a cut by bytes.

**Acceptance**
- [ ] `page_cap_cuts_broad_answers`: a relay with `PageCap { events: 500 }` and 2,000 stored events: a `REQ` with no `limit` gets the newest 500, then `EOSE`; `limit` 5,000 gets 500; `limit` 100 gets 100; the source of truth is the corpus sorted by `created_at` descending and id ascending, not the relay's own list
- [ ] `page_cap_leaves_ids_count_and_set`: on the same relay a filter with 600 `ids` gets all 600; `COUNT` gives 2,000; a `nip77` relay with the cap reconciles its full set of 2,000 ids by `NEG-OPEN`
- [ ] `page_cap_hostile_edges`: `events` 0 gives an immediate `EOSE` to a broad filter; one `REQ` with two overlapping broad filters gets each cut at N and every event once; two subscriptions on one connection are cut each on its own
