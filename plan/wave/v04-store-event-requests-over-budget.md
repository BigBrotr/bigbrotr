Title: The event document names the request behind a mark, and a part that the budget cut says over_budget
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, store
Depends on: v03-core-document-names, #693

**Goal.** A reader of a marked event sees which request marked it and when, and a reader of a part that the budget cut sees that it was cut, not that it is unknown.

**Context.** `docs/spec/api.md#res-event` (`deletion_request`, `vanish_request`: `{"id", "created_at"}` of the newest valid request of the author, `null` when there is none), `#conventions` ("Missing words": `over_budget`), `#budget`. #693 fills `marks` and `references` at v0.4 (`references` is `null` when the budget is 1 row, with no word that says why). `EventDoc` is built in `crates/store/src/lookup/event.rs`; its type and `MissingWord`, which has five words, are in `crates/core/src/doc/`. The rules of a valid request: `docs/spec/data.md#current-state`.

**Design.** `event/1` gains `deletion_request` and `vanish_request`, both `required` and nullable, with the golden file, `event-1.json` and the example of `api.md#res-event`. The lookup fills them with the request that sets the mark: one read of `tags` for the id (`#e` or `#a` with kind 5), the kind 62 of the author for a vanish; when several are valid, the newest by `created_at`, then the lowest id. `MissingWord::OverBudget` (`over_budget`) joins the enum and every schema that has `missing`. The lookup sets it for each part that it left `null` because the budget of the read ended (`references` of the event; `months` of the author when its read is built). Ordinary cases: a deletion by another author (no mark, no request); a request stored at `meta` (its targets are not kept: `not_measured`); two valid requests. Out of scope: the marks themselves (#693); the lists, which have the marks only.

**Acceptance**
- [ ] `lookup::marked_event_names_its_request` (real engines): on a fixture with a kind 5 of the author, a kind 5 of another author and a kind 62 with `ALL_RELAYS`, the event document has the id and the `created_at` of the author's request in `deletion_request`, `null` for the event that only the other author named, and the kind 62 in `vanish_request`; with two valid requests it names the newest
- [ ] `lookup::over_budget_names_the_part` (real engines): with a budget of 1 row `references` is `null` and `missing.references` is `over_budget`; with the default budget `references` equals the test's own count over `tags` and `missing` has no such key
- [ ] `doc::event_requests_in_schema`: the golden event reads and writes back unchanged with the two keys, a document without them fails `event-1.json`, and `over_budget` is a value of `missing` in every committed schema that has the field
