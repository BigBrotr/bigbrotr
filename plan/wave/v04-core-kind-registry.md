Title: config/kinds.tsv is the one list of kinds: core::kinds gives each kind its name, NIP, family and marks, and the encrypted group and the restricted set are read from it
Type: Feature
Labels: critical
Milestone: v0.4
Lane: core, deploy, app, collect

**Goal.** One shipped file names the kinds, and the code holds the encrypted and the restricted set nowhere else: every surface can print a kind with its name, NIP and family, and the storage group `encrypted` and the `restricted` set come from the same lines.

**Context.** `docs/spec/data.md#kind-registry` (the fields, the rule "one list", the test), `docs/spec/config.md#encrypted`, `docs/spec/collect.md#restricted`. Lists today: `core::policy::RESTRICTED` and the encrypted list of `crates/core/src/policy.rs`; `ENCRYPTED` in `crates/bigbrotr/src/config/kinds.rs`; a copy in the tests of `crates/bigbrotr/src/collect/scheduler/samples.rs`. The seed list is shipped the same way (`config/`, lane deploy).

**Design.** `config/kinds.tsv`: one line per kind or closed range, tab-separated `kind`, `name`, `nip`, `family`, `marks`, with every kind of the event kinds table of the NIPs repository at the date of the pull request, and the marks of the two specification tables. `core::kinds` embeds the file (`include_str!`), parses it once and gives `name`, `nip`, `family`, `is_encrypted`, `is_restricted` and the two sets; a single kind wins over a range. `core::policy` and the configuration of the app take the sets from it and lose their arrays; `core::policy` keeps the names and the types of its public items, so its other users (`crates/store/src/coverage.rs`, `crates/replay/src/loadtest/feed.rs`) do not change. The copy in the tests of `crates/bigbrotr/src/collect/scheduler/samples.rs` (lane collect) reads the set from `core::kinds`. Ordinary edges: an unknown kind, the kinds 0 and 65535, a range of one kind, an empty `nip`. A line that does not parse fails the build of the test, never a run. Out of scope: the table `kinds` (#v04-schema-questions); the document of the kind registry (q-109) and the pages that print a name: the issue of the document is in the plan of the HTTP API (plan pull request #2292), not in this plan.

**Acceptance**
- [ ] `kinds::file_parses`: every line has five fields, a family of the closed list and marks of the two words; no kind is named by two single lines; a single line wins over a range that holds it
- [ ] `kinds::one_list`: the `encrypted` lines equal the table of `docs/spec/config.md#encrypted`, the `restricted` lines equal 4, 78, 1059 and 30078, and no code outside `core::kinds` and the tests holds the encrypted or the restricted set as a list of its own (the three lists of the Context are gone)
- [ ] `kinds::unknown_is_other`: a kind with no line has the family `other`, an empty NIP and name, and no mark
- [ ] `policy::sets_from_registry`: the level of a kind under `encrypted = "lean"` and the restricted answer of the presence rule are the same as before for every kind of both sets (the existing tests of both pass on the sets of the file)
