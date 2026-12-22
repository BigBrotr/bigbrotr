Title: With public mode on, config check says that marked events are served, and which of them are still whole
Type: Feature
Milestone: v0.6
Lane: app
Depends on: v05-app-key-marked, #786

**Goal.** An operator who opens an installation reads, before the restart, that a stranger gets the record as it is stored, events that their author deleted and expired events included, and from when on their content is not there.

**Context.** `docs/spec/api.md#access` (the one rule of `public` mode), `docs/spec/config.md#config-check` (the lines of `public` in its last example), `docs/spec/config.md#marked` (the values, and when the rest is gone), `docs/spec/config.md#reload` (serve restarts too). `[serve]` and `access` are #786; the key is #v05-app-key-marked. `config check` is `crates/bigbrotr/src/config/`.

**Design.** `config check` prints the lines of `public` when `[serve] access` is `"public"`, in the text and as fields of `bigbrotr.config.check/1`; in `private` mode it prints none. The text per value: `full` (whole), `lean` (without content once the day has closed), `meta` (without content, signature and tags once it has); below `full` also the line on the events marked before. Hostile, race and restricted cases: a change from `private` to `public` in the file (the lines are in the output of that same check); `surfaces = ["relay"]` with `marked = "lean"` (the line says that the relay sends no lowered event, because it sends only `full` ones). Out of scope: every other line about what a public installation serves; `marked` in `/v1/meta` (#801).

**Acceptance**
- [ ] `check::public_says_marked`: with `access = "public"` the lines equal the examples of `docs/spec/config.md#config-check` for `full`, `lean` and `meta`: until when a marked event is whole, and the command for those marked before the key was set
- [ ] `check::private_says_nothing`: with `access = "private"` none of the lines is in the text, and `--json` has the field `null`
- [ ] `check::public_marked_json`: `--json` holds the access mode and the value of `marked` with its origin, and the document validates against its schema
- [ ] `config::marked_restarts_serve`: a change of `marked` names `maintain` and `serve` in the `apply` line; on an installation with no `serve` role, `maintain` alone
