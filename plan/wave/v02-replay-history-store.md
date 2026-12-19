Title: A replay relay can hold its history in a store on disk and answers REQ, ids, COUNT and NIP-77 from it as a relay that holds the same events in RAM
Milestone: v0.2
Lane: measure

Replaces: #1372

**Goal.** A replay relay serves history from the store of `docs/spec/code.md#history-store` with the answers of a relay that holds the same events in RAM, so load test row 3 can serve an hour of corpus history inside its `tools/longrun` scope.

**Context.** Study on #1372 (`DECISIONS.md`, "Load test row 3 history"): `Relay::stored` (`crates/replay/src/lib.rs`) is a `Vec<Event>` per relay, scanned whole per request; `feed::read_line` holds the skip rules. Skip lines: `crates/replay/src/loadtest/crash.rs` (#1747, #1737).

**Design.** Module `crates/replay/src/store.rs`:
- `Store::build`: from `relays TAB event JSON` lines sorted by `created_at`, then `id`, the five files of the section, with the skip rules of `feed::read_line` (checks on worker threads). `Store::open` reads `relays.bin` alone and checks each file's length against it.
- A relay given an `Arc<Store>` and its rank answers `REQ` (windows newest first up to `limit`; `ids` through `ids.bin` and its pairs), `COUNT` and `NEG-*` from it, a NEG set from one `read_at`, in `spawn_blocking`, off the relay lock. `EVENT` gets `blocked:`. The served log is unchanged.
- An atomic count of the NEG items in RAM and its peak, `neg_items_max`.

Out of scope: the export and the row (#v02-loadtest-row3); gate relays keep RAM.

**Acceptance**
- [ ] `store::same_answers_as_ram`: 5,000 generated events on 8 relays, each on a random part; per relay, a server whose one relay holds its events in `Config.corpus` is the oracle: for 200 random windows, `kinds` filters, `ids` filters (held, held by another relay, unknown) and `limit` 0, 1 and 500, the same frames in the same order; `COUNT` equal; NIP-77 against an empty and a half-full client set gives the same need ids
- [ ] `store::skips_as_feed`: a sorted file with one line of each `feed::Skip` reason and one valid line holds only the valid event; the skipped counts equal those of `feed::read_line`
- [ ] `store::broken_files_refused` (hostile): `pairs.bin` one byte short, a start of `relays.bin` past the end of `pairs.bin`, an `events.bin` of another length: `Store::open` names the file and fails
- [ ] `store::neg_items_return_to_zero` (race): 50 NEG sessions on 5 relays, opened at once and ended by `NEG-CLOSE`, by a new `NEG-OPEN` on the same id and by a dropped connection: `neg_items_max` is at least the largest set, and the count is 0 after the last end
- [ ] `store::read_only` (restricted): an `EVENT` to a relay with a store gets `OK false` with `blocked:`, and a `REQ` of its id then answers only `EOSE`
