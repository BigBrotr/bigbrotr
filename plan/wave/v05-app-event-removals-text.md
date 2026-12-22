Title: event prints stopped with its removal causes, and event --absence prints the retention proof
Type: Feature
Milestone: v0.5
Lane: app
Depends on: #702, #742, #746

**Goal.** `bigbrotr event` prints the v0.5 parts of its text in the words of `docs/spec/cli.md#event`: `stopped` with its removal causes in the presence line, and the retention proof in the PROOF column of `--absence`.

**Context.** `docs/spec/cli.md#event`: the `stopped` part of the presence line (the causes that hold a relay, their order, "stopped 0", no part when `null`) and the three proofs of `--absence` (session, transition, retention with and without `served_before`). `docs/spec/api.md#presence` (`stopped`, `stopped_by_cause`, `proof.retention`), `docs/spec/api.md#res-sightings` (the two retention examples), `docs/spec/statistics.md#removal-causes` (the order of the causes). The types are #742; the facts come from #746 through `Query` (#702). The arm of `Proof::Retention` in `crates/bigbrotr/src/render/event.rs` came with #742 under the compile rule (PR #2216); its test and its words belong here (the finding of #742 on #2116). No other issue prints the v0.5 parts of `event`: #702 leaves out the v0.5 lines, and #748 prints the relay, census, stats and refetch texts.

**Design.** Render only: `presence_lines` and `proof_text` of `crates/bigbrotr/src/render/event.rs`; the text is a function of the document, and a relay URL passes `inert` as today. Out of scope: the `stopped` counts and the proofs themselves (#746), HTTP and the web page (v0.6).

**Acceptance**
- [ ] `golden_texts::event_stopped`: the `event` text of a `bigbrotr.event/1` with `stopped` 1 (`unexplained` 1) holds "absent at the last check on 61, stopped 1: unexplained 1" as in `docs/spec/cli.md#event`; with `stopped` 3 (`retention` 2, `unexplained` 1) "stopped 3: retention 2, unexplained 1"; with `stopped` 0 "stopped 0"; with `stopped` null no `stopped` part
- [ ] `golden_texts::absence_proofs`: `event --absence` on a page with the two absent items of the `docs/spec/api.md#res-sightings` example and its two retention examples prints the two rows of the `docs/spec/cli.md#event` example and the two retention PROOF texts of that section, word for word
- [ ] `bigbrotr event <id> --absence` on a test database where a later `retention` row puts the event's `created_at` below the horizon of a relay that served it and of a relay that never did: two `absent` rows with the retention words, the text equals the rendering of the `--json` page, and `bigbrotr event <id>` prints "stopped 1: retention 1" (the second relay is `absent`, not `stopped`)
