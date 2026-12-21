Title: Close v1.0: every long proof counted by the paths of its row
Type: Task
Labels: needs-owner
Milestone: v1.0
Locks: plan
Depends on: #915, owner-target-disks, #523, #524, #526, #922, #784, #916, #927, #928, #944, run-72h, run-7d, run-audit, run-density, run-multimonth, run-restore, run-import, run-scale, #925, seeds-refresh, run-smallmem, run-upgrade, #948, #949, #950, #951, #952, #953, #954, #955, #956, #957, owner-proof-paths, owner-proof-verdict

Replaces: #958

**Goal.** v1.0 is released: every row of `docs/EXIT.md#v1.0` passes on the code of the tag, the record path has its reviews, the logical model and the physical layout are frozen, and `v1.0.0` is tagged with its artefact and release notes.

**Context.** `docs/EXIT.md#v1.0` (18 rows; row 13 is #944) and `docs/EXIT.md#early-proofs` (the owner, 2026-12-20): each long proof ran as soon as its code was in `dev` and counts on the tag when no file of the paths of its row changed since the commit of its `Proof:` line; no proof must run on the final build; a live check counts by its kept verdict ("Verdicts"). `docs/spec/code.md#review-rule`. `docs/spec/product.md#what`: v1.0 is the first release that keeps data. `.github/ISSUE_TEMPLATE/close.md` (the steps). The comments of #958 (known doubts of the held-out scripts). Code size at v0.10: about 76,950 lines (estimate).

**Design.** The close pass of the playbook, then the steps of the template. A proof whose check of the early proofs fails runs again before the tag, and only it. The release notes have four sections: what it does, how to install, what was measured on the target disks (#owner-target-disks), what is not done (each `later` issue). Out of scope: work after v1.0.

**Acceptance**
- [ ] No other issue of v1.0 is open; each `later` issue names its fate in a comment
- [ ] `tests/acceptance/run v1.0` passes on the candidate; the run's `Close report:` gives each EXIT row with its result and, for each long proof, the commit of its `Proof:` line, the empty output of the check of the early proofs to the candidate, and its judge (a kept verdict or the live stack)
- [ ] Row 13: each record-path mechanism has an accepted `Record review:` comment with no record-path commit after its `Head:` (#944)
- [ ] The close pass and `tools/gate full` pass on the candidate; the run's `Close report:` gives code size against about 76,950 lines, with the test lines per crate
- [ ] The run ran the product from the artefact of the commit of `main` (`dev` promoted); the report says how and gives the owner's commands
- [ ] The owner read the report and `git diff --stat v0.10.0..<that commit> -- tests/acceptance .claude tools .github`, then ran its commands: tag `v1.0.0` on that commit, pushed, the release with notes, `compose.yaml`, `SHA256SUMS` and the artefact; the milestone and this issue are closed
