# Upgrade

`./bigbrotr upgrade` with no version names the next release and changes nothing. Read the notes of that release first: they
name what changes for you.

> **Before 1.0.0 an installation is for trying BigBrotr.** A later build may need new databases. It says so, writes nothing
> and never guesses: from 1.0.0 on, an upgrade keeps your data. Its backups may have a new form too. Then it does not read
> the older ones, which only the version that made them restores, and the first backup after the upgrade copies everything
> again. Make that one at once, with `./bigbrotr backup run`, and keep the `compose.yaml` of the old version until it is
> whole. Both are at the target for the [days that backups stay](backup.md), so it needs room for two copies of your data.

## The steps

1. `./bigbrotr upgrade 0.2.0`, with the version that you want. It gets the new `compose.yaml`, checks it, makes a backup
   with the tag `pre-0.2.0`, and keeps the old file as `compose.yaml.0.1.0`. Then `config env` runs in the new version: it
   writes what this version needs, and names a key of `bigbrotr.toml` that it does not know. The installation runs on as
   before.
2. Did you start a `./bigbrotr rebuild` or a `./bigbrotr prune` that still runs? Let it end first: beside it the next step can
   stop, and then no relay is read until you type it again. `docker compose --profile cli top cli` shows such a command, and
   nothing when none runs.
3. The rest is what `upgrade` prints at its end:

<!-- test: run:install -->
```sh
./bigbrotr migrate --dry-run
docker compose up -d
./bigbrotr doctor
```

`migrate --dry-run` is there to read: which changes the databases get, and how long each takes. `docker compose up -d`
makes the change. The old roles end their work first, so the start can take some minutes. `doctor` proves the result.

With no [backup target](setup.md#backup) there is no way back, and `upgrade` asks you to confirm that.

## What an upgrade keeps before 1.0.0

| `migrate --dry-run` shows | Your data |
|---|---|
| nothing, or `ch views` | everything stays |
| `ch access` | everything stays; ClickHouse starts again, with the users and the rights of this version |
| `ch statistics` | everything stays; the numbers of the tables that it names are counted again from your events, and their pages say so until it is done |
| an error that names another build | nothing goes to the new version: see below |

## When it goes wrong

- `docker compose up -d` stops at `migrate`, with roles that still hold the schema: a long backup was running. Type the same
  command again some minutes later: no relay is read until it passes.
- `docker compose up -d` stops at `migrate`, because a rebuild or a prune writes the statistics: let that command end, or end it
  with Ctrl-C, then type `docker compose up -d` again. Nothing was changed, but no relay is read until then, and nothing starts
  by itself.
- `status` says `SchemaBehind`: `migrate` did not run, or it stopped in the middle. Type `docker compose up -d` again; no event
  is lost.
- A command or a role ends with `clickhouse started without the users and rights of this build`: `config env` or the start after it
  did not run. Type `./bigbrotr config env && docker compose up -d`; nothing was changed.
- `migrate` is refused with `other columns in tables of the statistics`: you removed old months with `prune` or `keep`, and
  their numbers do not fit this version. Nothing was changed. Go on with the old version, or give these numbers up with the
  command that `migrate` prints and upgrade again.
- `migrate` says that another build made this database: no way leads from your data to this version. Nothing was written, so
  the old version can go on with the same data folder. Compare the lines `image:` of `clickhouse` and `postgres` in
  `compose.yaml.0.1.0` and `compose.yaml`:
  - Both are the same: `mv compose.yaml.0.1.0 compose.yaml`, then `./bigbrotr config env && docker compose up -d`.
  - One is not: the newer database has opened your data, so [go back with the backup](restore.md#rollback).

  To run the new version all the same, give it an empty data folder. It cannot read the old one.
- Anything else: [back to the version before](restore.md#rollback). The data of the old version is in the backup, and the
  data folder of the new one stays until you delete it.
