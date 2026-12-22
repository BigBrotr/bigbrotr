Title: With a clock that is off by more than 60 s, nothing is signed for the network and no refusal for the date is stored as a fact of a relay
Type: Feature
Labels: critical
Milestone: v0.5
Lane: census, collect, net, app, core
Depends on: #751, #738, #736

**Goal.** A wrong clock of the host never puts a wrong `created_at` on the network, and never turns into "this relay refuses writes" or "AUTH fails here".

**Context.** `docs/spec/nip66.md#enable` ("The clock"), `docs/spec/census.md#write-probe` ("Limits"), `docs/spec/collect.md#auth`. NIP-42 checks the `created_at` of an AUTH event within about 10 minutes; relays state `created_at_upper_limit` (900 s on two relays read on 2026-12-22). `ClockOffset` (`docs/spec/flow.md#alerts`) warns above 100 ms, for the statistics; no rule stopped signing. Found by the review of the network side (P4).

**Design.** One function gives the clock offset that the alert rule reads. While its absolute value is above 60 s (start value): the census signs no NIP-66 event and sends no probe event (its checks go on, and `write` is `skip` with reason `monitor`); collect answers no NIP-42 challenge, and the session ends `refused_auth` with no wait of rule 8 of `docs/spec/collect.md#backoff`: the failure ladder asks again. `status` prints `clock off by <n> s: nothing is signed` on the lines of the roles, and the document carries it in `warnings`. Signing starts again at the first reading at or under the limit. Hostile, race and restricted cases: an offset that cannot be read stops nothing (it is unknown, not wrong) and `status` says "clock offset unknown"; a stop keeps the own events already signed, and their sends go on. Out of scope: the measure of the offset itself; the NIP-85 signing of v0.10, which takes the same function.

**Acceptance**
- [ ] `clock::no_signing_when_off` (fake clock, replay): with an offset of 61 s the census writes no own event and no `write` row but `skip` `monitor`; at 60 s it signs again
- [ ] `clock::no_auth_when_off`: with `auth = "on"` and an offset of 61 s a relay that asks AUTH gets no AUTH event, and the session ends `refused_auth`
- [ ] `status::clock_stop_named`: `bigbrotr.status/1` has the warning with the offset, and the text prints the line; with an unreadable offset it prints "clock offset unknown"
