Title: A paged relay with a live socket gets no daily walk, and one out of live walks its recent window after a COUNT, inside a quarter of its host's request budget
Type: Feature
Labels: critical
Milestone: v0.3
Lane: collect
Depends on: #645

**Goal.** Each relay gets the recent revisit of `docs/spec/collect.md#recent-walk`, and no revisit takes more than a quarter of a host's request budget.

**Context.** #1485, closed by this plan: a 48 h walk of `nos.lol` needs 167% of its host budget. The rule, its start values and why: `docs/spec/collect.md#recent-walk`, the table "Revisits and audit", the `DECISIONS.md` row "Recent revisits by class and socket" (the history simulation of 2026-12-21; the review of PR #2102). #645 places a relay out of live (socket state `revisit`); the walk is built here. Live recoveries: `#recovery-windows`. One walk per endpoint: #v03-collect-history-once-per-endpoint. `COUNT`: `crates/net/src/actor/history/sync.rs`. A refused revisit: #1418 (`later`).

**Design.** A pure `scheduler::revisit::due(relay, class, socket, last_top, host_pages_24h, now)` gives the next revisit and its window: `[max(last_top − 1 h, now − 48 h), now)`, due 24 h after `last_top`, the top of the relay's newest closed walk in `sessions`. Then `COUNT`, and the walk of the whole window or of its newest part that fits the quarter (6,480 pages a day per host); with no count, the whole window, stopped at the quarter. A cut walk counts in `recent_cut` for `status`. Hostile, race and restricted cases: a `COUNT` that is not a whole number (no count); a relay that loses its live socket (due at once); a paused host. Out of scope: the audit (v0.5).

**Acceptance**
- [ ] `revisit::by_class` (pure, moving clock over 3 days): a `nip77` relay gets 72 NEG revisits of `[now − 48 h, now)`; a `paged` relay with a live socket none; a `paged` relay out of live 3 walks
- [ ] `revisit::window_from_top`: a walk that lasts 20 h leaves no `created_at` hour unasked between it and the next: each window starts 1 h below the last top
- [ ] `revisit::host_quarter`: two relays of one replay host that count 3,000,000 and 2,000,000: the first walks its window, the second only the newest part that fits 6,480 pages a day, and is in `recent_cut`; a `CLOSED` count walks until the quarter ends
- [ ] `revisit::kill_mid_walk` (fault injection): collect killed during a walk walks again after its start, and after a closed walk not again before 24 h after its top
- [ ] `scheduler::paged_live_relay_no_walk` (replay, real engines): a `paged` relay with a live socket gets no recent walk in 2 simulated days; each recovery window is still asked
