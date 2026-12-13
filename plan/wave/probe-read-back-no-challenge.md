Title: A probe read-back with no AUTH challenge is anonymous and is judged by the write alone within 2 s
Type: Task
Milestone: v0.5
Lane: census
Depends on: replay-no-read-challenge, #738

**Goal.** On a relay that lists NIP-42 and sends no `AUTH` challenge on the read-back connection, `stored` and `retained` are judged as anonymous reads at most 2 s after the relay's first answer, and `probe::read_back_authenticated` proves it on the second replay relay of its row.

**Context.** `docs/spec/census.md#write-probe`, "Read-backs": the sentence "A relay that sends no `AUTH` challenge on the read-back connection …". The test: its row in `docs/spec/census.md#exit-tests`. #738 builds the probe and the first relay of that test (`AuthorOnly`, which always sends a challenge); its Design has no rule for a missing challenge. Two wrong builds pass that relay: one waits for the challenge until the answer timeout and stores `skip` `dependency`; one counts the missing challenge as a refused AUTH and stores `skip` `not-applicable` after a write without AUTH. Measured (`DECISIONS.md`, the study of #953): 22 of the 33 live relays that list NIP-42 and took the write without AUTH sent none. The second relay is #replay-no-read-challenge.

**Design.** In `census::probe`, on a read-back that the rule wants authenticated and on whose connection no challenge has come: an answer with the event is `ok` at once. After an answer without the event the probe waits for a challenge at most 2 s on the injected clock: for `stored`, the 2 s before its repeat; `retained` has no repeat and waits the same time. With no challenge by then the read-back is anonymous: `fail` `missing` after a write without AUTH, `skip` `not-applicable` after an `after-auth` write. The probe sends no `AUTH` frame without a challenge. Out of scope: what the probe does when a challenge comes (#738); the replay mode.

**Acceptance**
- [ ] `probe::read_back_authenticated`, the form (`Open`, `serve: true`): the `stored` and `retained` rows are `ok`
- [ ] `probe::read_back_authenticated`, the form (`Open`, `serve: false`): `write` is `ok` without `after-auth`; `stored` and `retained` are `fail` `missing`, never `skip`
- [ ] `probe::read_back_authenticated`, the form (`AfterAuth`, `serve: false`): `write` is `ok` with `after-auth`; `stored` and `retained` are `skip` `not-applicable`
- [ ] In the three forms, on the fake clock, each `stored` and `retained` row is written at most 2 s after the relay's first answer to its read-back, and the replay log holds no `AUTH` frame of the probe on a read-back connection
- [ ] Part of `docs/EXIT.md#v0.5` row 4: `probe::read_back_authenticated` passes with both relays in `tools/gate full`
