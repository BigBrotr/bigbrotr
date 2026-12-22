Title: One table says which keys each role reads: a role starts from those keys alone, and one function gives the file and the hash of each role
Type: Feature
Labels: critical
Milestone: v0.3
Lane: app, collect, store-ops

**Goal.** The code says which keys each role reads: a role starts from those alone, and one function gives its file and hash.

**Context.** `docs/spec/config.md#reload` (the table, "The start of a role", "The hash of a role"). Today each role takes the whole parsed file (`crates/bigbrotr/src/config/mod.rs`). `Target::parse` reads the credentials of an `s3://` target (`crates/store/src/ops/backup/target.rs`).

**Design.** One table in the code, key to services: the last column of the table of `config.md#reload`. `config::role_file(&Config, service)` gives the bytes of a file: the keys of the service that are not at their default, in table order. `config::for_role(file, service)` reads a role file or a whole `bigbrotr.toml` and gives the keys of the service, every other one at its default; a check across keys runs only when the rows of the service name every key of it. Every role and `migrate` start from it. `config::role_hash` is SHA-256 over those bytes, the backup target as parsed (`Target` gains a form that reads no credential; a refused line is the word `refused`), `BIGBROTR_INSTANCE` and the names of the optional secret files of the service. Out of scope: the files and mounts (#v03-deploy-role-files), `status` (#v03-app-config-applied), serve (v0.6).

**Acceptance**
- [ ] `config::role_files_follow_the_table`: each key that the parser accepts has a row of the table, and the table in the code equals it (a service marked "from vX.Y" from that release); a changed key changes the file of the services of its row and of no other, a changed comment none
- [ ] `config::role_starts_from_its_keys`: with every key at a value that is not its default, each role starts from the value of the file for each key of its rows and the default for every other, from its own file and from the whole file; the file of the census has no `memory`, and collect with none exits 2
- [ ] `config::role_file_is_a_fixpoint`: the file of each service, read by `for_role` and written again, has the same bytes, also with 200 listed relays and with no key set
- [ ] `config::role_hash_inputs`: a changed `BIGBROTR_INSTANCE` changes the hash of maintain alone, a changed backup target that of `migrate` and maintain, an added `notify_url` that of maintain; two targets that differ only in a password inside the endpoint give one hash
- [ ] A role with no file at its path exits 2 and logs `not started; run: bigbrotr config env && docker compose up -d`
