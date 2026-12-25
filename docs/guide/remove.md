# Remove an installation

Everything on the host is in the install folder, in the data folder when you put it on another disk, and in Docker.

Look at the line `BIGBROTR_DATA` of `.env` first: it names the data folder, and it goes with the install folder. Then,
in the install folder, stop it and remove its containers, its networks and its images:

<!-- test: run:install -->
```sh
docker compose down --rmi all
```

Then delete the folder. **This deletes the data:**

<!-- test: run:install -->
```sh
cd .. && rm -r bigbrotr
```

Three things can be outside of it:

- the image that ran `init`: `docker rmi ghcr.io/bigbrotr/bigbrotr:0.1.0`
- a data folder on another disk: `sudo rm -r /mnt/big/bigbrotr-data`, with the path that `BIGBROTR_DATA` had
- the link for the command: `sudo rm /usr/local/bin/bigbrotr`

## What stays

- The backups at the backup target. Delete them there.
- Your copies of `identity_key` and, when you made one, of `probe_key`.
- The check at the service of `heartbeat_url`. Delete it, or it tells you that the host is down.
- What the installation published, if you turned that on: the relays that took it have it.

## Start again with other answers

You do not have to remove anything to change what is collected: [edit the file](operate.md). For a clean start, do the
steps above, then [install](install.md) in an empty folder.
