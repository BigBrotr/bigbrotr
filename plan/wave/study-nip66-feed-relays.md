Title: Study: do the NIP-66 feed relays serve the 30166 of a monitor that has published its 10166
Type: Task
Milestone: v1.0
Depends on: #951

**Goal.** One `DECISIONS.md` row says whether `relaypag.es` and `relay.nostr.watch` serve the 30166 of a key that has published its 10166, and what the deliverer does with a publish relay that answers `OK true` and does not serve the event.

**Context.** The study of #951 (`docs/spec/nip66.md#size`) sent one 30166 from a key with no other event to 22 relays. `relaypag.es` answered `OK true` and did not serve it; `relay.nostr.watch` sent no `OK`. Both serve larger events of other keys. In `docs/spec/nip66.md#own-events` a send is done at `OK true` and nothing reads an event back; #751 builds that deliverer.

Options:
- A: delivery stays; the guide names the relays that take only known monitors.
- B: the deliverer reads back one event per publish relay and day, by id on a new connection; `config check` and `status` name a relay that accepts and does not serve, or sends no `OK`.

**Design.** A step `monitor` of the kept probe `gates/nip66-readers/run` (lane `gates`, its own PR), queued with `tools/longrun`: one job of about 1.5 h. A new key, kept in memory, sends only to the two relays of the Goal:

1. The 10166 of `docs/spec/nip66.md#announcement`, with `frequency` 3600.
2. One 30166 of the size of example 1, 1 minute and 1 h after the 10166: the same `d`, so a relay keeps one; `expiration` after 3 h.
3. After each 30166, one read-back by id on a new connection. The sample is these 2 events per relay, not a share. A read-back that did not happen is `fault`, not `no`.
4. At the end, also after a failure: one kind 5 for every id and address the key published, then one `REQ` by author. A relay that still serves the 10166 gets a newer one that expires after 1 h.

At most 5 events per relay. The probe prints `accepted` and `served` per 30166, and `left N` per relay after the deletion. Depth: `scale` medium; no literature.

Threshold: B when a relay answers `OK true` to both 30166 and serves neither, or answers neither with an `OK`. Else A.

Out of scope: a relay that serves a monitor only later than 1 h after its 10166; `relay.damus.io`; AUTH; the census output of staging; the upstream conversation.

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: NIP-66 feed relays" with the `DECISIONS.md` row
