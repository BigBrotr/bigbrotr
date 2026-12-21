Title: Owner: each long-proof check that reads a live stack keeps its verdict for a later close, and each run loop ends with its RUN_START
Type: Task
Labels: needs-owner
Milestone: v0.3
Depends on: owner-proof-keep

**Goal.** A long proof judged on its commit C counts at a later close with its stack gone, by its kept verdict (`docs/EXIT.md#early-proofs`, "Verdicts"); a stopped run writes nothing more.

**Context.** The checks of v1.0 rows 1 to 4, 9 to 12, 15, 17 and 18 read live containers and engines, which the next run or a new staging build takes away. The functions: #owner-proof-lib, #owner-proof-keep. The seed check of row 10: #owner-proof-seeds. A close stops a run by `rm -f <its folder>/RUN_START` (#close-stop); today a `start` loop runs on to its old end, and row 18 writes no `RUN_START` (the reviews of PR #1965). The drill of row 9: #owner-proof-own-stack.

**Design.** Each script of these rows:
- its `start` mode calls `proof_clear` on its folder before it writes `RUN_START`; row 18 writes one too (into `/work/staging/run-import`, before the import);
- it calls `proof_kept` first, before it reads `RUN_START`, with REC and the words of its row: REC is empty for its own run (rows 1 to 3, 11, 12 and 17); for rows 4, 9, 15 and 18, `rec=$(proof_7d) || exit 1`;
- it writes its output to a file and calls `proof_keep` at its end with that file and the record it read: the `RUN_START` of its folder, or REC (`v1.0-restore.sh`, `v1.0-upgrade-busy.sh` and `v1.0-import.sh` change folder: in a subshell at the checkout).

Each `start` mode that loops (v1.0 rows 1, 2, 17 and 18, v0.10 row 8) loops only while `run_alive "$RUN_LOG" <the RUN_START it wrote>`, and then stops every process it started (the `psql` watch, the oracle listen, the import of row 18):

```sh
run_alive() { [ -n "$2" ] && [ "$(cat "$1/RUN_START" 2> /dev/null)" = "$2" ]; }  # RUN T0: the run of T0 still holds its stack
```

**Acceptance**
- [ ] Each script of rows 1 to 4, 9, 11, 12, 15, 17 and 18 calls `proof_kept` and `proof_keep`; each `start` mode calls `proof_clear` and writes `RUN_START`, and each that loops calls `run_alive` in its loop
- [ ] `tests/acceptance/run --self-test` passes with cases: `run_alive` holds for the value written, and fails after the file is removed or written again, and for an empty value with no file
- [ ] The same self-test, with a fake import that sleeps: the `start` mode of row 18 ends within one sample after its `RUN_START` is removed, and the fake import no longer runs
