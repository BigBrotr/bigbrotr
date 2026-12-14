Title: Study: does a relay that declares NIP-40 drop the write probe event for its `expiration`
Type: Task
Milestone: v1.0
Depends on: #1112

**Goal.** One `DECISIONS.md` row says whether the event of the write probe carries `expiration`.

**Context.** `docs/spec/census.md#write-probe`, `#open`: the event carries the tag where the relay declares NIP-40, and `retained` reads slot `h` 1 h after the write. The `DECISIONS.md` row "NIP-66 feed relays and expiration": two such relays dropped every tagged event within 1 minute and kept the same events untagged; there `retained` would say `missing` for the probe's own tag. Not measured: kind 30078, other relays.

Options:
- A: the event stays as it is.
- B: the event carries no `expiration` on any relay. Up to 2 events per relay and probe key then stay until replaced, as without NIP-40.

**Design.** A step `probe` of `gates/nip66-readers/run` (lane `gates`, its own PR) and its `tools/longrun` job `probe-keep` with a new DIR, as PR #1122 did. It keeps the row "A probe of live relays" of that day.

1. Relays: `relaypag.es`, `relay.nostr.watch`, and up to 300 relays of the NIP-66 feed whose NIP-11 declares NIP-40, one per host.
2. One new key sends each relay two kind 30078 events of the probe's form at once: `d` `nip66-probe:e` with `expiration` 3 h ahead, `d` `nip66-probe:p` with none. A send waits 60 s for its `OK`. No AUTH.
3. One `REQ` per relay for both ids, on a new connection, 1 minute and 1 h after the send, with its end; one more try after no `EOSE`.
4. At the end, also after a failure: one kind 5 for both events, signed at its send (`relaypag.es` refused one signed 2 h before: `created_at too early`), up to 3 times until `OK true`; then a `REQ` by author. A kind 5 signed before the first send is in DIR, for a killed run.

Output per relay: `accepted`, `served` per read, `left`. Depth: `scale` medium; no literature.

Threshold. A relay counts when it answered `OK true` to both events and its read at 1 h ended with `EOSE` and served the untagged event. B: one or more relays that count do not serve the tagged event at 1 h. A: none, of 50 or more that count. Else no result.

Out of scope: AUTH, the `d` slot at 24 h, the cause inside a relay.

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: write probe expiration" with the `DECISIONS.md` row
