# Restore

A restore writes a backup into **empty** databases. It never merges into an installation that has data, so nothing that you
have can be damaged by it.

It brings back everything up to the hour of the backup. What came after it, the relays give again, with a new time as the
first sighting. What you deleted or lowered with `prune` after the backup is there again: run the same `prune` again.

## On a new host { #new-host }

**Stop the old installation first**, when it still runs: `docker compose down` in its folder. For a trial of a
restore, let it run. You need no copy of the backups for it: a restore only reads them.

You need the backup target and [your copies of the keys](backup.md#what-a-backup-holds). They are in no backup, and a setting that needs
one which is not there stops `config env`. Mount the disk of the backup, or have the key of the object store at hand. Take the
image of the version that made the backup: another version can refuse it, names the right one, and writes nothing. Then make the folder, with each key in its place. `init --restore` asks nothing, because the backup has the
answers:

<!-- test: run:restore -->
```sh
mkdir -p bigbrotr/secrets && cd bigbrotr
install -m 600 /mnt/stick/*_key secrets/
docker run --rm --user "$(id -u):$(id -g)" -e TZ="$(date +%z)" -v "$PWD:/run/bigbrotr" -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init --restore file:///mnt/usb/bigbrotr-backups
```

A file of `key_file` whose name does not end with `_key` needs a line of its own.

When you are root on this host, type `chown -R 65532:65532 .` now, and [the same for each file](setup.md#root) that you
add to `secrets/`.

For an object store, write `secrets/backup_credentials` now ([The backup target](setup.md#backup)). To put the data on
another disk, add `--data /mnt/big/bigbrotr-data` and `-v /mnt/big:/mnt/big`.

Choose a backup. `./bigbrotr` starts the two databases for it, and nothing else:

<!-- test: run:restore -->
```sh
./bigbrotr backup list
```

The list marks the one to take: the last one made. When it says that backups are later than the clock of this host, look at
`date -u` first: a clock that is behind also gives a wrong date to what this host collects.

Then restore, by the id of the list or by a tag. The dry run shows the plan, with each month that lacks a file and the room
on the disk: a restore needs the size of the backup and 1.1 times its largest month, and with less it is refused before
anything is written. PostgreSQL is not in that sum: on the same disk, leave a few GB more for it. The real restore asks
for the id, or takes it from `--confirm`:

<!-- test: run:restore -->
```sh
./bigbrotr restore before-change --dry-run
./bigbrotr restore before-change
```

A large record takes hours, and a restore that is stopped starts again at zero: run it in `tmux`. At its end the
`bigbrotr.toml` of the backup is in its place. When this host has less memory than the old one, change `memory` in it now,
then `./bigbrotr config env`. Start everything, and prove it:

<!-- test: run:restore -->
```sh
docker compose up -d
./bigbrotr doctor
```

`doctor` proves the result: `No check found a problem`, with a warning while the lookup tables are built, and later `The
record is whole`. Until they are ready, a search that finds nothing says that it cannot answer, never "not found".

### The backups are off { #take-over }

This host makes **no backup** yet: the old installation can still run, and only you know it. `./bigbrotr status` says `backup
off` until you choose. When the old one is gone for good, take its target over. The backups there are then the ones of this
installation, and there is one every day again:

<!-- test: run:restore -->
```sh
./bigbrotr backup run --take-over
```

When the old one goes on, give this one [a target of its own](setup.md#backup).

### What no backup has

The files `notify_url` and `heartbeat_url`: write them again ([Set up](setup.md#notify)). The tokens that you made for others
are gone too: [make new ones](public.md#token). Your old lines of `.env` are in the file `backups/<id>/config/env` of the
target.

If the installation published its measurements (NIP-66) or its ranking (NIP-85), that is off after a restore, so that two
installations never publish under one name. Turn it on again in `bigbrotr.toml` when the old host is gone.

## Rehearse it once { #rehearsal }

`backup verify` proves the data of your backups every day. It cannot know whether *you* can restore them. So try it once on
another computer, and again after each change of a key or of the backup target. Do the steps of
[On a new host](#new-host) up to the dry run, and leave the old installation running:

- `./bigbrotr key show` prints the `npub` of the key that you kept: it is the one of your installation.
- `./bigbrotr backup list` opens the target with the credentials that you kept.
- `./bigbrotr restore <id> --dry-run` says whether the disk of that computer has the room.

Then `docker compose down`. It takes some minutes, brings no data back and changes nothing at the target. A whole restore
needs a disk with about 1.3 times the size of the backup free, and the free space that BigBrotr always keeps. When you have
no second disk of that size, the rehearsal is still worth its minutes.

## When a part of the backup is damaged { #damaged }

A restore reads every file before it brings it back. A damaged month costs that month and no other: the restore ends with exit
code 3, and its first lines name it. An older backup stands in its place when it has the month whole:

```text
✗ backup 2027-05-16T0911Z is restored, with 1 damaged month; next:
damaged     events March 2026 · as in the backup 2027-05-15T0911Z
```

Else the month is empty:

```text
damaged     sightings March 2026 · empty: no older backup has it whole
```

You do nothing for it: the relays are asked for that month again, and until then an answer about it is "unknown", never "not
seen". What relays deleted since does not come back.

A few tables have no month, such as the list of relays. With one of them damaged the restore stops, leaves nothing of the
backup in the databases, and names the command that restores the newest older backup.

## Back to the version before { #rollback }

An upgrade keeps the old `compose.yaml` and makes a backup with the tag `pre-<version>`. To go back, restore that backup
into a new folder on the same host. The data of now stays where it is until you delete it.

1. `docker compose down`
2. `mv compose.yaml.0.1.0 compose.yaml`, with the version that you had. Take back what you changed in `bigbrotr.toml` after
   the upgrade: the old version refuses a key that it does not know.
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

5. The backups are off after this restore too. When you stay on this version, turn them on:

<!-- test: run:install -->
```sh
./bigbrotr backup run --take-over
```

This needs space for a second copy of the data. Without it, name a folder on another disk in `BIGBROTR_DATA`. Delete the
old data folder only after `doctor` finds no problem.
