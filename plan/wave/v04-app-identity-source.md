Title: An installation names itself: [identity] name and licence at v0.4, and config env writes the npub into .env
Type: Feature
Milestone: v0.4
Lane: app, deploy
Depends on: v04-core-statistics-document-names

**Goal.** A number and an export folder can say which installation made them.

**Context.** `docs/spec/api.md#cut` ("The cut names its source"), `docs/spec/config.md#identity` (the keys `name` and `licence`, the Release line, `BIGBROTR_IDENTITY_NPUB`), `#tables`, `docs/spec/deploy.md#compose` (the marked block of `.env` and its stale check). Today `[identity]` is a table of v0.5 (`LATER_TABLES` in `crates/bigbrotr/src/config/mod.rs`), and the identity key file is mounted only into the roles that sign. `init` makes the key from v0.3, `config env` at an upgrade; a restore copies a kept key in and then runs `config env` (`docs/spec/deploy.md#restore`, step 5).

**Design.** `[identity]` is read from v0.4: `name` (at most 64 characters) and `licence` (one SPDX identifier of the list in the binary); `contact` and `nip05` stay keys of v0.5, with the error that names it. `config env` is the one writer of `BIGBROTR_IDENTITY_NPUB`: at each run it writes the public part of `secrets/identity_key` inside the marked block, and no line with no key file; `init`, `key new identity` and `key import identity` run it. The public part is an input of the stale check. The Compose files pass the variable to the `cli` service. `config::source()` gives `{name, npub}`: `[identity] name` or `null`, never `BIGBROTR_INSTANCE`; the variable or `null`. The same pull request adds `# licence = ""` to the example of `config.md#example-default` and the line of the variable to the `.env` block of `docs/spec/deploy.md`, with their tests. Ordinary cases: no `[identity]` table; a name and no key file; a key file that is no key (exit 2, the block is not written). Out of scope: the documents that carry the source (#702 passes it to the query core); the manifest (#v04-io-manifest-dataset); serve.

**Acceptance**
- [ ] `config::identity_keys_of_v04`: `config check` takes `[identity] name` and `licence`, refuses a `licence` that is no SPDX identifier, and refuses `contact` with the error that names v0.5
- [ ] `config_env::writes_identity_npub`: after `init`, after `key new identity` and after `key import identity` the line `BIGBROTR_IDENTITY_NPUB` is inside the marked block and equals the npub of the key file; after another key file is copied in, `config check` says that the generated files are stale until `config env` runs, and then the line is the npub of that file; no line of `.env` outside the block changes
- [ ] `config::source_of_the_installation`: `config::source()` gives the name and the variable; with no `[identity]` table and no variable both are `null`; with `BIGBROTR_INSTANCE` set and no name, `name` is `null`
