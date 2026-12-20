# Documents

These documents describe one version of BigBrotr: the version in the label at the top of each page. The
reference pages are generated from the binary of that version when the site is built, so they always match it.

- [Command line](reference/commands.md): every command and its flags.
- [Configuration keys](reference/configuration.md): every key of `bigbrotr.toml`, its value and where it comes from.
- [Metrics](reference/metrics.md): every metric that the roles export.
- [JSON documents](reference/schemas.md): the JSON Schema of the `--json` output of each command.
- [SQL recipes](sql-recipes.md): questions answered with the `bb.*` views, each one run in a test.

## Which version you run

The binary prints its version, and the JSON Schema of each document it prints with `--json`:

<!-- test: docs -->
```sh
bigbrotr --version
bigbrotr schema json status
```

The documents of the version in development are at `docs/dev/`; each release has its own folder, `docs/X.Y/`.
