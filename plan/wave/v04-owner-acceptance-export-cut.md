Title: Owner: the held-out scripts of the export wait for the closed insert day of the cut
Type: Task
Labels: needs-owner
Milestone: v0.4
Depends on: #712

**Goal.** The two scripts of `docs/EXIT.md#v0.4` rows 3 and 4 export only a closed insert day, and row 4 checks what `export` answers before one exists.

**Context.** `docs/spec/data.md#export` ("The cut": the last insert day that is closed and whose statistics job has ended; with none, `export` exits 2, names the first day that can be exported and leaves no folder), `docs/EXIT.md#v0.4` rows 3 and 4. `tests/acceptance/` is the owner's. On 2026-12-22 both scripts export right after 10 minutes of collect and the stop of collect: `v0.4-export.sh` lines 45 to 50, `v0.4-roundtrip.sh` at the end of its step 3. On that day no insert day is closed, so both would fail at the export.

**Design.** One owner pull request, with the one of #v04-owner-acceptance-export-names.
- `v0.4-export.sh` takes the start window of the round trip (22:20 to 23:15 UTC; outside it, exit 1 at once with the window). After the stop of collect it runs `export` once and passes only when the command exits 2 and the target folder does not exist. Then it waits until the UTC day has ended and every `derived` row of A has state ok and its done day at that day, as step 6 of `v0.4-roundtrip.sh` waits; then the two exports and the import as today.
- `v0.4-roundtrip.sh` waits the same way before its export, and `T` is the first second after `cut.as_of`. Its step 6 then waits on B for the relay map only, and A06 and A07 run on A and in DuckDB on the folder: about 2 h in all, and its header says so.

**Acceptance**
- [ ] `v0.4-export.sh` fails when the export before the closed day exits 0 or leaves a folder, and passes on the head of #712 inside its window
- [ ] `v0.4-roundtrip.sh` runs no `export` before the insert day of A's collect is closed, and passes on the head of #712
- [ ] `sh -n` passes on both scripts, and each header names its window and its wall time as `docs/EXIT.md#v0.4` does
