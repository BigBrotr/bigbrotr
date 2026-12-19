Title: event and the relay commands print what v0.3 keeps from the lookup views, and relay add, block and unblock write through the store's user transitions
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #553, #626, #628, #630, #613, #1722, v03-census-validation, v03-store-user-transitions

Replaces: #636

**Goal.** `bigbrotr event`, `relay list`, `relay show`, `relay add`, `relay block`, `relay unblock` and `relay normalize` do what `docs/spec/cli.md#event` and `#relay` give for v0.3, with `--json` equal to the documents and text from `bigbrotr::render`.

**Context.** #636 with its store doors named. `docs/spec/cli.md#event`, `docs/spec/cli.md#relay`, `docs/spec/api.md#conventions`. Reads: `store::lookup` as `reader` (#628, #630); `core::nip19::decode` (#613); text: #626; the census constants of `docs/spec/census.md#reading`. The finding on #656 about `cli::confirm` holds for `relay block`.

**Design.** `event <ref> [--at] [--absence] [--raw] [--scan --since D]`: a coordinate gives the current version; `--raw` on a `lean` or `meta` row exits 2; not found exits 4, an id index being rebuilt exits 1 (`index-incomplete`); `--scan` calls `lookup::event_scan`. `relay list` with the filters, sorts and pages of `docs/spec/cli.md#relay`; every relay count with its addresses. `relay show <url> [--sessions] [--checks …]`; an alias prints `alias_of` and no measurements; the twin line; unknown URL exits 4. `relay add <url>… [--file F|-]`: `Coordination::relay_add`, then the first attempt by `census::validate::attempt` and `Coordination::relay_added` (#v03-census-validation); exit 3 when a URL is rejected; the line to add for a `relays` list. `relay block`, `relay unblock`: `Coordination::relay_block`, `relay_unblock` after the confirmation by host (`--confirm=<host>`); the census copies their log rows. `relay normalize` writes nothing. Out of scope: `census status`, the query core.

**Acceptance**
- [ ] `text_renders_from_document`: for `event`, `event --absence`, `relay list`, `relay show`, `--sessions` and `--checks` on a fixture database, the text equals the rendering of the saved `--json` document.
- [ ] `terminal_output_is_inert`: `bigbrotr event` on the hostile fixture of `docs/spec/security.md#output` prints no control byte, and U+202E comes out as a visible escape.
- [ ] `read::exit_codes`: an unknown id exits 4 with a `not-found` problem; during a locator rebuild the same id exits 1 with `index-incomplete`; `relay add` with one URL refused by R1 exits 3; `relay block` writes nothing without the typed host or `--confirm`.
- [ ] `read::refusal_lines`: registry and `checks` rows of a paused relay, a relay refusing with 403 and `cf-mitigated`, a `limited` relay and a paced host print the lines of `docs/spec/census.md#reading` byte for byte.
- [ ] `relay::add_block_unblock`: `relay add <url>` validates a replay relay in the CLI process, and with `"discovered"` collect gives it an actor at its next registry read, no restart; block then unblock leave it `dormant`, same id.
- [ ] Part of `docs/EXIT.md#v0.3` row 4: `bigbrotr event <id>` of an oracle id prints it with its presence on the installed stack.
