Title: net holds history and audit reads under one bandwidth budget per process and counts the bytes it receives per method
Type: Task
Labels: critical
Milestone: v0.2
Lane: net

**Goal.** No history or audit request goes out without room in one byte budget of `bandwidth` per second, no history socket is read past it, and `bb_net_received_bytes_total{method}` counts every byte read from a relay.

**Context.** Spec conflict line 1 of PR #1536 (#1388, box `flow::bandwidth_caps_history`) and the finding of #1388 on #606: net has no such gate and no byte count. Spec: `docs/spec/flow.md#governor` ("Bandwidth", the budget rule), `docs/spec/config.md` (`bandwidth`, "History sends no REQ page and no NIP-77 message without a byte permit for the expected reply"), `docs/spec/flow.md#metrics` (`bb_net_received_bytes_total{method}`). Code: `History::ask` and `History::reserve` in `crates/net/src/actor/history.rs`, `Sync::request` in `crates/net/src/actor/history/sync.rs`, `Shared` in `crates/net/src/actor.rs`, `crates/net/src/metrics.rs`.

**Design.** `net::Bandwidth` (one per process, in `Shared`; `None` for `bandwidth = "0"`): it fills at the rate, holds at most 1 s, starts empty. Before `request()` the actor takes the bytes of the answer's history permit, beside `Ctx::slot`; bytes read past them take more as they come; with none left the socket is not read, and that wait does not start the silence timer; the unused rest returns at the end of the answer. `stop` ends every wait. The counter is labelled with the session method (`live`, `req`, `neg`, by ids as `req`); the live socket counts but never takes. Out of scope: wiring the configuration value into collect (#collect-flow-leftovers).

**Acceptance**
- [ ] `bandwidth::caps_history`: 8 replay relays serve 2 months by `REQ` pages and NIP-77 at once under a budget of 1 MB/s while the test clock moves 60 s: the bytes that the replay server logs as sent on history sockets, the oracle, stay within 61 MB, and `bb_net_received_bytes_total{method}` equals that log per method
- [ ] Hostile: a replay relay answers each page with 4 times the bytes of its permit: its reads stop at the budget, no other relay's live session ends or pauses, and the relay's session ends `ok` once the budget refills, never `silence`
- [ ] Race: 200 rounds, each a `stop` at a random instant of a wait for budget or of a read past the permit: each `join` returns, and after the rounds, with the test clock moved 1 s, one request that needs the whole budget goes out (no byte stays taken)
- [ ] Restricted: with `bandwidth = "0"` no request waits for budget and the counter still counts; a live socket that receives 100 MB of copies while every history request waits for budget is read throughout
