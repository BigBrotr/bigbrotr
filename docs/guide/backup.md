# Keep a backup, and restore it

A backup holds what no relay gives back: when you first saw each event, from which relay, and the events that relays
deleted since. This page says how to know that yours is good, and what a restore does with one that is not.

## Give it a place

Set `BIGBROTR_BACKUP_URL` in `.env`: a folder on another disk, `file:///mnt/usb/bigbrotr-backups`, or a bucket,
`s3://bucket/prefix` with its key in `secrets/backup_credentials`. `bigbrotr config check` says how much room it needs.
From then on a backup is made every day, and each day proves a part of it: every file is read and
compared with its checksum, then the part is restored into a scratch database and its rows are counted.

One place holds the backups of one installation. A second one that writes there is refused, because each would remove the
old backups of the other.

## Is it good

`bigbrotr status backup` answers in its first line. "The backup works" is said only when every part of it has passed a
proof. `bigbrotr backup list` reads the place itself, so it says the same on any machine:

```text
BACKUP            TAG        WRITTEN  CHECK
2027-05-16T0911Z  —           612 MB  damaged: events March 2026
2027-05-15T0911Z  pre-0.5.0   604 MB  proven in part: 12 of 126
```

- `proven`: every part passed its last proof.
- `proven in part`: some parts did, and nothing is known against the others.
- `damaged`: a part failed its proof, or a file of it is gone. The next backup copies that part whole.
- `not proven yet`: no part has a proof.

Under the backup to take stands the command that restores it. It is the newest one, also with a damaged month: the
restore takes that month from an older backup.

## Restore it on a new machine

1. Install BigBrotr as the first time, with the old place as `--backup`, and copy `identity_key` into `secrets/`.
2. Start the two engines alone, and look: `bigbrotr backup list`, then `bigbrotr restore <id> --dry-run`. The plan names
   each month that lacks a file, and writes nothing.
3. Run `bigbrotr restore <id>` in `tmux`: a restore that stops starts again at zero. It reads everything that it brings
   back.
4. Do what its first lines say, then `bigbrotr doctor --full`.

What was collected between the backup and now is asked from the relays again.

## When a part of it is damaged

A damaged month costs that month and no other. The restore ends with exit code 3 and says so:

```text
✗ backup 2027-05-16T0911Z is restored, with 1 damaged month; next:
damaged     events March 2026 · as in the backup 2027-05-15T0911Z
```

An older backup stands in the place of the month when it has it whole. Else the month is empty:

```text
damaged     sightings March 2026 · empty: no older backup has it whole
```

Until collect has asked the relays for that month again, an answer about it is "unknown", never "not seen". You do
nothing for it.

A few tables have no month, such as the list of relays. With one of them damaged the restore stops, leaves nothing of the
backup in the engines, and names the command that restores the newest older backup.

## After a restore the backups are off

The old machine can still run, and only you know it. The restore says the two ways:

```text
backups     off after a restore: the target is the one of the old installation
            its machine is gone: bigbrotr backup run --take-over
            it still runs: another BIGBROTR_BACKUP_URL in .env for this one
```

Publishing is off too, for the same reason: `bigbrotr.toml.restored` says how to turn it on again.
