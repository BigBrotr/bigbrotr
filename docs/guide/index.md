# Documents

These documents describe one version of BigBrotr: the version in the label at the top of each page. The
reference pages are generated from the binary of that version when the site is built, so they always match it.

- [Command line](reference/commands.md): every command and its flags.
- [Configuration keys](reference/configuration.md): every key of `bigbrotr.toml`, its type, its default and the
  services that a change restarts.
- [Alerts](alerts.md): every alert, when it fires and what to do first.
- [Metrics](reference/metrics.md): every metric that the roles export.
- [JSON documents](reference/schemas.md): the JSON Schema of the `--json` output of each command.
- [Data dictionary](reference/dictionary.md): the meaning of every field of these documents and of every column of the SQL views.
- [Questions and views](sql-questions.md): which `bb.*` view answers which question, and how fast.
- [SQL recipes](sql-recipes.md): questions answered with the `bb.*` views, each one run in a test.
- [Reference analyses](reference-analyses.md): eight queries that give the same rows on a record and on its export.
- [Bring your own data](bring-your-own-data.md): import events that another program collected, with the relays that gave
  them; the DuckDB lines run in a test.
- [Ask with an AI agent (MCP)](mcp.md): the ClickHouse MCP server, connected as the read-only user.

## Which version you run

The binary prints its version, and the JSON Schema of each document it prints with `--json`:

<!-- test: docs -->
```sh
bigbrotr --version
bigbrotr schema json status
```

The documents of the version in development are at `docs/dev/`; each release has its own folder, `docs/X.Y/`.
