# Upgrade

`./bigbrotr upgrade` with no version names the next release and changes nothing. Read the notes of that release first: they
name what changes for you.

> **Before 1.0.0 an installation is for trying BigBrotr.** A later build may need new databases. It says so, writes nothing
> and never guesses: from 1.0.0 on, an upgrade keeps your data.

## The steps

1. `./bigbrotr upgrade 0.2.0`, with the version that you want. It gets the new `compose.yaml`, checks it, makes a backup with
   the tag `pre-0.2.0`, and keeps the old file as `compose.yaml.0.1.0`. The installation runs on as before.
2. The rest is what it prints at its end:

<!-- test: run:install -->
```sh
./bigbrotr config env
./bigbrotr migrate --dry-run
docker compose up -d
./bigbrotr doctor
```

`config env` runs in the new version. It writes what this version needs, and names a key of `bigbrotr.toml` that it does not
know. `migrate --dry-run` is there to read: which changes the databases get, and how long each takes. `docker compose up -d`
makes the change. The old roles end their work first, so the start can take some minutes. `doctor` proves the result.

With no [backup target](setup.md#backup) there is no way back, and `upgrade` asks you to confirm that.

## When it goes wrong

- `docker compose up -d` stops at `migrate`, with roles that still hold the schema: a long backup was running. The old
  roles go on. Type the same command again some minutes later.
- `migrate` says that another build made this database: the data is of a version from which no way leads here. Nothing was
  written. [Go back](restore.md#rollback), or start with an empty data folder.
- Anything else: [back to the version before](restore.md#rollback). The data of the old version is in the backup, and the
  data folder of the new one stays until you delete it.
