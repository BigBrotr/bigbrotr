Title: Study: do the NIP-66 feed relays serve the 30166 of a monitor that has published its 10166
Type: Task
Milestone: v1.0
Depends on: #778

**Goal.** One `DECISIONS.md` row says whether `relaypag.es` and `relay.nostr.watch` serve the 30166 of a key that has published its 10166, and what the deliverer does with a publish relay that answers `OK true` and does not serve the event.

**Context.** The study of #951 (`docs/spec/nip66.md#size`, 2026-12-13) sent one 30166 of 38 tags and 1,988 bytes, from a key with no other event, to 22 relays: 20 accepted it, 18 served it back by id. `relaypag.es` answered `OK true` and did not serve it. `relay.nostr.watch` sent no `OK` in 15 s. `relay.damus.io` answered `OK true`, then HTTP 503 to the read-back connections. The size is not the cause: the first two serve larger events of other keys. In `docs/spec/nip66.md#own-events` a send is done at `OK true`, and nothing reads an event back. A send with no `OK` is tried again for 28,800 s.

Options:
- A: delivery stays as it is; the guide names the relays that take only known monitors.
- B: the deliverer reads back by id, on a new connection, one event per publish relay and day; `config check` and `status` name a relay that accepts and does not serve, and a relay that sends no `OK`.

**Design.** On staging at the v0.5 build: `[census.publish] enabled = true`, a `key_file` made for the study, `relays` = the list that a new `gates/nip66-readers/run --out DIR --dry` writes to DIR/relays.txt. For 24 h, per relay: the share of the sends with `OK true`, and the share of those events that a read-back by id returns 10 minutes later; the same shares for the events sent in the first hour after the 10166. Depth: `scale` medium; no literature.

Threshold: B when at least one relay answers `OK true` to 90% or more of the sends and serves under 10% of them, or sends no `OK` to 90% or more. Else A.

Out of scope: AUTH to a publish relay; the upstream conversation (an owner step).

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: NIP-66 feed relays" with the `DECISIONS.md` row
