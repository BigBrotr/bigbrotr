Title: schema config and schema alerts print every key and every alert rule from the code
Type: Feature
Milestone: v0.3
Lane: app
Depends on: v03-app-role-keys

**Goal.** The two references that an operator opens most cannot differ from the binary: they are its output.

**Context.** `docs/spec/cli.md#command-tree` and `#short-commands` (`schema config`, `schema alerts`: what each prints). `schema metrics` and `schema docs` are the model (`crates/bigbrotr/src/main.rs`, `Command::Schema`; `metrics::markdown`). The keys of `bigbrotr.toml` are the tables of `docs/spec/config.md#tables` and the types of `crates/bigbrotr/src/config/`; the rules are `RULES` of `crates/bigbrotr/src/alerts/`, each with its severity, what it says, its fix and its anchor (`docs/spec/flow.md#alerts`). The roles that restart for a key are the table of #v03-app-role-keys.

**Design.** `schema config` prints one Markdown table per table of the file: key, type, unit, default, first release, roles that restart. The rows come from one static description that the parser of the file also reads, so a key that the parser accepts and the table lacks fails a test. `schema alerts` prints one row per rule and per warning: name, severity, condition, what it says, fix, anchor; the cells are the fields of `RULES`, and the condition is the sentence of the rule. `--json` of each prints the same rows as a document (`bigbrotr.config_keys/1`, `bigbrotr.alert_rules/1`: each is named after the list it holds). The pages of `docs/guide/` for keys and alerts are these outputs. Out of scope: the examples of the configuration file, a rule editor.

**Acceptance**
- [ ] `schema::config_lists_every_key`: every key that the parser of `bigbrotr.toml` accepts in this build is one row with its type, unit and default, and no row names a key that the parser refuses; the defaults equal `docs/spec/config.md#defaults`
- [ ] `schema::alerts_lists_every_rule`: one row per rule and warning of `RULES`, each cell equal to its field; the names equal the rows of `docs/spec/flow.md#alerts` that this build has
- [ ] `schema::references_as_documents`: `schema config --json` and `schema alerts --json` validate against the schemas of `bigbrotr.config_keys/1` and `bigbrotr.alert_rules/1`
- [ ] `schema::unknown_reference_exits_2`: `bigbrotr schema nope` exits 2 and names the six references
