# Restore

A restore writes a backup into **empty** databases. It never merges into an installation that has data, so nothing that you
have can be damaged by it.

It brings back everything up to the hour of the backup. What came after it, the relays give again, with a new time as the
first sighting. What you deleted with `prune` after the backup is there again: run the same `prune` again.

## On a new host { #new-host }

You need the backup target and the copy of `identity_key`. Mount the disk of the backup, or have the key of the object
store at hand. Then write a new installation that names the target:

<!-- test: run:restore -->
```sh
mkdir bigbrotr && cd bigbrotr
docker run --rm --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$PWD:/work" -w /work \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init --yes --relays seeds:20 --backup file:///mnt/usb/bigbrotr-backups
install -m 600 /mnt/usb/identity_key secrets/identity_key
```

The answers do not matter: the backup has the real `bigbrotr.toml`. For an object store, write
`secrets/backup_credentials` now ([The backup target](setup.md#backup)). To put the data on another disk, add
`--data /mnt/big/bigbrotr-data` and `-v /mnt/big:/mnt/big`.

Start only the two databases, and choose a backup:

<!-- test: run:restore -->
```sh
./bigbrotr config env
docker compose up -d --wait clickhouse postgres
./bigbrotr backup list
```

Then restore, by the id of the list or by a tag. The dry run shows the plan. The real one asks for the id, or takes it from
`--confirm`:

<!-- test: run:restore -->
```sh
./bigbrotr restore before-change --dry-run
./bigbrotr restore before-change
```

A large record takes hours, and a restore that is stopped starts again at zero: run it in `tmux`. At its end it prints the
last steps:

<!-- test: run:restore -->
```sh
mv bigbrotr.toml.restored bigbrotr.toml
./bigbrotr config env && docker compose up -d
./bigbrotr doctor
```

`doctor` proves the result: the record is whole. It can warn that lookup tables are being built. Until they are ready, a
search that finds nothing says "index incomplete", never "not found".

If the installation published its measurements (NIP-66) or its ranking (NIP-85), that is off after a restore, so that two
installations never publish under one name. Turn it on again in `bigbrotr.toml` when the old host is gone.

## Back to the version before { #rollback }

An upgrade keeps the old `compose.yaml` and makes a backup with the tag `pre-<version>`. To go back, restore that backup
into a new folder on the same host. The data of now stays where it is until you delete it.

1. `docker compose down`
2. `mv compose.yaml.0.1.0 compose.yaml`, with the version that you had.
3. In a new data folder, start the two databases and restore. Here for a backup with the tag `before-change`; after an
   upgrade the tag is `pre-` and the new version:

<!-- test: run:install -->
```sh
docker compose down
sed -i 's|^BIGBROTR_DATA=.*|BIGBROTR_DATA=./data-rollback|' .env
./bigbrotr config env
docker compose up -d --wait clickhouse postgres
./bigbrotr restore before-change
```

4. Start everything, and prove it:

<!-- test: run:install -->
```sh
docker compose up -d
./bigbrotr doctor
```

The `bigbrotr.toml` of the backup is beside yours, as `bigbrotr.toml.restored`: use it when yours has changed since.

This needs space for a second copy of the data. Without it, name a folder on another disk in `BIGBROTR_DATA`. Delete the
old data folder only after `doctor` says that the record is whole.
