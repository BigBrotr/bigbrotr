# Backup

With a [backup target](setup.md#backup), BigBrotr makes a backup every day and proves a part of the newest one every
day. You do nothing. The hour is `quiet_hour` in `bigbrotr.toml`: 03:00 of your time when you did not change it. A backup
that is due while a long job runs waits for its end, until one hour after `quiet_hour` at most; then it goes between two
steps of that job. It does not wait for a job that stands still itself, under a disk guard or behind a late live.
`./bigbrotr status` says how old the newest is, and when it was last proven. The alert `BackupLate` comes after 26 hours
without a backup, and when a part of it had no proof for 33 days. A backup that began in time and moves is not late,
however long it takes; one that gave no sign for 30 minutes is. A new try after a failed one does not end the alert: a
backup that is done does.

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
`not proven yet`: no part has a proof. `unreadable`: its `BACKUP.json` is damaged, or of another version, and this version
restores only the others. The daily backups go on, and `doctor` warns of it. Under the one to take is the command that
restores it: mostly the last one made, also with a damaged month, because a restore takes that month from an older backup.

A backup is complete by itself for a restore, but it copies only what changed: the months that are the same are shared with
the backups before it. So a daily backup is small, and the first is as large as the data. The first after an
[upgrade](upgrade.md) can be as large again.

## What a backup holds

| In it | Not in it |
|---|---|
| every event, with the relays that had it and when it was first seen | the secrets and the keys |
| the relays, their checks and their history | the lookup tables: they are built again after a restore |
| `bigbrotr.toml` and your lines of `.env`, as the last `config env` read them | `secrets/`, `compose.override.yaml`, `local/` |

**The keys.** `secrets/identity_key` is the name of the installation, and no backup has it. Copy it once to a place that is
not this host, and that only you can read. Not to the disk of the backups: who takes that disk then has both. Copy
`secrets/probe_key` too when you made one for the write probe, and the file of `key_file` when you set it. Here a USB stick,
which you then take away:

<!-- test: run:install -->
```sh
install -m 600 secrets/identity_key /mnt/stick/identity_key
```

## How long backups stay

35 days, or as `backups` in `bigbrotr.toml` says (`backups = "90 days"` in `[resources]`, 33 days at least). Three stay
longer: the newest one at any age, the newest that an upgrade made, and the newest with a tag of yours. An `unreadable` one
goes after its days, also with a tag; only when none reads, the last one stays. Before a risky change, make one with a tag:

<!-- test: run:install -->
```sh
./bigbrotr backup run --tag before-change
```

What you delete with `prune` leaves the backups as many days after it left the disk. Whole months leave the disk at once, the
rest when the daily work has written its month again. A tagged backup has it until a newer one takes its place, and the
last proven one while the proof of a newer one is late.

## Prove one now

<!-- test: run:install -->
```sh
./bigbrotr backup verify
```

It reads every file of some parts of the newest backup against its checksum, and restores the parts that it has not
restored before into an empty place, where it compares every row count and checks ids and signatures. The daily run does the
same, so that every part has its turn once in 30 days. `--all` restores the whole backup now, one part after the other. A
restore needs room on the disk for the part: `./bigbrotr status backup` names a part that waits for it.

A failed proof names the part and the file that is damaged. The next backup, or `./bigbrotr backup run` now, writes that part
new and whole. Your data is not touched. What a restore does with a damaged part: [Restore](restore.md#damaged).

The proof also looks at your data. When it says `the data disk of this host is damaged`, that disk loses data, and a new
backup copies the damage. Delete nothing, and change the disk. The last good copy of that month stays at the target:
`./bigbrotr backup list` shows the backups, and a [restore](restore.md#new-host) of one that has the month whole brings it
back on another disk.
