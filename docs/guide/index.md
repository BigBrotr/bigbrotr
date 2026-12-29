# Documents

BigBrotr finds Nostr relays, checks them, and keeps the public events that they serve, with where and when each one was
seen. You run it on your own host, and you ask it.

There is no release yet. The image `ghcr.io/bigbrotr/bigbrotr:0.1.0` of these pages comes with the first one, `0.1.0`. Until
then, [build it from the source](source.md).

**New here?** [What it needs and what it costs](requirements.md), then [try it small](try.md) in 10 minutes, or
[install it](install.md) to keep.

| You want to | Page |
|---|---|
| get the first answers | [First answers](answers.md) |
| have a backup, and a message when something is wrong | [Set up backup and alerts](setup.md) |
| change what is collected, stop and start, read a log | [Operate](operate.md) |
| know what a message or an error wants from you | [When something goes wrong](problems.md) |
| make room, or move the data | [The disk](disk.md) |
| go to a new version, or back | [Upgrade](upgrade.md), [Restore](restore.md) |
| run what somebody else installed | [Take over an installation](handover.md) |
| leave | [Remove an installation](remove.md) |

You run a relay, and BigBrotr is in its log: [For relay operators](https://bigbrotr.com/operators).

## Ask the record

- [Has a relay this event?](presence.md) and [How many relays could have had it?](coverage.md): what an answer proves.
- [The ranking and the numbers beside it](ranking.md): who is close to the keys that you choose, and who followed whom.
- [Ask over HTTP](http.md): what the pages show as JSON for a program, page by page and as it arrives.
- [Questions and views](sql-questions.md): which `bb.*` view answers which question, and how fast.
- [SQL recipes](sql-recipes.md): questions answered with the `bb.*` views, on the installation and on an export folder.
- [Reference analyses](reference-analyses.md): eight queries that give the same rows on a record and on its export.
- [The follow graph](graph.md): the follows and their history as files for a graph tool or DuckDB.
- [Bring your own data](bring-your-own-data.md): import events that another program collected, with the relays that gave
  them.
- [Ask with an AI agent (MCP)](mcp.md): the ClickHouse MCP server, connected as the read-only user.

## Use a number

- [How it is counted](methods.md): one block for each question of `./bigbrotr stats`.
- [What one installation cannot know](not-known.md): how far any answer goes.
- [How to cite](cite.md): the line that lets somebody else check a number or a folder.

## Share it

- [Open it to others](public.md): a tunnel, a token for a person, or everybody on the internet with HTTPS.
- [How relays are found and checked](census.md): what is tested, and how to publish it (NIP-66).
- [Use it as your NIP-85 provider](provider.md): the ranking in your Nostr client.
- [What it sends and serves](outbound.md): everything that leaves the host, and the setting of each.

## Look something up

- [Command line](reference/commands.md): every command and its flags.
- [Terminal screens](reference/screens.md): what each command prints.
- [Configuration keys](reference/configuration.md): every key of `bigbrotr.toml`, its type, its default and the
  services that a change restarts.
- [Alerts](alerts.md): every alert, when it fires and what to do first.
- [Metrics](reference/metrics.md): every metric that the roles export.
- [HTTP API](reference/api.md): every address, what it takes and one answer.
- [JSON documents](reference/schemas.md): the JSON Schema of the `--json` output of each command.
- [API changes](reference/changes.md): what the API and the documents have, changed or lost since the version before.
- [Data dictionary](reference/dictionary.md): the meaning of every field of these documents and of every column of the
  SQL views.

## Which version you run

These documents describe one version: the one in the label at the top of each page. The reference pages come from the
binary of that version, so they always match it. The binary prints its version, and the JSON Schema of each document it
prints with `--json`:

<!-- test: docs -->
```sh
bigbrotr --version
bigbrotr schema json status
```

The documents of the version in development are at `docs/dev/`; each release has its own folder, `docs/X.Y/`.
