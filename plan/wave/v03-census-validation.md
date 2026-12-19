Title: A seed or operator URL enters the registry only after validation steps 1 to 3, and the census writes each attempt on the session of its lock
Type: Feature
Milestone: v0.3
Lane: census
Depends on: v03-census-checks, #557, v03-store-census-reads, v03-store-census-writes

Replaces: #635

**Goal.** A seed or operator URL stays a `candidate` until validation steps 1 to 3 pass and then becomes an `active` relay with health `unknown`; five failed attempts make it `expired`.

**Context.** The work of #635, with its store doors named. In `docs/spec/census.md`: `#validation` (steps 1 to 3, step 4 at v0.5; a refused attempt does not count; the ladder +0, +10 min, +1 h, +1 d, +7 d; the census makes every attempt after the first one of `relay add`), `#sources` (`seed` at the first start and after an upgrade; `operator`), `#seeds-first`, `#registry-writes`. `docs/spec/config.md#which-relays`. The attempt is `net::validate` (#631).

**Design.** `census::validate::attempt(&Coordination, &Candidate) -> Outcome` (pass, fail with reason, refused until) reads its host's pause and counts with `Coordination::url_host`, counts its dial with `count_url`, writes a refusal's pause with `pause_url`, nothing else; it serves the census loop and `relay add`, whose first attempt the CLI writes with `Coordination::relay_added` (#v03-app-relay-cmds). The census takes the due candidates from `Store::due_candidates`, decides the next step of the ladder or `expired`, and writes each outcome with `CensusLock::validated`: a pass enters the relay with its `validated` log row, a refusal `next_attempt_at` = the pause end. Seeds come from the shipped `config/seeds.txt` through one parser that also reads the header, and enter with `CensusLock::seed`, whose `job` row `discover:seed` keeps the release. Out of scope: discovery and step 4 (v0.5), the seed content (#651), the CLI text.

**Acceptance**
- [ ] `validate::steps_one_to_three`: replay relays answering `EOSE` or an `AUTH` challenge become `active` · `unknown` with a `validated` log row; a `NOTICE` only, a forged event or no upgrade leaves a candidate with its `last_reason`
- [ ] `validate::attempt_ladder`: a failing candidate is tried at +0, +10 min, +1 h, +1 d and +7 d (injected clock), then `expired`; a candidate that `relay add` made `waiting` again is tried by the census from +10 min; an HTTP 429 attempt does not count and is retried after the host pause
- [ ] `validate::seeds_once_per_release`: a fixture seed list enters with `discovered_source = seed` at the first start; a second start of the same release inserts nothing; a URL already in `relay` or `candidate` is skipped
- [ ] `validate::blocked_meanwhile`: a candidate that the test blocks during its attempt stays a `blocked` relay after the pass, with no `validated` row
- [ ] Part of `docs/EXIT.md#v0.3` row 1: the registry of the run is built through this validation
