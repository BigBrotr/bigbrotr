# Set up backup and alerts

A new installation works, and the part `setup` of `status` names what it still lacks:

```text
setup     backup none · notify off · heartbeat off
          ranking off: set [rank] seeds, for example your own key
```

None of the four is an error. Each takes a few minutes, and the part goes when all are there. The first three keep your data
and tell you when something is wrong; the ranking is a thing to look at.

## When you are root on this host { #root }

The services run as the user 65532, and cannot read a file or a folder of root. So, on this page and on the others:

- In a line with `sudo install`, write `65532` in the place of `$(id -u)` and of `$(id -g)`.
- After you write a file into `secrets/`, type `chown 65532:65532 secrets/*`.

A `docker run` line stays as it is.

## The backup target { #backup }

A backup holds what no relay gives back: when each event was first seen and where, and the events that relays deleted. It
goes to a folder on **another disk**, or to an object store.

**A folder on another disk.** The disk has a Linux file system (ext4, xfs) and is mounted, here at `/mnt/usb`; `df -h` shows
it. Make the folder once, write it into `.env`, and apply it:

<!-- test: run:install -->
```sh
sudo install -d -m 700 -o "$(id -u)" -g "$(id -g)" /mnt/usb/bigbrotr-backups
sed -i 's|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file:///mnt/usb/bigbrotr-backups|' .env
./bigbrotr config env
docker compose up -d
./bigbrotr status backup
```

`config env` can say that the folder is not mounted here, and print a `sudo install` line: the first command of the
block has done that. The first backup starts by itself within a minute, and `status backup` says when it has ended: look
again when it still says that there is none.

A folder on the disk of the data is refused: it would be lost with the data.

**An object store** (S3 of Amazon, Backblaze, Hetzner, SeaweedFS and others). The line of `.env` names the bucket, and the
endpoint when it is not Amazon:

```text
BIGBROTR_BACKUP_URL=s3://my-bucket/bigbrotr?endpoint=https://s3.example.com&region=eu-central-1
```

Then write the key id and the secret, on one line with a space between them, into the file `secrets/backup_credentials`:
`umask 077`, then `cat > secrets/backup_credentials`, paste the line, press Enter, then Ctrl-D. A secret file that others
can read is refused. Go on with `config env` as above. Give this key access to the backup bucket only: ClickHouse keeps it
in the data folder.

One target belongs to one installation. The backup of a second one there is refused, because each would delete the old
backups of the other. `./bigbrotr status` says `backup off` while each backup is refused, as [after a
restore](restore.md#take-over), and `./bigbrotr status backup` says why.

From now on there is a backup every day ([Backup](backup.md)).

## Messages when something is wrong { #notify }

BigBrotr sends a message when something is wrong and you must act: the disk gets full, a service is down, a backup is
late. A second one says that it is over. What ends by itself is on `./bigbrotr status` alone; to get a message of it too,
write `notify = "all"` under `[alerts]` in `bigbrotr.toml`.

The address is a secret, so it is a file. Paste the URL, press Enter, then Ctrl-D:

<!-- test: run:install -->
```sh
umask 077
cat > secrets/notify_url
```

| Receiver | The URL |
|---|---|
| Slack | an incoming webhook: `https://hooks.slack.com/services/…` |
| Mattermost | an incoming webhook: `https://<your server>/hooks/…` |
| Discord | a webhook of a channel: `https://discord.com/api/webhooks/…` |
| ntfy | your topic with a template: `https://ntfy.sh/<topic>?template=yes&title=%7B%7B.alert%7D%7D&message=%7B%7B.text%7D%7D` |
| your own program | any URL: it gets a POST with the JSON document `bigbrotr.notify/1` |

Slack and Mattermost show the key `text` of the document, Discord shows `content`. Both hold the same line: the
installation, the alert with its value, the first command to type, and the page of the alert. Without the template, ntfy
shows the whole document.

The form for ntfy was tried on 2026-12-23 with a server of ntfy 2.39. The others are those of the documentation of each
service: `notify test` below shows at once whether yours works.

## Know that the host is down { #heartbeat }

A host that is off sends no message. So BigBrotr calls a second URL every 5 minutes while all is well, and a service
elsewhere tells you when the calls stop. Any dead-man service works, for example a check of
[Healthchecks](https://healthchecks.io) (`https://hc-ping.com/<id>`) or a push monitor of Uptime Kuma. Set its period to 5
minutes and its grace to 10 minutes or more.

<!-- test: run:install -->
```sh
umask 077
cat > secrets/heartbeat_url
```

## Apply and test { #test }

<!-- test: run:install -->
```sh
./bigbrotr config env && docker compose up -d
./bigbrotr notify test
```

It sends one test message and one call now, and prints the answer of each address. A wrong URL shows here, not on the day
of the first alert. No command prints a URL again.

To correct a URL, write its file again. BigBrotr reads it only at its start, and `notify test` reads the new file at once,
so a good test is not enough: after it, `docker compose up -d --force-recreate maintain`. The same holds for new
`secrets/backup_credentials`.

## A ranking of the authors { #rank }

BigBrotr can order the keys of the network by who follows whom, seen from keys that you choose: your own, for example. It is
the view of those keys, no truth. In `bigbrotr.toml`, the line `# seeds = []` is there under `[rank]`: take the `#` away and
write the keys:

```toml
seeds = ["npub1…"]
```

The ranking takes an eighth of `memory`, beside what the services need: raise `memory` by 1 GB too.

Apply it as [every change of the file](operate.md#change-what-is-collected). The ranking is made once a day, after midnight
UTC, from the follow lists that you have by then. `./bigbrotr rank` prints it, `./bigbrotr rank npub1…` the place of one
key, and `./bigbrotr rank --from npub1…` the keys closest to any key, your seeds or not. Until the first run they say that
there is none yet. From the day after it, `./bigbrotr stats cited` says how many of the authors of each most cited event
stand in this ranking. The first 20 keys in SQL:

<!-- test: run:install -->
```sh
./bigbrotr sql "SELECT position, pubkey, followers FROM bb.rank WHERE position <= 20 ORDER BY position"
```

## New passwords { #passwords }

`init` made a password for each user of the two databases and a token for the pages, in `secrets/`. Nobody types them,
and nobody has to change them. After a leak of the folder, make new ones, and also a new key for the backup target and
new URLs for the messages, at their services.

**All but the first user of PostgreSQL.** Delete the files, and `init --secrets` writes new ones. The tokens that you
made for others end with them:

<!-- test: run:install -->
```sh
rm secrets/ch_* secrets/pg_reader secrets/serve_*
./bigbrotr init --secrets
./bigbrotr config env
docker compose down
docker compose up -d
```

A role reads its secrets at its start, and the start gives the user `reader` of PostgreSQL its new password, so the
block stops everything. To end only the open sessions of the pages: delete `secrets/serve_cookie_key`, then
`./bigbrotr config env`, which writes a new one, and `docker compose restart serve`.

**The first user of PostgreSQL**, `bigbrotr`. Its password also lives in the database, so a new file alone changes
nothing, and no role can log in until the database has the new one:

<!-- test: run:install -->
```sh
rm secrets/pg_bigbrotr
./bigbrotr init --secrets
docker compose up -d --wait --force-recreate postgres
docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -v ON_ERROR_STOP=1 <<'EOF'
\set pw `cat /run/secrets/pg_bigbrotr`
ALTER ROLE bigbrotr PASSWORD :'pw';
EOF
docker compose down
docker compose up -d
```

`./bigbrotr status` then has every role `running` again.

Never delete `secrets/identity_key` for this: a new one is a new name on the network.
