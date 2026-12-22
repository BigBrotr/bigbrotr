Title: With public mode on, config check says that marked events are served, and at which level they are kept
Type: Feature
Milestone: v0.6
Lane: app
Depends on: v05-app-key-marked, #786

**Goal.** An operator who opens an installation reads, before the restart, that a stranger gets the record as it is stored, events that their author deleted and expired events included.

**Context.** `docs/spec/api.md#access` (the one rule of `public` mode), `docs/spec/config.md#config-check` (the two lines of `public` in its last example), `docs/spec/config.md#marked` (the values). `[serve]` and `access` are #786; the key is #v05-app-key-marked. `config check` is `crates/bigbrotr/src/config/`.

**Design.** `config check` prints the two lines when `[serve] access` is `"public"`, in the text and as fields of `bigbrotr.config.check/1`; in `private` mode it prints neither. The second line has one text per value: `full` (whole), `lean` (without content), `meta` (without content, signature and tags). Hostile, race and restricted cases: a change from `private` to `public` in the file (the lines are in the output of that same check, before any restart); `surfaces = ["relay"]` with `marked = "lean"` (the line says that the relay sends no lowered event, because it sends only `full` ones). Out of scope: every other line about what a public installation serves; `marked` in `/v1/meta` (#801).

**Acceptance**
- [ ] `check::public_says_marked`: with `access = "public"` the two lines equal the example of `docs/spec/config.md#config-check` for `full`, and name what is left out for `lean` and `meta`
- [ ] `check::private_says_nothing`: with `access = "private"` neither line is in the text, and `--json` has the field `null`
- [ ] `check::public_marked_json`: `--json` holds the access mode and the value of `marked` with its origin, and the document validates against its schema
