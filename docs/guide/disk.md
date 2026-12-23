# The disk

BigBrotr never fills a disk to the end and never deletes to make room. It stops in steps, and each step can be made good
later.

<!-- test: run:install -->
```sh
./bigbrotr status disk
```

It shows the free space, how many days or years are left, and the four steps with their sizes on your disk:

1. The alert `DiskLow`, long before the rest: 14 days before step 2 at the growth of the last week, or earlier.
2. History stops. Live goes on.
3. Live stops. The relays still have what is missed now, and history reads it later.
4. The database refuses writes: the last defence.

After you make room, everything goes on within a minute, with no restart.

The steps follow the data: a step is as large as the space that the largest month needs when it is written again. At the
rate of the whole network, history stops at about 52 GB free (estimate). `disk_free_min` in `bigbrotr.toml` sets another
size.

## Make room

From the least loss to the most:

- [Move the data](#move) to a larger disk.
- Keep less of new events: a lower level in `[collect.kinds]`, or `since` for a shorter history.
- Delete whole old months. This frees the space at once. First move `since` in `bigbrotr.toml` to the first month that you
  keep, here `since = "2025-01-01"`, and apply it: else history fetches the months again, so `prune` refuses. Then look at
  the plan; the dry run changes nothing:

<!-- test: run:install -->
```sh
./bigbrotr prune --before 2025-01 --dry-run
```

The same command without `--dry-run` asks for the month, then deletes. The statistics keep what they counted. The key `keep`
does this by itself, by age or by size.

## Move the data to another disk { #move }

The data is one folder, `BIGBROTR_DATA` in `.env`. Stop everything, copy, and copy once more to see that nothing is left. A
small system can lack `rsync`: `sudo apt install rsync`.

<!-- test: run:install -->
```sh
docker compose stop
sudo install -d -m 700 -o "$(id -u)" -g "$(id -g)" /mnt/big/bigbrotr-data
rsync -aHAX data/ /mnt/big/bigbrotr-data/
rsync -aHAXn --itemize-changes data/ /mnt/big/bigbrotr-data/
```

The last command must print nothing. Then name the new folder and start. `config env` can say that the folder is not mounted
here, and print a `sudo install` line: the copy is there, so there is nothing to do.

<!-- test: run:install -->
```sh
sed -i 's|^BIGBROTR_DATA=.*|BIGBROTR_DATA=/mnt/big/bigbrotr-data|' .env
./bigbrotr config env
docker compose up -d
./bigbrotr doctor
```

`doctor` compares the parts of the database with the list of before the move. When it says that the record is whole,
delete the old folder `data/` by hand.

To go to another host, use a backup: `./bigbrotr backup run --tag move`, then `docker compose down` here, then
[Restore](restore.md) there.
