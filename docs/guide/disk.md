# The disk

BigBrotr never fills a disk to the end and never deletes to make room. It stops in steps, and each step can be made good
later.

<!-- test: run:install -->
```sh
./bigbrotr status disk
```

It shows the free space, how many days or years are left, at which free space history and live stop, and what each table
holds. With `-v`, and by itself when room gets short, it shows the four steps with their sizes on your disk:

1. The alert `DiskLow`, long before the rest: 14 days before step 2 at the growth of the last week, or earlier.
2. History stops, and the monthly statistics, the ranking and compaction wait. Live and the daily statistics go on.
3. Live stops, with the alert `CollectionPaused`, and the daily statistics wait too. The relays still have what is missed
   now, and history reads it later. Its first sighting is then the time of that read.
4. The database refuses writes: the last defence.

After you make room, everything goes on within a minute, with no restart.

The steps follow the data: a step is as large as the space that the largest month needs when it is written again. At the
rate of the whole network, history stops at about 338 GB free (estimate, with the seed list of 2026-12-25). `disk_free_min` in `bigbrotr.toml` sets another
size.

Once a day the statistics put the events of that day into working tables, which take up to 0.4 times the space that the
day added to your data, and stay until the next day. That is no space to add: near step 3 the statistics wait, and
nothing is lost.

## Make room

From the least loss to the most:

- [Move the data](#move) to a larger disk.
- Keep less of new events: `content_max = "16KiB"` leaves out the large contents that people do not read, `[collect.kinds]`
  gives a kind a lower level, and `since` makes history shorter.
- Take the content out of what you have: `./bigbrotr prune --kinds 7 --to lean` for the kinds that you name, after the
  file has the lower level, or `./bigbrotr prune --marked --to lean` for the events that their authors deleted or that are
  expired. The content is gone then: `./bigbrotr refetch --kinds 7` asks the relays again when you raise the level later,
  and never for a marked event. The daily work gives the space back, one month after the other, and only while the disk
  has room for it.
- Delete whole old months. This frees the space at once. First move `since` in `bigbrotr.toml` to the first month that you
  keep, here `since = "2025-01-01"`, and apply it: else history fetches the months again, so `prune` refuses. Then look at
  the plan; the dry run changes nothing:

<!-- test: run:install -->
```sh
./bigbrotr prune --before 2025-01 --dry-run
```

The same command without `--dry-run` asks for the month, then deletes. No relay is read while it runs. The statistics keep
what they counted, and the newest profile, contact list and relay list of each author stay, however old they are. A
request to delete or to vanish that names one of these stays too. The key `keep` does this by itself, by age
(`"18 months"`) or by size (`"400GB"`).

What you delete stays in the [backups](backup.md) for some time.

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
[Restore](restore.md) there. Its last step turns the backups on for the new host.
