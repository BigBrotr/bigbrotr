Title: bigbrotr.status/1 takes the words of the vocabulary: *_share, received_per_s, *_guard_bytes, access_mode
Type: Task
Labels: critical
Milestone: v0.3
Lane: core, app, store, store-ops, collect
Depends on: v03-app-status-first-screen

**Goal.** The status document and its texts use one word for one thing, the word that every other surface uses.

**Context.** `docs/spec/api.md#res-status` (the sentence on the words of the vocabulary; the example under the line `Built today:`), `docs/spec/cli.md#output` (a part of a counted whole is `*_share`), `#status` ("Parts": `status collect`). The vocabulary of 2026-12-22, decisions 5 and 8 and its section 2: `dedupe_hit_ratio`, `repeated_bodies_ratio`, `credit_ratio` and `merge_pool_ratio` are shares; `copies_per_s` and the texts `copies/s`, `cps` and "copies resolved in RAM" say "copy" where every other surface says "received"; `collection_stop_bytes`, `history_stop_bytes` and `days_to_history_stop` name a guard as a stop; `roles.serve.access` is `access_mode` in `meta`. The types are in `core::doc`; the values come from the `governor` row (`crates/store/`), `crates/bigbrotr/src/collect/` and `status::build`; `ops/doctor.rs` and `doctor-1.json` hold the disk fields.

**Design.** The fields become `dedupe_hit_share`, `repeated_bodies_share`, `credit_share`, `merge_pool_share`, `received_per_s`, `collection_guard_bytes`, `history_guard_bytes`, `days_to_history_guard` and `access_mode`, in the type, the golden example of `api.md#res-status`, the examples of `cli.md#status` and of `doctor --json`, the sentences of `flow.md` and `api.md` that name a field, the committed schema and every reader (`status::build`, the renderers, the alert rules that read them, `doctor/1` where it has the same disk fields). The texts say `events received/s` and `answered by the dedupe map 99.6 %`. Version 1 of the document is edited in place (`docs/spec/README.md#no-trail`); no old key stays. The metric names keep the unit suffix `_ratio` of `docs/spec/code.md#metrics`: a metric follows the Prometheus practice. Out of scope: the other documents and the alert `SeenOnNoOtherHigh`, which have their own issues.

**Acceptance**
- [ ] `core::doc`: the golden example of `api.md#res-status` reads and writes with the nine names, and the schema of `bigbrotr.status/1` has no key that ends with `_ratio` or holds `_stop_`
- [ ] `status::document_from_rows` passes with the new names from the rows of PostgreSQL
- [ ] `render::status_texts_say_received`: no text of `status` and of `status collect` holds `copies`, `cps` or `in RAM`
- [ ] `texts::no_old_status_field`: no string of `crates/*/src` and `docs/spec` holds `copies_per_s`, `collection_stop_bytes`, `history_stop_bytes` or `days_to_history_stop`
