Title: scrub checks each full row and each lean row through core, so a record with lean kinds is scrubbed in full
Type: Task
Labels: critical
Milestone: v0.1
Lane: store-ops
Depends on: core-verify-stored

**Goal.** `scrub` checks every `full` row with `verify::stored` and every `lean` row with `verify::signature` on its stored id, so a record with `lean` kinds is scrubbed in full.

**Context.** This issue takes over #1141 (leftover of #509), which stopped: lane `store-ops` has no Schnorr check. `docs/spec/cli.md#short-commands`: a `lean` row gets the signature check on the stored id only; a `meta` row has no signature and is skipped. `crates/store/src/ops/scrub.rs` reads `WHERE level = 'full'` and passes the canonical JSON of each row through `admit` (`check`). The writer stores a `lean` row with its `sig` and tags and an empty content (`crates/store/src/writer.rs`). At v0.1 every kind of the product is `full` (the level keys start at v0.3, `docs/spec/config.md#collect`), so the test writes `lean` rows with a `KindPolicy` of its own. The two core functions: #core-verify-stored. The progress bar (#1146) takes its total from the `full` rows (`total`).

**Design.** One read of `events FINAL` at the levels `full` and `lean`, in key order, with `level`. `verify::stored` on the fields of a `full` row; `verify::signature` on the `id`, `pubkey` and `sig` of a `lean` row, which can only be `bad_sig`. `checked` counts both levels, `--sample N` draws from both, and the total of the progress bar is the rows of both. `scrub.rs` builds no `Received` and no `KindPolicy`. `bigbrotr.scrub/1` keeps its keys. Out of scope: `meta` rows; the committed schema (#1145).

**Acceptance**
- [ ] `scrub::checks_lean_rows`: a record with `full` and `lean` rows written by the chain, one flipped byte in the `sig` of a `lean` row; `bigbrotr scrub --json` counts every `full` and `lean` row in `checked`, gives `bad_sig` 1 and `bad_id` 0 and exit 3, and the Schnorr check of the `nostr` crate on the stored ids names the same one id
- [ ] `scrub::meta_rows_are_skipped`: with `meta` rows in the record, `checked` is the count of `full` and `lean` rows of `events FINAL`, read by SQL in the test, also with `--sample` above that count
- [ ] `scrub::finds_flipped_byte` and `scrub::reads_every_row` pass with no change, and `rg -c 'admit|Received|KindPolicy' crates/store/src/ops/scrub.rs` prints nothing
- [ ] On a record with `lean` rows, the last count of the progress bar equals `checked`
