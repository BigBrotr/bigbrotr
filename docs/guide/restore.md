# Restore

A restore fills **empty** databases from a backup. It never joins an installation that has data, so nothing that you have can
be damaged by it.

It brings back everything up to the end of the day before the backup, and what the backup saw of its own day. What came after
it, the relays give again, with a new time as the first sighting. What you removed since stays away.

## On a new host { #new-host }

You need the backup target and [your copies of the keys](backup.md#what-a-backup-holds). They are in no backup, and a setting
that needs one which is not there stops `apply`. Mount the disk of the backup, or have the key of the object store at
hand. Take the image of the version that made the backup, or a newer one. Then make the folder, with each key in its place.
`init --restore` asks nothing, because the backup has the answers:

<!-- test: run:restore -->
```sh
mkdir -p bigbrotr/secrets && cd bigbrotr
install -m 600 /mnt/stick/*_key secrets/
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/run/bigbrotr" -v /mnt/usb:/mnt/usb -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init --restore file:///mnt/usb/bigbrotr-backups
```

A file of `key_file` whose name does not end with `_key` needs a line of its own.

When you are root on this host, type `chown -R 65532:65532 .` now, and [the same for each file](setup.md#root) that you
add to `secrets/`.

For an object store, write `secrets/backup_credentials` now ([The backup target](setup.md#backup)). To put the data on
another disk, add `--data /mnt/big/bigbrotr-data` and `-v /mnt/big:/mnt/big`. Give here each other setting that has to differ on
this host: when it has less memory than the old one, `--set machine.memory=8GB`.

Then restore. `./bigbrotr` starts the two databases for it, and nothing else. It shows which nights are there, and says how many of
the events of the old installation the one to take has, how much it loads and how much room the disk has. It asks for the night
before it writes:

<!-- test: run:restore -->
```sh
./bigbrotr restore
```

For an earlier night, add `--to 2027-05-10`. When more than one installation is at the target, it lists them, and `--of` names
the one to take.

Now `bigbrotr.toml` has the settings of the old host. What you gave to `init --restore` stays, and `data` and `project` are
always those of this host. Then start everything:

<!-- test: run:restore -->
```sh
./bigbrotr apply
./bigbrotr backup
```

The events come back in the background, the newest month last, and a stop loses nothing: it goes on with the next file.
`backup` says how far it is, and at the end how many events came back of those that the old installation had. A large record takes
hours. Until the end nothing new is collected, and what the pages show is only a part.

From then on this installation saves itself to the same target, in a folder of its own, with everything in the first night. The
folder of the old one stays until you delete it, and the old host can go on saving there: neither writes over the other. For
another target, add `--backup` to `init`.

### What no backup has

The files `notify_url` and `heartbeat_url`: write them again ([Set up](setup.md#notify)). The tokens that you made for others
are gone too: [make new ones](public.md#token).

If the installation published its measurements (NIP-66) or its ranking (NIP-85), that is off after a restore, so that two
installations never publish under one name. Turn it on again in `bigbrotr.toml` when the old host is gone. When it is gone
already, `--set monitor.publish=true` or `--set rank.publish=true` with `init --restore` keeps it on.

### What you removed

What you took out with `remove` stays away, also when you go back to a night before it: it goes again while the events come
back.

## When one disk of the two databases is lost { #one-disk }

The two databases are one record: each has the numbers that the other one means. So when the folder of one of them is empty or is
another one, as after a disk that died or was not mounted, `migrate` refuses, nothing of BigBrotr starts, and nothing is written
into the empty one. `docker compose logs migrate` names the one that was lost.

- The disk is only not mounted: mount it, then `./bigbrotr apply`.
- It is gone: bring the record back in a new folder, as [on a new host](#new-host). The old folder can stay until you have seen that
  all is there.

## Rehearse it once { #rehearsal }

`backup check` says whether the files are good. It cannot know whether *you* can restore them. So try it once on another
computer, and again after each change of a key or of the backup target. Do the steps of [On a new host](#new-host) up to the
question of `./bigbrotr restore`, and leave the old installation running:

- `./bigbrotr key` prints the `npub` of the key that you kept: it is the one of your installation.
- `./bigbrotr restore` opens the target with the credentials that you kept, and says whether the disk has the room.

Then Ctrl-C and `docker compose down`. It takes some minutes, brings no data back and changes nothing at the target.

## When a file of the backup is damaged { #damaged }

Every file is compared with its checksum before it is loaded, and a damaged one never passes for a whole one. A good copy of the
same rows takes its place where there is one. Else what it had is missing, and all the rest comes back:

- a damaged night: the night before it comes back, and `restore` says so;
- a file of a day or a month that is damaged or gone: the relays are asked for that time again, and until then a copy of that
  time is "not checked". What the relays deleted since does not come back.

`restore` reads the files of the days and months only when it loads them, so it does not name such a file when it asks. Two things
name it:

- before: `./bigbrotr backup check` on the old installation. `./bigbrotr backup now` there saves these files again. Without that
  installation `restore` names them too, as `damaged`, once a check has found them.
- after: `docker compose logs maintain | grep damaged`, when `./bigbrotr backup` shows no restore any more.

When the target itself goes away, the restore waits for it and goes on.

## Back to the version before { #rollback }

An upgrade makes a backup first. To go back, restore it with the version before, into a new folder beside this one. The folder of
now, with its data, stays as it is until you delete it. Do it before the next night: once the new version has saved itself, the
old one can refuse what it finds.

In the folder of now, stop everything. Then make the new folder, with the same secrets, by the image of the version that you had:

<!-- test: run:install -->
```sh
docker compose down
mkdir ../bigbrotr-before && cd ../bigbrotr-before
cp -a ../bigbrotr/secrets .
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/run/bigbrotr" -v /mnt/usb:/mnt/usb -w /run/bigbrotr \
  ghcr.io/bigbrotr/bigbrotr:0.1.0 init --restore file:///mnt/usb/bigbrotr-backups
```

The target is `to` under `[backup]` in the `bigbrotr.toml` of now. This needs space for a second copy of the data: to put it on
another disk, add what [On a new host](#new-host) says.

Then restore the night of the upgrade, and start:

<!-- test: run:install -->
```sh
./bigbrotr restore
./bigbrotr apply
./bigbrotr backup
```

A `compose.override.yaml` and the folder `local/` are in no backup. When you have them, copy them now and not before, as the
services that they name are there only after `apply`. Then type `docker compose up -d`.

All else is as on a new host. Delete the folder of the new version, with its data, only after `backup` names no restore and
`doctor` finds no problem.
