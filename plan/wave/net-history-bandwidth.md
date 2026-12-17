Title: net holds history and audit reads under one bandwidth budget per process and counts the bytes it receives per method
Type: Task
Labels: critical
Milestone: v0.2
Lane: net

**Goal.** No history or audit request goes out without room in one byte budget of `bandwidth` per second, no history socket reads past it, and `bb_net_received_bytes_total{method}` counts every byte read from a relay.

**Context.** PR #1536 (spec conflict 1), #606 (finding): net has no such gate, no byte count. Spec: `docs/spec/flow.md#governor` ("Bandwidth"), `docs/spec/flow.md#metrics`. Code (`crates/net/src/`): `History::ask`, `History::reserve` (`actor/history.rs`), `Sync::request` (`actor/history/sync.rs`), `metrics.rs`.

**Design.** `net::Bandwidth` (in `Shared`; `None` for `bandwidth = "0"`): a FIFO semaphore (`acquire_many`, `u32`) of KiB, so `bandwidth` needs no cap, refilled at the rate to at most 1 s, empty at start. Before `request()` the actor takes the answer's history permit; bytes read past it take more as they come; an empty budget leaves the socket unread (not silence); the unused part returns at its end. Takes round up (read takes carry the remainder), the refill and the budget size round down with the fraction carried, returns round down, and a first take is at most the budget size. `stop` ends every wait. The counter's label: the session method (`live`, `req`, `neg`; by ids: `req`); live counts, never takes. Not here: collect's wiring (#collect-flow-leftovers).

**Acceptance**
- [ ] `bandwidth::caps_history`: 8 replay relays serve 2 months by `REQ` pages and NIP-77 under 1 MB/s for 60 s (test clock): the history bytes of the replay log (the oracle) stay within 61 MB plus the receive buffers of the history sockets, and `bb_net_received_bytes_total{method}` equals that log per method
- [ ] Hostile: a replay relay answers each page with 4 times its permit: its reads stop at the budget, no other live session ends or pauses, its session ends `ok`, never `silence`
- [ ] `bandwidth::large_take_not_starved`: a `REQ` page (1.25 MB reserved: 2 × a budget of 625 KB/s) is in the replay log (its receive time, the oracle) within 1 s (test clock) of an empty budget after the takes queued before it, while 50 takers of 10 KB run
- [ ] Race: 200 rounds, each a `stop` at a random instant of a budget wait or a read past the permit: each `join` returns; then, the test clock moved 1 s, one request that needs the whole budget goes out (no byte stays taken)
- [ ] Restricted: with `bandwidth = "0"` no request waits and the counter still counts; a live socket that receives 100 MB while every history request waits for budget is read throughout
