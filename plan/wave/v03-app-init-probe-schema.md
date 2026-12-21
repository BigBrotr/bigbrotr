Title: init prints the host probe with the relays it supports and a recommended memory, and bigbrotr.init/1 has a committed schema
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #615, v03-ops-host-probe

Replaces: #1804, #1222

**Goal.** `bigbrotr init` measures the machine with the probe of #v03-ops-host-probe, prints the numbers with the relay count they support and a recommended memory, and warns when a limit is under the configured need; its document `bigbrotr.init/1` is settled with a committed schema.

**Context.** The `init` part of #1804 (the probe and `doctor`: #v03-ops-host-probe) and the `init` document of #1222: `tests/acceptance/v0.3-estimate.sh` reads `format`, `ok`, `estimate.bytes_per_event` and `estimate.event_share` of `init --yes --json` (`docs/EXIT.md#v0.3` row 6), so the document is settled at v0.3 (`docs/spec/api.md#documents`, "Committed schemas"). `init` decides on memory alone (#615, `docs/spec/cli.md#init`, `docs/spec/config.md#detection`). The schema tests: `crates/bigbrotr/tests/schemas.rs`.

**Design.** `init` runs the probe on the data folder before it writes; `init --yes --json` holds the numbers in `bigbrotr.init/1`, and the summary prints them with the relay count they support and the recommended memory, from the arithmetic of `docs/spec/deploy.md#sizing`. A warning never stops `init` and changes no answer. Then `crates/bigbrotr/schemas/init-1.json` is what `bigbrotr schema json init` prints. Out of scope: the probe itself, `doctor`.

**Acceptance**
- [ ] `init --yes --json` holds the probe numbers and a warning when a limit is under the configured need (test with a probe made slow).
- [ ] `crates/bigbrotr/schemas/init-1.json` is committed, `schemas::committed_equals_printed` and `schemas::frozen_documents_are_additive` pass with it, and `init::schema_holds_the_read_keys` (oracle: the keys that `v0.3-estimate.sh` reads, listed by hand) finds each key with its type
- [ ] `docs/spec/cli.md#init` names the probe lines of the summary (Spec change line)
