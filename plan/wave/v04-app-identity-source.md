Title: An installation names itself: [identity] name and licence at v0.4, the npub in .env, and every cut carries its source
Type: Feature
Milestone: v0.4
Lane: app, deploy
Depends on: v04-core-statistics-document-names

**Goal.** A number and an export folder say which installation made them, so that two observatories that give two numbers for one question are told apart in a citation.

**Context.** `docs/spec/api.md#cut` ("The cut names its source"), `docs/spec/config.md#identity` (the keys `name` and `licence`, the Release line, `BIGBROTR_IDENTITY_NPUB`), `#tables`, `docs/spec/data.md#export` (`source`, `licence`). Today `[identity]` is a table of v0.5 (`LATER_TABLES` in `crates/bigbrotr/src/config/mod.rs`: a key in it is an error that names the release), the identity key file is mounted only into the roles that sign (`docs/spec/security.md#secrets`), and no document names its installation. `init` makes the key from v0.3.

**Design.** `[identity]` is read from v0.4: `name` (at most 64 characters) and `licence` (one SPDX identifier, checked against the list that the binary holds); `contact` and `nip05` stay keys of v0.5 and give the error that names the release. `init`, `key new identity` and `key import identity` write the public part of the key into `.env` as `BIGBROTR_IDENTITY_NPUB`; `config env` keeps the line, and the Compose files pass it to the `cli` service. `config::source()` gives `{name, npub}`: `[identity] name` or `null`, never `BIGBROTR_INSTANCE`; the variable or `null`. The read commands pass it to the query core, which puts it into every `Cut`. The same pull request adds `# licence = ""` to the example of `config.md#example-default` and the line of the variable to the `.env` block of `docs/spec/deploy.md`, with the tests that read them. Ordinary cases: no `[identity]` table; a name and no key file (an installation made before v0.3); a new key (`key new identity` replaces the line). Out of scope: the manifest (#v04-io-manifest-dataset); serve.

**Acceptance**
- [ ] `config::identity_keys_of_v04`: `config check` takes `[identity] name` and `licence`, refuses a `licence` that is no SPDX identifier, and refuses `contact` with the error that names v0.5
- [ ] `init::writes_identity_npub`: after `init`, after `key new identity` and after `key import identity`, the line `BIGBROTR_IDENTITY_NPUB` of `.env` equals the npub of the key file, and `config env` leaves it
- [ ] `stats::cite_names_its_source` (real engines): the `cite` of `stats events` starts with the name and the `npub`; with no name with the `npub`; with neither with `unnamed installation`, and `cut.source` has both keys `null`
- [ ] `config::install_folder_name_stays`: with `BIGBROTR_INSTANCE` set and no `[identity] name`, no `--json` document of a read command holds the value of `BIGBROTR_INSTANCE`
