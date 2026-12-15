Title: The scheduler decides the relay asked for each wanted body, when an id has failed, and the actors that a registry change stops, as pure functions
Type: Task
Labels: critical
Milestone: v0.2
Lane: collect

**Goal.** `collect::scheduler` holds two rules as pure functions: the body fetch (the relay asked next, the failed ids, the end of the session), and the actors that a registry change ends.

**Context.** The part of #584 with no other lane; #collect-scheduler-runs applies it. Not here: the floor of refused windows (#1415). Body fetch: `docs/spec/collect.md#nip77` (the order, 3 attempts). `#sessions`: `refused` only for a refusal or a host pause (`#backoff`, rule 3).

**Design.** `scheduler/fetch.rs`: from the open ids of a session, their holders (relays with a `wanted` row of the id), bytes served, attempts and the relays already asked, the next requests (at most 500 ids, one relay each), the failed ids, and the end of the session. One count per id:
- A `missed` id of `Fetched` (#net-fetch-end-pieces) is a failed attempt; at 3 it has failed: reported once, for `Tally::failed` (`collect-neg-unserved`, PR #1424), the only `missing` count.
- A session first asks its own relay for an id; then the holder not yet asked with the fewest bytes served in 24 h, ties by relay id; then the one asked fewest times. So a sole announcer is asked 3 times.
- An `unsent` id counts nothing and ends the session, after its open requests: `refused` if `Fetched.refused`, else `interrupted`. No new request, so no id waits for a relay that cannot be asked. Open ids keep their counts.

`scheduler/registry.rs` (`#relays`): from the running actors and a registry snapshot, the actors to stop.

**Acceptance**
- [ ] `fetch::order_and_missing`: a proptest against a model, 1 to 5 holders per id (1 and 2 often), a `missed` or `unsent` report at each step: the order of the rule; each id is reported failed once, at its third failed attempt, also with 1 holder; no request after an `unsent`
- [ ] `fetch::unsent_ends_session`: one `unsent` id ends the session, `refused` or `interrupted` by the flag, once each open request has its `Fetched`, also with holders not yet asked, and changes no count; a sole holder's id, after 10 sessions ended by `unsent`, has failed only at the third `missed`
- [ ] `fetch::requests_bounded`: 1,200 open ids of one relay give requests of at most 500 ids, one relay each, and no id is in two open requests
- [ ] `registry::change_stops`: each of `blocked`, `dormant` and `alias` stops the actor and ends its open sessions `interrupted` at the instant read; `active` keeps it
