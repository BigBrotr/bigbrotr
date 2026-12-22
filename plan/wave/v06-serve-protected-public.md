Title: In public mode the API serves no protected event to an anonymous reader, and SQL and export carry the mark protected
Type: Feature
Labels: critical
Milestone: v0.6
Lane: serve, store-schema, core, store, data-io
Depends on: #791, #787

**Goal.** An event that its author marked with the tag `["-"]` (NIP-70) is not handed to anyone by a public installation, and every other reader sees that it is protected.

**Context.** `docs/spec/api.md#archive-relay` ("Protected events (NIP-70)": the rule for the relay and for HTTP), `docs/spec/data.md#export` (the mark `protected`), `DECISIONS.md` (the row of the protected event). The read-time rule of deleted, vanished and expired events is in `docs/spec/api.md#res-event`; #791 builds the access modes. Found by the review of the network side (2026-12-22, P10).

**Design.** `marks.protected` is true when the stored tags hold a tag whose only element is `-`; it is computed at read time from the row, with no new table. The event document, the event lists and `bb.event` carry it (`bb.event` gains the column `protected`; the view is changed in place in `migrations/clickhouse/0001_record.sql`, `docs/spec/data.md#fold`). For an anonymous request in `public` mode an event with the mark has `content`, `tags` and `sig` `null`, as a deleted one has. An event stored `meta` has no tags: its mark is `null`, and it is served to nobody in full anyway. Export writes the column, and `export --public` writes a protected event at `meta`, as a marked one (`docs/spec/data.md#export`); statistics count the event as any other. `docs/spec/api.md#res-event` and `docs/spec/data.md` get the mark and the view column (a `Spec change:` line). Hostile, race and restricted cases: a tag `["-", "x"]` or `["--"]` is no mark; a token of the tokens file reads the event whole in both modes. Out of scope: the relay interface (v0.9).

**Acceptance**
- [ ] `access::protected_hidden_from_anonymous`: in `public` mode `GET /v1/events/{id}` of an event with `["-"]` gives `marks.protected` true and `content`, `tags`, `sig` `null` with no token, and the whole event with a token; in `private` mode the whole event
- [ ] `lookup::protected_mark`: the mark is true for `["-"]`, false for `["-", "x"]` and for no such tag, `null` for a `meta` row; an event list carries the same mark
- [ ] `schema::tables_match_data_md` passes with `bb.event.protected`, and an export of the fixture holds the column with the same values
