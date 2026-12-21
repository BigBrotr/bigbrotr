Title: serve writes its config_run row at start, and /v1/config says for each running role whether it runs the file
Type: Feature
Milestone: v0.6
Lane: serve, app
Depends on: v03-app-config-running, #786, #788

**Goal.** From v0.6 `status`, `config check` and `/v1/config` say that the file is applied only when serve also loaded it, because serve shows the whole file.

**Context.** Spec: `docs/spec/config.md#reload` (serve shows the file as it loaded it, so it reads every key), `docs/spec/data.md#postgresql` (`config_run`: serve from v0.6), `docs/spec/api.md#res-status` (`/v1/config`: for each running role its hash and `applied`), `docs/spec/web.md#config` and `#data-source` (the mark "restart needed", the header). `config::restarts` names serve for every key since #v03-app-config-running, and no issue writes the row of serve. serve starts from the binary in #786; the route `/v1/config` is #788; the page is #814.

**Design.** `crates/bigbrotr` hands the hash and the normalized values (`config::hash`, `config::normalized`) to `ServeCmd` beside the typed values of #786; serve puts its row through `Store::put_config_run` after the checks of its start. `/v1/config` reads the file on disk at each request, as `/v1/status` does for `config_applied`, and gives per running role `applied`: `config::differs` names no key of that role. Hostile, race, restricted: a row whose `config` the build cannot read (`applied` only at the file's hash); a role that starts while the request reads (one read); a file on disk that does not parse (`applied` is `null` for each role, never `false`).

**Acceptance**
- [ ] `serve::writes_config_run` (real engines): a start of serve writes its row with its file's hash and values (the test's own SQL); a start that its file refuses writes none
- [ ] `status::config_applied_with_serve` (real engines): with collect and serve running, after a changed `[collect] since` and a restart of collect alone `config_applied` stays false, and `config check` prints one change line and an `apply` line that names serve; after a restart of serve it is true
- [ ] `http::config_applied_per_role` (real engines): in that state `GET /v1/config` gives `applied` true for collect and false for serve, each with its hash; with a file on disk that does not parse, `applied` is `null` for each
