Title: net holds history and audit reads under one bandwidth budget per process and counts the bytes it receives per method
Type: Task
Labels: critical
Milestone: v0.2
Lane: net

**Goal.** No history or audit request goes out without room in one byte budget of `bandwidth` per second, no history socket reads past it, and `bb_net_received_bytes_total{method}` counts every byte read from a relay.

**Context.** Spec conflict line 1 of PR #1536 (#1388) and the finding of #1388 on #606: net has no such gate and no byte count. Spec: `docs/spec/flow.md#governor` ("Bandwidth"), `docs/spec/config.md` (`bandwidth`), `docs/spec/flow.md#metrics`. Code (`crates/net/src/`): `History::ask`, `History::reserve` (`actor/history.rs`), `Sync::request` (`actor/history/sync.rs`), `Shared`, `metrics.rs`.

**Design.** `net::Bandwidth` (one per process, in `Shared`; `None` for `bandwidth = "0"`): a FIFO semaphore with `acquire_many`, refilled at the rate, at most 1 s, empty at the start. Before `request()` the actor takes the bytes of the answer's history permit, at most 1 s of the rate; bytes read past them take more as they come; with none left the socket is not read, and that wait is not silence; the unused rest returns at the end of the answer. `stop` ends every wait. The counter is labelled with the session method (`live`, `req`, `neg`, by ids as `req`); the live socket counts but never takes. Out of scope: the wiring in collect (#collect-flow-leftovers).

**Acceptance**
- [ ] `bandwidth::caps_history`: 8 replay relays serve 2 months by `REQ` pages and NIP-77 under 1 MB/s for 60 s of the test clock: the history bytes of the replay server log (the oracle) stay within 61 MB plus the receive buffers of the history sockets, and `bb_net_received_bytes_total{method}` equals that log per method
- [ ] Hostile: a replay relay answers each page with 4 times its permit: its reads stop at the budget, no other live session ends or pauses, and its session ends `ok`, never `silence`
- [ ] `bandwidth::large_take_not_starved`: a reservation of 2 × the budget (1 MB/s) goes out within 1 s of an empty budget after the takes queued before it, while 50 takers of 10 KB run (test clock)
- [ ] Race: 200 rounds, each a `stop` at a random instant of a wait for budget or of a read past the permit: each `join` returns, and after the rounds, with the test clock moved 1 s, one request that needs the whole budget goes out (no byte stays taken)
- [ ] Restricted: with `bandwidth = "0"` no request waits and the counter still counts; a live socket that receives 100 MB while every history request waits for budget is read throughout
