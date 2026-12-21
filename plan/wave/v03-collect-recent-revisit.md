Title: Each relay gets the recent revisit of its class and socket, and a busy paged relay with a live socket gets no daily walk
Type: Feature
Labels: critical
Milestone: v0.3
Lane: collect
Depends on: #645

**Goal.** The scheduler gives each relay the recent revisit of its class and socket (`docs/spec/collect.md#scheduler`), and no revisit holds a relay's history subscription for good.

**Context.** #1485, closed by this plan: a 48 h walk of `nos.lol` asks about 21.7 M events, 40 h of the host's request ceiling (estimate). The rule, its start value and why: `docs/spec/collect.md#recent-walk`, the table "Revisits and audit", the `DECISIONS.md` row "Recent revisits by class and socket". Live recoveries: `#recovery-windows`. Relays out of live (socket state `revisit`): #645. `COUNT`: `crates/net/src/actor/history/sync.rs`. A refused revisit: #1418 (`later`). The risk review of 2026-12-21, risk 3, option 2.

**Design.** A pure `scheduler::revisit::due(relay, socket, class, out_of_order, last, now)` gives the next revisit and its window, with `last` the end of the relay's newest closed revisit session (`sessions`), so a restart neither walks again nor skips a day; the scheduler sends it on the relay's one history subscription, under the rules of a history request. The daily walk first asks `COUNT` on `[now − 48 h, now)`: at most 3,240,000 events, the walk asks that window; above, or no count in the answer (`CLOSED`, `NOTICE`, timeout), `[now − 25 h, now)`. Hostile, race and restricted cases: a `COUNT` answer that is not a whole number, or above 2^53 (the 25 h walk); a relay that loses its live socket (its walk is due at once); a paused host (nothing goes out). Out of scope: the audit of older months (v0.5).

**Acceptance**
- [ ] `revisit::by_class` (pure, moving clock over 3 days): a `nip77` relay gets 72 NEG revisits of `[now − 48 h, now)`; a `paged` relay with a live socket none; a `paged` relay out of live 3 walks; an out-of-order `paged` relay with a live socket 3 walks
- [ ] `revisit::count_bounds_walk`: a replay relay that counts 21,700,000 gets a walk of 25 h, one that counts 100,000 a walk of 48 h, one that answers `CLOSED` a walk of 25 h; the `COUNT` and each page count in the request ceiling
- [ ] `scheduler::paged_live_relay_no_walk` (replay, real engines): a `paged` relay with a live socket over 2 simulated days gets no `REQ` of a recent window, and the window of each live recovery is still asked (`plan::recovery_window_asked` passes)
- [ ] `revisit::kill_mid_walk` (fault injection): collect killed during a walk walks again after its start, and after a closed walk not again for 24 h
