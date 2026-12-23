Title: config check prints each key that changes against what a role runs, with the old value, its effect on stored rows, and the prune command of what the file no longer collects
Type: Feature
Milestone: v0.3
Lane: app
Depends on: #2415, #2416

**Goal.** Before a change is applied the operator sees what it does: to each role, to new events, and to the rows already stored.

**Context.** `docs/spec/config.md#config-check` (the item "for each change against what runs"; the second example), `#change-level` (the effect of a level change), `#reload` ("The files stay": `deploy/roles/<service>.<hash>.toml`, which no command deletes). #2415 names the roles that do not run the file and prints the `apply` line, and leaves the change block out; #2416 gives the text its shape; `config_loaded` of a status row names the file that its role runs.

**Design.** `config::changes(new, running) -> Vec<Change>`, pure: for each role that #2415 names, its file from `config_loaded`, read with the same parser, a missing key as its default. Each changed key gives one `Change` with the old and the new value, the roles, and its origin; two roles that run different old values give one line each. The effect lines come from the key and the two levels, by the table of `#change-level`. A kind that the new file no longer collects has the `prune` command with the count and the bytes of its stored rows, from the plan of `prune --dry-run` (one path). `--json` holds the list as `changes`. A role file that is missing or does not parse: the role is named, with no old value. Values print inert. PostgreSQL down: no role is compared, and the text says so. Out of scope: the lines of `refetch` (#747) and of the tables that a raise rebuilds (v0.4).

**Acceptance**
- [ ] `check::change_block_renders`: the document of the second example of `docs/spec/config.md#config-check`, without its `refetch` and rebuild lines, renders line by line in 80 columns
- [ ] `check::changes_of_levels`: a raise, a lowering, `skip`, and a removed rule give the words of each row of `#change-level`
- [ ] `check::changes_per_role` (real engines): collect and census run different old values of `new_connections_per_second`: one line for each; a changed `[census] canary` names census only; a comment or the order of the keys gives no line
- [ ] `check::no_longer_collected` (real engines): with stored events of a kind that the file now skips, the line has the test's own count of them and a `prune` command that runs as printed with `--dry-run`
- [ ] `check::role_file_missing`: with the file of a role gone, or PostgreSQL stopped, the check prints what it knows, says what it did not compare, and exits 0
