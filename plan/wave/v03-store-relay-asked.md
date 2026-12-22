Title: relay show says what this installation asked of the relay today: connections, requests, history bytes and refusals
Type: Feature
Labels: critical
Milestone: v0.3
Lane: core, store, app
Depends on: #1984, #645

**Goal.** `bigbrotr.relay/1` carries `asked`, and `relay show` prints it, so the installer answers a relay operator who asks what the installation does to a relay.

**Context.** `docs/spec/api.md#res-relay` (the rule of `asked`), `docs/spec/census.md#operators` (point 11), `docs/spec/data.md#postgresql` (`relay_status`: `day`, `conns_day`, `requests_day`, `served_today`, `refusals_day`, `refused_after_success`). #1984 writes collect's counts and #645 `conns_day`. No surface reads them today (`crates/store/src/lookup/relay.rs`). Found by the review of the network side (2026-12-22, N2).

**Design.** `core::doc::Relay` gains `asked: Option<Asked>` after `open_success`: `day`, `connections`, `requests`, `history_bytes`, `refusals` (the keys of `refusals_day`, each a count) and `refused_after_success`. The example of `docs/spec/api.md#res-relay`, the schema and `crates/core/tests/golden/relay-1.json` gain the key together (a `Spec change:` line), so `core::doc::v05_examples_round_trip` holds. The lookup reads the status row of the relay: `asked` is the row's counts when its `day` is the UTC day of the read, else `null`; an alias has `null`. The text line comes after `rounds`: `asked       today: 31 connections · 412 requests · 17.4 MB of history · 0 refusals`, and with refusals their answers by count (`2 refusals (429 × 2)`); `docs/spec/cli.md#relay` gets the line and its table row. Hostile, race and restricted cases: a key of `refusals_day` that the type does not know is shown under its own name, never dropped; a row of yesterday gives `null`, not yesterday's counts. Out of scope: the web relay page (v0.6); counts per request type (the runs read `sessions`).

**Acceptance**
- [ ] `lookup::relay_asked` (real engines): a status row with counts of the current day gives `asked` with each key equal to its column; a row whose `day` is yesterday, a relay with no row and an alias give `null`
- [ ] `render::relay_asked_line`: the text of `relay show` is the rendering of the document, with the line `asked` in its place; with `null` there is no line; `text_renders_from_document` passes
- [ ] `core::doc::v05_examples_round_trip` passes with `asked` in the example of `api.md#res-relay` and in the golden relay, and the committed schema of `bigbrotr.relay/1` lists its keys
