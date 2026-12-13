Title: Study: what decides a bot path with no event to compare, and a bot path below a parent path
Type: Task
Milestone: v1.0
Depends on: #948

**Goal.** One `DECISIONS.md` row says what the alias test does with a path on a catch-all endpoint that gives no event to compare, and whether step 1 runs on the parent path of the candidate.

**Context.** `docs/spec/census.md#alias-measured` and `#open`; the records of #948 in `/work/scratch/studies/alias/run` (`gates/alias/run --report`). 114 catch-all endpoints give `CLOSED` or fewer than 10 events on every known alias pair. They hold 2,874 of the 16,346 clearnet bot URLs of the test corpus, and these stay relays. 51 of the 114 are haven endpoints: there the inbox and the outbox, two relays, give one `CLOSED` prefix. 11 endpoints refuse the random path at the root and answer on bot paths below a parent path; where they hold events, step 3 says alias.

Options, no event to compare:
- A: these paths stay relays; a relay count prints the address count beside it (`DECISIONS.md`).
- B: on a catch-all endpoint, alias when the path, the reference and the random path give equal access answers and one NIP-11 `doc_norm`.

Options, parent path:
- C: step 1 at the root only.
- D: step 1 on `<parent>/bb-<16 hex>`, kept per endpoint and parent path.

**Design.** A step of the kept probe `gates/alias/run` (lane `gates`, its own PR) and one `tools/longrun` job, on these 125 endpoints only, twice, 1 h apart:

1. Per pair: the NIP-11 document of the path, of the reference and of a random path, as `doc_norm` (`docs/spec/census.md#alias-test`, step 2), with the access answers of step 3.
2. Per parent path: step 1 on `<parent>/bb-<16 hex>`.

The run keeps the pace that `DECISIONS.md` sets for a probe of live relays when it starts. Known answers as in #948. Depth: `scale` medium; no literature.

Threshold: B when it calls no known separate pair an alias in either run and decides half or more of the known alias pairs; else A. D when the random path below the parent gets a valid answer on 9 or more of the 11 endpoints in both runs; else C.

Out of scope: AUTH with a key of the installation; Tor; the numbers of step 3.

**Acceptance**
- [ ] A comment of at most one page (options table, measured numbers) and a draft PR "Plan decision: alias paths with no event" with the `DECISIONS.md` row
