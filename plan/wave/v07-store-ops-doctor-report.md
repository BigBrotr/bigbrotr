Title: doctor --report prints one document for a bug report, with no secret and no relay URL
Type: Feature
Labels: critical
Milestone: v0.7
Lane: store-ops, app
Locks: process
Depends on: #2410

**Goal.** An operator attaches one file to an issue, and it holds what a maintainer asks for first.

**Context.** `docs/spec/cli.md#doctor` (`doctor --report`: the document `bigbrotr.report/1`, what it holds and never holds, the line about the logs). The support path of today is "open an issue and attach `bigbrotr doctor --json`" (`cli.md#doctor`, `docs/spec/deploy.md#power-loss`), and a maintainer then asks for `status --json`, `config check --json` and the versions. The `cli` container has no Docker socket, so it cannot read the logs.

**Design.** `doctor --report` runs the checks of `doctor` and adds, in one document on stdout: `doctor`, `status`, `status census` and `config check` as their own documents, and `versions` (the binary with its commit, both engines, both schema numbers). Before it prints, one function strips what must not leave the host: every relay URL in all four documents becomes a count or `relay <number>` (the list of `config check`; `value` and `fix` of an alert), and no field holds a secret, a target URL or the address of an engine with its password. The last line on stderr is `add the logs: docker compose logs --since 1h --no-color > logs.txt`. The exit code is that of `doctor`. The schema of `bigbrotr.report/1` is committed, as for each settled document. `.github/ISSUE_TEMPLATE/` gains a form for an operator that asks for this file and the logs (lock `process`). Out of scope: an upload, a log reader.

**Acceptance**
- [ ] `doctor::report_holds_four_documents` (real engines): `doctor --report` validates against `schema json report`, and its `doctor`, `status`, `status census` and `config check` parts equal the documents of the four commands at the same instant, but the relay list
- [ ] `doctor::report_has_no_secret`: with markers in every secret file, in both target URLs, in the engine passwords and in the URL of a relay for which `ListedRelayDown` fires, no byte of a marker is in the report
- [ ] `doctor::report_with_a_problem`: `doctor --report` with a problem exits 3 and still prints the whole document
- [ ] `process::operator_issue_form`: `.github/ISSUE_TEMPLATE/operator.md` exists and names `bigbrotr doctor --report > report.json`
