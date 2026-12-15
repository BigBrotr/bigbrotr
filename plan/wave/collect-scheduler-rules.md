Title: The scheduler decides the relay asked for each wanted body, when an id is missing, and the actors that a registry change stops, as pure functions
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect

**Goal.** `collect::scheduler` holds two rules of #584 as pure functions: which relay is asked next for each wanted body and when an id is `missing`, and which actors a registry change ends.

**Context.** The part of #584 that needs no other lane; #collect-scheduler-runs applies it. Same form as `plan` of #575. Not here: the floor of refused windows (`plan::left` of plan PR #1358).
- Body fetch: `docs/spec/collect.md#nip77`: the announcer first; after a failure, the holder with the fewest bytes served in 24 h; an id leaves `wanted` after 3 failed attempts; the session ends when its last id is fetched or has failed 3 times; `unserved` keeps the first 100.
- Registry: `docs/spec/collect.md#relays`.

**Design.** `scheduler/fetch.rs`: from the open ids of a session, their holders (relays with a `wanted` row of the id), bytes served, attempts and the relays already asked, the next requests (at most 500 ids, one relay each) and the ids that become `missing`. One count per id:
- A failed attempt counts on the id; at 3 it is `missing`.
- Attempt 1 asks the session's announcer; each later one the holder not yet asked for the id with the fewest bytes served, ties by relay id; when each was asked, the one asked fewest times. So a sole announcer is asked 3 times.
- An id in `unsent` of `Fetched` (#net-fetch-end-pieces) counts nothing and waits for the same relay.

`scheduler/registry.rs`: from the running actors and a registry snapshot, the actors to stop. Out of scope: reads, writes, sockets.

**Acceptance**
- [ ] `fetch::order_and_missing`: a proptest against a model, 1 to 5 holders per id (1 and 2 often), failures at each step: the order of the rule; each id is `missing` after exactly 3 failed attempts, also with 1 holder; `unserved` holds the first 100
- [ ] `fetch::unsent_counts_nothing`: an id reported `unsent` keeps its attempts and is asked again from the same relay; a sole holder's id after 10 `unsent` and 3 `missed` reports is `missing` only at the third `missed`
- [ ] `fetch::requests_bounded`: 1,200 open ids of one relay give requests of at most 500 ids, one relay each, and no id is in two open requests
- [ ] `registry::change_stops`: each of `blocked`, `dormant` and `alias` stops the actor and ends its open sessions `interrupted` at the instant read; `active` keeps it
