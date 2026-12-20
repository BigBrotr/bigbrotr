Title: keep is a key of the configuration, checked by config check, written by init, and announced in status
Type: Feature
Milestone: v0.4
Lane: app
Depends on: v04-io-keep-rounds, v04-core-docs-keep, #625

**Goal.** `[collect] keep` takes `"off"`, a duration or a size, `config check` prints what it keeps and refuses what it must, `init` writes its line, and maintain puts the announced removal into `maintain.keep` of its status row, so that the user sees each removal a day before it happens.

**Context.** `docs/spec/config.md#keep`: the values, the exit 2 for a duration below 3 months, the warnings, the lines of `config check` (the first kept month, the next removal date, the limit of the entity tables, for a size the free space against the history guard), the commented `keep` line of `init` when the disk reaches the history guard in under 3 months. `docs/spec/api.md#res-status` (`maintain.keep`: `{"month", "at_ms", "keep"}` or `null`; the line "keep removes 2025-06 in 23 h (keep = 18 months)") and `docs/spec/cli.md#status`. Today `COLLECT_LATER` holds `("keep", "v0.4")` (`crates/bigbrotr/src/config/mod.rs`). The parsed value and `plan`: `jobs::io::keep` (#v04-io-keep-rounds); the announcement is the `queued` job row `keep` (`docs/spec/data.md#postgresql`). The type of the field: #v04-core-docs-keep. The status row of maintain: #625.

**Design.** The key leaves `COLLECT_LATER`; the parse gives `jobs::io::keep::Keep`. `config check` calls `plan` for its lines; `init` writes the commented line by its rule. maintain reads the `queued` row `keep` at each tick into `maintain.keep`; `status` prints it on the maintain line. Out of scope: the round itself, who calls it (#v04-app-maintain-jobs).

**Acceptance**
- [ ] `config::keep_values`: `"off"`, `"18 months"` and `"390GB"` parse; `"2 months"` exits 2 naming the 3-month floor; a size below the 3 newest months warns; each message as `docs/spec/config.md#keep` gives it
- [ ] `config_check::keep_lines`: on a fixture of 6 months with `keep = "4 months"`, `config check` prints the first kept month and the next removal date equal to `plan`, and the limit of the entity tables
- [ ] `init::keep_line`: a disk that reaches the history guard in under 3 months gets the commented `keep` line; a larger one gets none
- [ ] `status::keep_announcement`: a `queued` row `keep` gives `maintain.keep` in `status --json`, valid against `status-1.json`, and the line of `docs/spec/api.md#res-status`; with no row `keep` is `null` and the line is absent
