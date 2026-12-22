Title: The relays of an event are one page with one item per collected relay, and relay= gives the one item of a relay
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, store, serve, app
Depends on: v03-core-document-names, #693

**Goal.** `bigbrotr.event_relays/1` answers "which relays had this event" and "is it on relay R, and since when" in one shape and one request.

**Context.** `docs/spec/api.md#res-event-relays` (the document, its example, its order and cursor, the parameters `presence`, `relay`, `at`), `#presence`, `#names` (the two rows of this issue). The text of `event --relays` is in `docs/spec/cli.md#event`, which the plan of the operator surface writes. Today `bigbrotr.sightings/1` has an untagged enum of three item shapes (`crates/core/src/doc/event.rs`, `Sighting`) and no way to ask for one relay. `bb.presence_of(id, at)` and `bb.sightings_of(id)` hold the two grains. The coverage read: #693.

**Design.** One type `EventRelay` in `core::doc`: `relay`, `presence`, `reason`, `absent_as_of_ms`, `first_seen_ms`, `sightings[]` (`method`, `access`, `import_id`, `null` for this installation, `first_seen_ms`, `delay_ms`, `session`, `null` when no session of this installation held it, optional `alias`), `transitions[]` with `change`, `proof`. `store::lookup` joins the rows of `bb.presence_of` with those of `bb.sightings_of` per relay; `Query::event_relays(id, at, words, relay, cursor)` pages them by (`first_seen_ms`, relay URL), the relays with no sighting after the others by relay URL, with the cursor key `[null, <relay URL>]`. `relay` returns one item, or `404 not-found` with `what` `relay` for a URL that is no collected relay. `bigbrotr event <ref> --relays [--presence <list>] [--relay <relay>]` prints the page; `--absence` and `bigbrotr.sightings/1` go, with their golden file and their example. `links.relays` in the event document. Ordinary cases: an event with no sighting; provenance `off`; a relay with two sightings; a relay with a `gone` transition. Out of scope: HTTP (#787).

**Acceptance**
- [ ] `event_relays_one_shape` (real engines): on the fixture of `presence_words_match_bb_presence`, every item of every page validates against one item schema with no alternative, the words and proofs equal `bb.presence_of`, and the nested sightings equal `bb.sightings_of`
- [ ] `event_relays::one_relay`: `--relay <url>` gives one item for a relay of each of the four words, and exit 4 for a URL that is no collected relay
- [ ] `event_relays::pages`: a walk of 1,234 relays with `--limit 500` gives every relay once over three pages, the relays with a sighting first; a page that ends on a relay with no sighting has a cursor that the next page takes; `--presence absent,unknown` gives only those words
- [ ] `event_relays::imported_sighting`: an imported sighting has its `import_id` and `"session": null`, and a sighting by an alias URL has `alias`
- [ ] `text_renders_from_document` for `event --relays`, and the example of `api.md#res-event-relays` equals its golden file
