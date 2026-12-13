Title: Study: do the NIP-66 feed relays drop a 30166 for its `expiration` or for its key
Type: Task
Milestone: v1.0
Depends on: #1063

**Goal.** One `DECISIONS.md` row says why `relaypag.es` and `relay.nostr.watch` did not keep the events of a new key, whether the 30166 keeps its `expiration`, and whether the deliverer reads back.

**Context.** `docs/spec/nip66.md#expiration`, `#open`; the `DECISIONS.md` row "NIP-66 feed relays": every event of the key of #1063 carried `expiration`; no other 30166 on those relays does.

Options:
- A: form and delivery stay.
- B: the read back of #1063, once per publish relay and day, T after its `OK true`.
- C: the 30166 carries no `expiration`.

**Design.** A step `keep` of `gates/nip66-readers/run` (lane `gates`, its own PR) and a new `tools/longrun` job `nip66-keep` with its `JOBS` (a new DIR), `REQUIRES`, `STUDY` and `TIMEOUT` (4 h) entries: `nip66-feed` is not due again. At the pace of the row "A probe of live relays", two new keys send at once, to these relays only:

1. Key E: its 10166, and 1 minute later one 30166 of the size of example 1, each with `expiration` after 3 h. Key P: the same, with none. A send waits 60 s for its `OK`.
2. Before the first send, `DIR/events.jsonl` holds these four events and one kind 5 per key, signed: no later send needs a key. A run on a spent DIR sends only the kind 5.
3. One `REQ` per relay for the four ids, with its end, on a new connection, 1, 5, 15, 30, 60 and 120 minutes after the 30166; a second try after no `EOSE`.
4. At the end, also after a failure: the kind 5, up to 3 times until `OK true`; then a `REQ` by author.

Output: `accepted`, `served` at each read, `left N`. Events of key P left after the kind 5 stay. Depth: `scale` medium; no literature.

Threshold, per relay, on the two 30166 at 120 minutes. Measured: `OK true` to both and an `EOSE` at that read; else `unknown`. C: a measured relay serves that of key P, not that of key E, and none the reverse. B: a measured relay serves neither; T is twice the time of its first read from which it serves neither. Both can hold. Else A. No measured relay: no result.

Out of scope: an older key; AUTH; the upstream conversation.

**Acceptance**
- [ ] A comment of at most one page and a draft PR "Plan decision: NIP-66 feed relays and expiration" with the `DECISIONS.md` row
