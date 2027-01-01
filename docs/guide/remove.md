# Remove an installation

Everything on the host is in the install folder, in the data folder when you put it on another disk, and in Docker.

## First: what you published { #published }

Skip this when you never turned on `write_probe` or a publication (NIP-66, NIP-85): the line `publishes` of `./bigbrotr settings` says it. Else the relays that took these events
keep them, and **only the key that signed them can ask for them back**. So do it before you delete the folder.

1. In `bigbrotr.toml`, delete the lines that turned them on, then apply as
   [every change of the file](operate.md#change-what-is-collected). Else new events follow your request.
2. With each key that signed, sign this event and send it to every relay that you had named. It is a request to vanish
   (NIP-62), and asks for everything of that key:

   ```json
   {"kind": 62, "tags": [["relay", "ALL_RELAYS"]], "content": ""}
   ```

   BigBrotr has no command for it. A program that signs with a key from a file can do it, for example
   [nak](https://github.com/fiatjaf/nak). The files are `secrets/identity_key` for what you measured (NIP-66), or the file of
   `key_file` when you set one, and `secrets/probe_key` for the test events, which went to each relay that was tested.
   `./bigbrotr key` has their `npub`.

   **Never do this with a key that signed anything else,** as a `key_file` that you had before: the relays would delete all of
   that too. For such a key take the deletion below.

A relay without NIP-62 ignores the request. Then a deletion (kind 5) with the ids of the events is the way, which more relays know.
No relay has to do either. Two things help by themselves: a reader takes a NIP-66 event for expired when it is three hours old, and
the test events have an end date, but on relays that do not know end dates (NIP-40).

The events of the ranking (NIP-85) are signed with a key that never leaves the program, so you cannot ask for these yourself.
BigBrotr asks for them in one case: when the seeds change, the old key sends this request to the relays of `publish_to` after the
next ranking, and the events of the new seeds follow. When you turn the publication off, it asks for nothing. Their profile says of
which day they are.

## Then: the host

Look at the line `data` of `bigbrotr.toml` first: it names the data folder, and it goes with the install folder. Then,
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
- a data folder on another disk: `sudo rm -r /mnt/big/bigbrotr-data`, with the path that `data` had
- the link for the command: `sudo rm /usr/local/bin/bigbrotr`

## What stays

- The backups at the backup target. Delete them there.
- Your copies of `identity_key` and, when you made one, of `probe_key`.
- The check at the service of `heartbeat_url`. Delete it, or it tells you that the host is down.
- What the installation published, if you turned that on: the relays that took it have it.

## Start again with other answers

You do not have to remove anything to change what is collected: [edit the file](operate.md). For a clean start, do the
steps above, then [install](install.md) in an empty folder.
