Title: serve writes its config_run row at start, and /v1/config says for each running role whether it runs the newest row
Type: Feature
Milestone: v0.6
Lane: serve, app
Depends on: v03-app-config-running, #786, #788, #800

**Goal.** From v0.6 `status`, `config check` and `/v1/config` say that a change is applied only when serve also loaded it, because serve shows the whole file, and serve never judges by a file that it cannot see.

**Context.** Spec: `docs/spec/config.md#reload` (serve reads every key; a bind mount of one file keeps the file that serve started with after a rename, measured), `docs/spec/data.md#postgresql` (`config_run`: serve from v0.6), `docs/spec/api.md#res-status` (`/v1/status`: `config_hash` and `config_applied` `null`, the exception of `cli_equals_http`; `/v1/config`: per running role `applied` against the newest row), `docs/spec/web.md#config` and `#data-source`. serve starts from the binary in #786; the route `/v1/config` is #788; the page is #814.

**Design.** `crates/bigbrotr` hands the hash and the normalized values (`config::hash`, `config::normalized`) to `ServeCmd` beside the typed values of #786; serve puts its row through `Store::put_config_run` after the checks of its start, and never reads the file again. `/v1/config` reads the `config_run` rows at each request and gives per running role `applied`: `config::differs` with the newest row (by `at`) in place of the file. `/v1/status` comes from `Query::status` of the `query` crate (`docs/spec/code.md#workspace`; serve cannot call the binary crate), the one builder of the CLI too (#788), with the `Derived` of the file serve loaded (memory shares, collect limits) as its argument and no file on disk: `config_hash` and `config_applied` `null`. Hostile, race, restricted: a row whose `config` the build cannot read (`applied` by hash only); two rows with one `at` (the first role name wins); PostgreSQL down (`applied` `null` for each role, the loaded file still served).

**Acceptance**
- [ ] `serve::writes_config_run` (real engines): a start of serve writes its row with its file's hash and values (the test's own SQL); a start that its file refuses writes none
- [ ] `status::config_applied_with_serve` (real engines): with collect and serve running, after a changed `[collect] since` and a restart of collect alone, `bigbrotr status` gives `config_applied` false, and `config check` prints one change line and an `apply` line that names serve; after a restart of serve it is true
- [ ] the `status` pair of `conformance::cli_equals_http` (#800) passes: both keys `null` on HTTP, the rest equal
- [ ] `http::config_applied_per_role` (real engines): the test replaces the file by a rename while serve runs; after a restart of collect alone `GET /v1/config` gives `applied` true for collect and false for serve, each with its hash, and the loaded file of serve is the old one
