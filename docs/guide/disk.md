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
rate of the whole network, history stops at about 338 GB free (estimate, with the seed list of 2026-12-25). `disk_free` under `[machine]` in
`bigbrotr.toml` sets another size.

Once a day the statistics put the events of that day into working tables, which take up to 0.4 times the space that the
day added to your data, and stay until the next day. That is no space to add: near step 3 the statistics wait, and
nothing is lost.

## Make room

From the least loss to the most:

- [Move the data](#move) to a larger disk.
- Take out what its authors no longer want: `./bigbrotr prune --marked --to lean` removes the content of the events that were
  deleted or that are expired.
- Keep less, in `[keep]` of `bigbrotr.toml`. `text_max = "16KiB"` leaves out the large texts that people do not read, `kinds`
  says for a kind that it is stored without its text or not at all, and `events = "18mo"` or `events = "400GB"` keeps the newest
  events, by age or by size.

For less in `[keep]`, `./bigbrotr apply` removes nothing. This shows what would go from the record, and asks:

<!-- test: run:install -->
```sh
./bigbrotr keep
```

After your yes it is removed, one month after the other, for good, and a time or a size goes on by itself from then on. The
statistics keep what they counted, and every profile, contact list and relay list stays, however old it is, with every request
to delete or to vanish.

What you delete stays in the [backups](backup.md) for some time.

## Move the data to another disk { #move }

The data is one folder, `data` under `[machine]` in `bigbrotr.toml`. Stop everything, copy, and copy once more to see that nothing is left. A
small system can lack `rsync`: `sudo apt install rsync`.

<!-- test: run:install -->
```sh
docker compose down
sudo install -d -m 700 -o "$(id -u)" -g "$(id -g)" /mnt/big/bigbrotr-data
rsync -aHAX data/ /mnt/big/bigbrotr-data/
rsync -aHAXn --itemize-changes data/ /mnt/big/bigbrotr-data/
```

The last command must print nothing. Then name the new folder. `apply` starts nothing empty: without `--moved`, or with a folder that
has no record in it, it refuses and says why.

<!-- test: run:install -->
```sh
sed -i 's|^# data = .*|data = "/mnt/big/bigbrotr-data"|' bigbrotr.toml
./bigbrotr apply --moved
./bigbrotr doctor
```

When `doctor` says that the record is whole, delete the old folder `data/` by hand.

To go to another host, use a backup: `docker compose stop collect census`, `./bigbrotr backup now`, then `docker compose down`
here, then [Restore](restore.md) there.
