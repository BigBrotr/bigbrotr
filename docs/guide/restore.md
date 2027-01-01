# Restore

A restore fills **empty** databases from a backup. It never joins an installation that has data, so nothing that you have can
be damaged by it.

It brings back everything up to the end of the day before the backup, and what the backup saw of its own day. What came after
it, the relays give again, with a new time as the first sighting.

## On a new host { #new-host }

You need the backup target and [your copies of the keys](backup.md#what-a-backup-holds). They are in no backup, and a setting
that needs one which is not there stops `config env`. Mount the disk of the backup, or have the key of the object store at
hand. Take the image of the version that made the backup, or a newer one. Then make the folder, with each key in its place.
`init --restore` asks nothing, because the backup has the answers:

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

Then restore. `./bigbrotr` starts the two databases for it, and nothing else. It shows which nights are there, reads every file
of the one to take, and says how much it loads and how much room the disk has. It asks for the night before it writes:

<!-- test: run:restore -->
```sh
./bigbrotr restore
```

For an earlier night, add `--to 2027-05-10`. When more than one installation is at the target, it lists them, and `--of` names
the one to take.

Now the settings are in place. When this host has less memory than the old one, change `memory` in `bigbrotr.toml`, then
`./bigbrotr config env`. Start everything:

<!-- test: run:restore -->
```sh
docker compose up -d
./bigbrotr backup
```

The events come back in the background, the newest month last, and a stop loses nothing: it goes on with the next file.
`backup` says how far it is, and a large record takes hours. Until the end nothing new is collected, and what the pages show is
only a part.

From then on this installation saves itself to the same target, in a folder of its own, with everything in the first night. The
folder of the old one stays until you delete it.

### What no backup has

The files `notify_url` and `heartbeat_url`: write them again ([Set up](setup.md#notify)). The tokens that you made for others
are gone too: [make new ones](public.md#token). Your old lines of `.env` are beside the small tables at the target.

If the installation published its measurements (NIP-66) or its ranking (NIP-85), that is off after a restore, so that two
installations never publish under one name. Turn it on again in `bigbrotr.toml` when the old host is gone.

### What you removed

What you deleted with `prune` stays deleted, also when you go back to a night before it: it goes again while the events come
back.

## Rehearse it once { #rehearsal }

`backup check` says whether the files are good. It cannot know whether *you* can restore them. So try it once on another
computer, and again after each change of a key or of the backup target. Do the steps of [On a new host](#new-host) up to the
question of `./bigbrotr restore`, and leave the old installation running:

- `./bigbrotr key show` prints the `npub` of the key that you kept: it is the one of your installation.
- `./bigbrotr restore` opens the target with the credentials that you kept, and says whether the disk has the room.

Then Ctrl-C and `docker compose down`. It takes some minutes, brings no data back and changes nothing at the target.

## When a file of the backup is damaged { #damaged }

Every file is compared with its checksum before it is loaded, and a damaged one never passes for a whole one. An older good copy
takes its place where there is one. Else what it had is missing, and `restore` and the log of maintain name it:

- a damaged night: the night before it comes back;
- a damaged day or month: the relays are asked for that time again, and until then an answer about it is "unknown", never "not
  seen". What relays deleted since does not come back.

When the target itself goes away, the restore waits for it and goes on.

## Back to the version before { #rollback }

An upgrade keeps the old `compose.yaml` and makes a backup first. To go back, restore that night into a new folder for the data
on the same host. The data of now stays where it is until you delete it. Do it before the next night: once the new version has
saved itself, the old one can refuse what it finds.

1. `docker compose down`
2. `mv compose.yaml.0.1.0 compose.yaml`, with the version that you had. Take back what you changed in `bigbrotr.toml` after
   the upgrade: the old version refuses a key that it does not know.
3. In a new data folder, start the two databases and restore:

<!-- test: run:install -->
```sh
docker compose down
sed -i 's|^BIGBROTR_DATA=.*|BIGBROTR_DATA=./data-rollback|' .env
./bigbrotr config env
docker compose up -d --wait clickhouse postgres
./bigbrotr restore
```

4. Start everything, and look how far the restore is:

<!-- test: run:install -->
```sh
docker compose up -d
./bigbrotr backup
```

The `bigbrotr.toml` of the backup is beside yours, as `bigbrotr.toml.restored`: use it when yours has changed since.

This needs space for a second copy of the data. Without it, name a folder on another disk in `BIGBROTR_DATA`. Delete the
old data folder only after `backup` names no restore and `doctor` finds no problem.
