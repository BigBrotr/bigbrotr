Title: Owner: the held-out scripts call import <path>, with no form word
Type: Task
Labels: needs-owner
Milestone: v0.4

**Goal.** The three scripts of `tests/acceptance/` that import an export folder call `bigbrotr import <path>`.

**Context.** `docs/spec/cli.md#import` (one command; the form comes from the path), `docs/EXIT.md` (the rows of v0.4 and v1.0 that these scripts judge). No old form stays as a second one (`DECISIONS.md`, "One name for one thing on the command line"), so `import export <dir>` exits 2 from the merge of #v04-data-io-import-export-paths. On 2026-12-22 the scripts hold it in `v0.4-export.sh` (lines 4 and 122), `v0.4-roundtrip.sh` (lines 18, 163 and 164) and `v1.0-import.sh` (lines 4, 12, 26, 64 and 88). `tests/acceptance/` is the owner's.

**Design.** One owner pull request, after the merge of that issue; until then these scripts fail, and none runs in the build phase:

```
cd tests/acceptance
sed -i 's/import export /import /g; s/`import export`/`import`/g' v0.4-export.sh v0.4-roundtrip.sh v1.0-import.sh
```

Read each changed line once: `import export export-a` becomes `import export-a`, `import export size-export` becomes `import size-export`, and the two failure texts become `import failed` and `import exited`.

**Acceptance**
- [ ] `git grep -n "import export" -- tests/acceptance` finds nothing, and `sh -n` passes on each of the three scripts
