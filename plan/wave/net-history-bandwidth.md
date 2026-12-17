Title: net holds history and audit reads under one bandwidth budget per process and counts the bytes it receives per method
Type: Task
Labels: critical
Milestone: v0.2
Lane: net

**Goal.** No history or audit request goes out without room in one byte budget of `bandwidth` per second, no history socket reads past it, and `bb_net_received_bytes_total{method}` counts every byte read from a relay.

**Context.** Spec conflict line 1 of PR #1536 and #1388's finding on #606: net has no such gate, no byte count. Spec: `docs/spec/flow.md#governor` ("Bandwidth"), `docs/spec/config.md` (`bandwidth`), `docs/spec/flow.md#metrics`. Code (`crates/net/src/`): `History::ask`, `History::reserve` (`actor/history.rs`), `Sync::request` (`actor/history/sync.rs`), `Shared`, `metrics.rs`.

**Design.** `net::Bandwidth` (one per process, in `Shared`; `None` for `bandwidth = "0"`): a FIFO semaphore (`acquire_many`), refilled at the rate to at most 1 s, empty at start. It counts KiB (a take is a `u32`: up to 4 TiB/s), so `bandwidth` needs no cap. Before `request()` the actor takes the answer's history permit, at most 1 s of the rate, in whole KiB; bytes read past them take more as they come; with none left the socket is not read (not silence); unused whole KiB return at the answer's end. `stop` ends every wait. The counter's label is the session method (`live`, `req`, `neg`, by ids as `req`); live counts but never takes. Out of scope: collect's wiring (#collect-flow-leftovers).

**Acceptance**
- [ ] `bandwidth::caps_history`: 8 replay relays serve 2 months by `REQ` pages and NIP-77 under 1 MB/s for 60 s (test clock): the history bytes of the replay log (the oracle) stay within 61 MB plus the receive buffers of the history sockets, and `bb_net_received_bytes_total{method}` equals that log per method
- [ ] Hostile: a replay relay answers each page with 4 times its permit: its reads stop at the budget, no other live session ends or pauses, its session ends `ok`, never `silence`
- [ ] `bandwidth::large_take_not_starved`: a request that reserves 2 × the budget (1 MB/s) is in the replay log (its receive time, the oracle) within 1 s (test clock) of an empty budget after the takes queued before it, while 50 takers of 10 KB run
- [ ] Race: 200 rounds, each a `stop` at a random instant of a budget wait or a read past the permit: each `join` returns; then, the test clock moved 1 s, one request that needs the whole budget goes out (no byte stays taken)
- [ ] Restricted: with `bandwidth = "0"` no request waits and the counter still counts; a live socket that receives 100 MB while every history request waits for budget is read throughout
