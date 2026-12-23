Title: The outbox check expects only what a relay still has to hold: the current version, not deleted, not expired
Type: Bug
Labels: correctness, critical
Milestone: v0.4
Lane: serve, core
Feature: read commands

**Goal.** `seen` and `expected` of the author document count only events that the relay still has to hold.

**Context.** `crates/query/sql/outbox.sql` (#701) counts every stored version, and every deleted or expired event. Reproduction: five versions of a kind 0 and one note in the window, a session of R over it, the newest version and the note seen on R: 2 of 6; right is 2 of 2. The rule that holds: `docs/spec/api.md#outbox-counted`. Not the SQL of `statistics.md#removal-causes`: it differs in four points (coordinates for every kind, a kind 5 deletes a kind 5, a version without a winner stays, vanish by canonical URL only). The marks of `bb.event` fit, but for a vanish with a list.

**Design.** A filter before the first test of the statement: no new key or reason. `current` and `deletion` are read by their keys and join `TABLES` of `crates/query/src/author.rs`, so `complete_to` waits for them. The comments of `NoEvents`, `expected` (`crates/core/src/doc/author.rs`) and `since` (`doc/stats/relay.rs`) take the words of `api.md`. Out of scope: #702, #815.

**Acceptance** (real engines, `crates/query/tests/author.rs`; counts by hand)
- [ ] `author::expected_is_the_current_version`: the reproduction gives 2 of 2, and 1 of 2 where R has only an older version; two `d` values count apart; a version dated two days after its arrival does not count; a new list and a new profile on one day: as in the cases
- [ ] `author::deleted_and_expired_leave_both_numbers`: an event named by `e`, one by `a` and an expired one, each seen on R, are out; these stay: one newer than the `a` request, one named by another author, one with `expiration` 0, a kind 1 under an `a` of `1:<pubkey>:`, and the kind 5 itself (relays go on publishing it, NIP-09), also when a kind 5 names it; a deleted current version brings no older one back; an author with only expired events has 0, 0, `null`, `no_events`
- [ ] `author::vanish_counts_by_its_relays`: `ALL_RELAYS` holds on every relay, a list only on its relays, also by an alias address, no `relay` tag on none; a later note stays; the request itself counts nowhere (a relay may keep it, NIP-62), nor, where it holds, does a kind 5 from before it
- [ ] `outbox_share_direct` and `author::a_miss_is_an_absence` pass with the new events of `statistics.md#claim-tests` in the fixture; a version of a pruned month still reads `removed`
- [ ] `author::cut_waits_for_current_and_deletion`: either table a day behind: `complete_to` is its day
