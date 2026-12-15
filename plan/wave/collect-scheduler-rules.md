Title: The scheduler decides the floor of refused windows, the relay asked for each wanted body and the actors that a registry change stops, as pure functions
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect

**Goal.** `collect::scheduler` holds three rules of #584 as pure functions: what history no longer asks after a refused window, which relay is asked next for each wanted body and when an id is `missing`, and which actors a registry change ends.

**Context.** The part of #584 that needs no other lane: it starts now, and #collect-scheduler-runs applies it. Same form as `plan` of #575.
- Refused windows: `docs/spec/collect.md#sessions`, the `Next` cells (`refused_age`: no attempt further back; `refused_size`: paged `REQ` on that window), and "What history asks" of plan PR #1358 (`docs/spec/collect.md#history-asks`): the floor is the top of a window that ended `refused_age`, `refused_auth` (until the next probe), or `refused_size` on a relay with the broad-filters flag. Today a refused session writes `t_from = t_to`, so `plan::next` asks its window again.
- Body fetch: `docs/spec/collect.md#nip77` (the announcer first; after a failure the holder with the fewest bytes served in 24 h; 3 failed attempts make an id `missing`, the first 100 go to `unserved`).
- Registry: `docs/spec/collect.md#relays` (`blocked`, `dormant` or `alias` loses the actor; its open sessions end `interrupted` at the last instant read).

**Design.** `plan::Relay` gains its refused tops, its probe time and the broad-filters flag; `plan::next` gives no window at or below the floor, and gives the `refused_size` window of an unflagged relay as one `Paged` step. `scheduler/fetch.rs`: from the open ids of a session, their announcers, bytes served and failed attempts, the next requests (at most 500 ids, one relay each) and the ids that become `missing`. `scheduler/registry.rs`: from the running actors and a registry snapshot, the actors to stop. Out of scope: reads, writes, sockets.

**Acceptance**
- [ ] `plan::refused_floor`: a proptest over relays, refusals and probe times against a model that judges each second: no step is at or below the floor; a `refused_auth` older than the probe sets no floor
- [ ] `plan::refused_size_goes_paged`: an unflagged relay gets its `refused_size` window as one `Paged` step, once; a flagged relay gets nothing at or below it
- [ ] `fetch::order_and_missing`: a proptest against a model: the announcer first, then the holders by bytes served, fewest first, ties by relay id; no relay asked twice for an id; the third failure makes the id `missing`; `unserved` holds the first 100
- [ ] `registry::change_stops`: each of `blocked`, `dormant` and `alias` stops the actor and ends its open sessions `interrupted` at the instant read; `active` keeps it
