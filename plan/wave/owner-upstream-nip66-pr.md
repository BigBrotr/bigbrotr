Title: Owner: open the small upstream NIP-66 pull request (the timeout order, when a 30166 expires, the c tag) and close the large one
Labels: needs-owner
Milestone: v0.6
Depends on: #778

Replaces: #779

**Goal.** The owner opens one small pull request to `nostr-protocol/nips` with BigBrotr v0.5 as the implementation it points to, and closes the owner's large NIP-66 pull request there, so that the three proposals of `docs/spec/nip66.md#upstream` are under review.

**Context.** `docs/spec/nip66.md#upstream`: the pull request proposes three things only: the `timeout` order `["timeout", <check>, <ms>]` (readers accept both orders), when a 30166 expires (a reader ignores one older than 3 × the `frequency` of its monitor's 10166; no tag), and the `c` outcome tag of layer 2 with the check names of the 10166 `c` values and the reasons; everything else stays BigBrotr behaviour. It does not propose a NIP-40 `expiration`: the two feed relays that nostr.watch reads drop an event that carries one (the `DECISIONS.md` row "NIP-66 feed relays and expiration"). A talk with the NIP-66 author before it is welcome and is not a condition; the label namespaces of `bigbrotr-1` are already final (`docs/spec/nip66.md#extended`) and are not part of the pull request. Upstream removed output definitions on purpose (nostr-protocol/nips issue 2171), and the large pull request (nostr-protocol/nips pull request 2241) has had no review in 10 months. `docs/spec/nip66.md#adoption` step 4: if reviewers rename an element of the `c` tag or the `timeout` rule before merge, BigBrotr follows in the next release. Lead time: after v0.5 ships.

**Design.** Steps:
1. Read `docs/spec/nip66.md#layer-2`, `#expiration` and `#upstream`.
2. The planner drafts the text of the upstream change and its description in a comment here; the owner edits it.
3. The owner opens the pull request from the owner's fork, with the v0.5 release and the NIP-66 format page of the documentation site as the implementation.
4. The owner closes pull request 2241 there with a link to the new one.
5. The owner answers here with both links.

Out of scope: any change to the BigBrotr format; review changes (they enter as a plan pull request in a later stage, by `docs/spec/nip66.md#adoption`).

**Acceptance**
- [ ] A comment of the owner on this issue with the link of the new pull request, whose diff changes only the three points of `docs/spec/nip66.md#upstream`.
- [ ] `gh pr view 2241 -R nostr-protocol/nips --json state -q .state` prints `CLOSED`.
