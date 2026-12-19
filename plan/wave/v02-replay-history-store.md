Title: A replay relay can hold its history in a store on disk and answers REQ, ids, COUNT and NIP-77 from it as a relay that holds the same events in RAM
Milestone: v0.2
Lane: measure

**Goal.** A replay relay serves history from the store of `docs/spec/code.md#history-store` with the answers of a relay that holds the same events in RAM, and 0 B in RAM per event.

**Context.** Restructure of #1372 (`DECISIONS.md`). `Relay::stored` (`crates/replay/src/lib.rs`): a `Vec<Event>` per relay in the order of `newest_first`; `feed::read_line`: the skip rules; `neg::Session`. Skip lines: `crates/replay/src/loadtest/crash.rs` (#1747, #1737).

**Design.** Module `crates/replay/src/store.rs`:
- `Store::build`: the five files of the section from sorted `relays TAB event JSON` lines, with the skip rules of `feed::read_line` (checks on worker threads), each file `sync_all`. `Store::open` reads `relays.bin` alone and checks each file's length against it.
- A relay given an `Arc<Store>` and its rank answers `REQ` (windows newest first, in one second lowest `id` first, up to `limit`; `ids` through `ids.bin` and its pairs), `COUNT` and `NEG-*` from it, off the relay lock (`spawn_blocking`). A NEG set is its window's run of `pairs.bin` behind `negentropy::NegentropyStorageBase`, read at each use; a failed read inside `find_lower_bound` turns the answer into `NEG-ERR`. `EVENT` gets `blocked:`.

Out of scope: the export and the row (#v02-loadtest-row3); gate relays keep RAM.

**Acceptance**
- [ ] `store::same_answers_as_ram`: 5,000 generated events in 40 seconds on 8 relays, one second with 600 events of 3 kinds on one relay; per relay, a server whose one relay holds its events in `Config.corpus` is the oracle: for random windows, that second alone and split by `kinds`, `ids` filters (held, held by another relay, unknown) and `limit` 0, 1 and 500, the same frames in the same order; `COUNT` equal; NIP-77 against an empty and a half-full client set gives the same need ids
- [ ] `store::skips_as_feed`: a sorted file with one line of each `feed::Skip` reason and one valid line holds only the valid event; the skipped counts equal those of `feed::read_line`
- [ ] `store::broken_files_refused` (hostile): `pairs.bin` one byte short, a start of `relays.bin` past its end, an `events.bin` of another length: `Store::open` names the file and fails; `pairs.bin` cut after the open: the next NEG answer is `NEG-ERR`, never a smaller set
- [ ] `store::parallel_reads_same_answers` (race): 20 connections on 5 relays send NEG sessions and `REQ` pages at once; each answer equals that of the same request sent alone
- [ ] `store::read_only` (restricted): an `EVENT` to a relay with a store gets `OK false` with `blocked:`, and a `REQ` of its id then answers only `EOSE`
