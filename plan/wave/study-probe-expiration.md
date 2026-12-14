Title: Study: does a relay that declares NIP-40 drop the write probe event for its `expiration`
Type: Task
Milestone: v1.0
Depends on: #1112

**Goal.** One `DECISIONS.md` row says whether the write probe event carries `expiration`.

**Context.** `docs/spec/census.md#write-probe`: the event carries the tag where the relay declares NIP-40, and `retained` reads slot `h` after 1 h. The `DECISIONS.md` row "NIP-66 feed relays and expiration": two such relays dropped each tagged 10166 and 30166 and kept the untagged ones; there `retained` would say `missing` for the probe's own tag. Not measured: kind 30078; other relays; the age limit of `relaypag.es`, which refused kind 5 events 7,200 s old, while a retried 30166 is up to 28,800 s old.

Options:
- A: no change.
- B: no `expiration` on any relay; 2 events per relay stay until replaced.

**Design.** A step `probe` of `gates/nip66-readers/run` (lane `gates`, its own PR) and its `tools/longrun` job `probe-keep` with a new DIR, under the row "A probe of live relays".

1. Relays: `relaypag.es`, `relay.nostr.watch`, and up to 300 relays of the NIP-66 feed whose NIP-11 declares NIP-40, one per host.
2. One new key sends each relay two kind 30078 events of the probe's form: `d` `nip66-probe:e` with `expiration` 3 h ahead, `nip66-probe:p` with none. A send waits 60 s for its `OK`.
3. One `REQ` per relay for both ids, on a new connection, 1 minute and 1 h after the send; one more try after no `EOSE`.
4. Age, `relaypag.es` only: two more untagged events, each with a new `d`, `created_at` 1,800 s and 3,600 s before their send.
5. At the end, also after a failure: one kind 5 for all events, signed at its send, up to 3 times until `OK true`; then a `REQ` by author. DIR holds a kind 5 signed before the first send, for a killed run.

Output per relay: `accepted`, `served` per read, state, `left`; the count per state; the two `OK` answers of step 4.

Threshold. A relay counts with `OK true` to both events of step 2 and `EOSE` at 1 h. States: `both`, `neither`, `drop` (only the untagged event served), `reverse` (only the tagged one: noise). B: more `drop` than `reverse`. A: no `drop`, 50 or more `both`. Else no result. `OK false` at 1,800 s is left open in the comment.

Out of scope: AUTH, the `d` slot, the cause inside a relay.

**Acceptance**
- [ ] A comment of at most one page and a draft PR "Plan decision: write probe expiration" with the `DECISIONS.md` row
