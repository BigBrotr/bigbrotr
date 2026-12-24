# Backup

With a [backup target](setup.md#backup), BigBrotr makes a backup every day and proves a part of the newest one every
day. You do nothing. The hour is `quiet_hour` in `bigbrotr.toml`: 03:00 of your time when you did not change it.
`./bigbrotr status` says how old the newest is, and when it was last proven. The alert `BackupLate` comes after 26 hours
without a backup, and when a part of it had no proof for 33 days.

## Look at the backups

<!-- test: run:install -->
```sh
./bigbrotr backup list
```

```text
BACKUP            TAG        WRITTEN  CHECK
2027-05-16T0911Z  —           612 MB  damaged: events March 2026
2027-05-15T0911Z  pre-0.5.0   604 MB  proven in part: 12 of 126
```

It reads the target alone, so it says the same on any machine. `proven`: every part passed its last proof. `proven in part`:
some did, and nothing is known against the others. `damaged`: a part failed its proof, or a file of it is gone.
`not proven yet`: no part has a proof. `unreadable`: its `BACKUP.json` is damaged, or of another version, and only the others
can be restored. Under the one to take is the command that restores it: mostly the newest, also with a damaged month,
because a restore takes that month from an older backup.

A backup is complete by itself for a restore, but it copies only what changed: the months that are the same are shared with
the backups before it. So a daily backup is small, and the first is as large as the data.

## What a backup holds

| In it | Not in it |
|---|---|
| every event, with the relays that had it and when it was first seen | the secrets and the keys |
| the relays, their checks and their history | the lookup tables: they are built again after a restore |
| `bigbrotr.toml` and your lines of `.env`, as the last `config env` read them | `secrets/`, `compose.override.yaml`, `local/` |

**The key.** `secrets/identity_key` is the name of the installation, and no backup has it. Copy it once to a place that is
not this host, and that only you can read. Not to the disk of the backups: who takes that disk then has both. Here a USB
stick, which you then take away:

<!-- test: run:install -->
```sh
install -m 600 secrets/identity_key /mnt/stick/identity_key
```

## How long backups stay

35 days, and three stay longer: the newest one at any age, the newest that an upgrade made, and the newest with a tag of
yours. Before a risky change, make one with a tag:

<!-- test: run:install -->
```sh
./bigbrotr backup run --tag before-change
```

What you delete with `prune` leaves the backups 35 days after it left the disk. Whole months leave the disk at once, the
rest when the daily work has written its month again. A tagged backup has it until a newer one takes its place, and the
last proven one while the proof of a newer one is late.

## Prove one now

<!-- test: run:install -->
```sh
./bigbrotr backup verify
```

It reads every file of some parts of the newest backup against its checksum, restores them into an empty place, compares
every row count and checks ids and signatures. The daily run does the same, so that every part has its turn once in 30 days.
`--all` proves the whole backup now. A proof needs room on the disk for the part: `./bigbrotr status backup` names a part
that waits for it.

A failed proof names the part and the file that is damaged. The next backup, or `./bigbrotr backup run` now, writes that part
new and whole. Your data is not touched. What a restore does with a damaged part: [Restore](restore.md#damaged).
