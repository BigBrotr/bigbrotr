Title: The outbox check expects only what a relay still has to hold: the current version, not deleted, not expired
Type: Bug
Labels: correctness, critical
Milestone: v0.4
Lane: serve, core
Feature: read commands

**Goal.** `seen` and `expected` of the author document count only events that the relay still has to hold, so that a correct relay does not read "2 of 6".

**Context.** `crates/query/sql/outbox.sql` (#701) counts every stored version of a replaceable or addressable event, and every deleted or expired event. Relays drop these by the NIPs, so each reads as a miss. Reproduction: five versions of a kind 0 and one note in the window, a session of R over all of it, a sighting on R of the newest version and of the note: 2 of 6; right is 2 of 2. Rule, cases, reason, limits: `docs/spec/api.md#outbox-counted`; `DECISIONS.md`, "Expected on a relay". The same joins in SQL: `docs/spec/statistics.md#removal-causes`.

**Design.** A filter before the first test of the statement, as for a restricted kind: no key and no reason of the document is new. It reads `current` and `deletion` by their keys; both join `TABLES` of `crates/query/src/author.rs`, so `complete_to` waits for them. The comments of `OutboxReason::NoEvents` and `expected` in `crates/core/src/doc/author.rs` take the new words. Out of scope: the text of `bigbrotr author` (#702), the page (#815).

**Acceptance** (real engines, `crates/query/tests/author.rs`; each count by hand from the rows of the test)
- [ ] `author::expected_is_the_current_version`: the reproduction gives 2 of 2, and 1 of 2 where R has only an older version; two `d` values of one kind count apart; a version dated two days after its arrival does not count; a new list and a new profile on one day count as in the cases
- [ ] `author::deleted_and_expired_leave_both_numbers`: an event named by `e`, one by `a` and an expired one, each seen on R, are in neither number; one newer than the `a` request, one that another author named, one with `expiration` 0 and the kind 5 itself stay; a deleted current version brings no older one back; an author with only such events has 0, 0, `null`, `no_events`
- [ ] `author::vanish_counts_by_its_relays`: `ALL_RELAYS` holds on every relay, a list only on its relays, also by an alias address, a request with no `relay` tag on none; a later note stays; the request itself counts nowhere
- [ ] `outbox_share_direct` and `author::a_miss_is_an_absence` pass with the three new events of `docs/spec/statistics.md#claim-tests` in the fixture, and a version of a pruned month still reads `removed`
- [ ] `author::cut_waits_for_current_and_deletion`: with either table a day behind the others, `complete_to` is its day
