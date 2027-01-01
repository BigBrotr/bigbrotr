# Backup

With a [backup target](setup.md#backup), BigBrotr saves itself there every night: what came in on the day that is over, the
settings and the small tables. Each month is saved again from the start within 90 nights. You do nothing. The hour is `quiet_hour` in
`bigbrotr.toml`: 03:00 of your time when you did not change it. `./bigbrotr status` says how old the last backup is, and the
alert `BackupLate` comes after 26 hours without one.

## Look at it

<!-- test: run:install -->
```sh
./bigbrotr backup
```

```text
target    file:///mnt/usb/bigbrotr-backups, as 0b7b1b1e-4f0c-4a53-9a51-7d3f5a0c2b11
nights    2027-05-16, back to 2027-04-16 (30 nights)
months    41 of 41 have a copy of their own, the oldest of 2027-02-15
size      212.4 GB in 13,612 files
```

A restore can go back to each of these nights. `lost` names a day whose events would not all come back, and `damaged` a file
that is not as it was written: the next night saves both again.

One backup now, or everything again from the start:

<!-- test: run:install -->
```sh
./bigbrotr backup now
./bigbrotr backup now --all
```

Both can be stopped with Ctrl-C: the next one goes on.

## Read every file again

<!-- test: run:install -->
```sh
./bigbrotr backup check
```

It compares each file at the target with its checksum, and ends with exit code 3 when one is damaged. Nothing is loaded into a
database. The next night saves a damaged copy again.

## What a backup holds

| In it | Not in it |
|---|---|
| every event, with the relays that had it and when it was first seen | the secrets and the keys |
| the relays, their checks and their history | the lookup tables: they are built again after a restore |
| `bigbrotr.toml` and your lines of `.env`, as the last `config env` read them | `secrets/`, `compose.override.yaml`, `local/` |

**The keys.** `secrets/identity_key` is the name of the installation, and no backup has it. The same is true of `probe_key` and
`nip85_key` when you made one, and of the file of `key_file`. Copy them to a place that is not this host, and that only you can
read. Not to the disk of the backups: who takes that disk then has both. Here a USB stick, which you then take away:

<!-- test: run:install -->
```sh
install -m 600 secrets/identity_key /mnt/stick/
```

## How far back

30 nights, or as `backups` in `bigbrotr.toml` says (`backups = "90 days"` in `[resources]`). The events stand once at the
target and not once for each night, so more nights cost little: each has the small tables alone.

What you delete with `prune` is in the copy of its month until that month is saved again, within 90 nights.
`./bigbrotr backup now --all` does it at once.

The files are [Parquet](https://parquet.apache.org), so other programs read them too: one folder for each installation, in it
`days/`, `months/`, `counts/` and `state/`, and in each copy a `list.json` with the checksum of every file.
