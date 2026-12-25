# Take over an installation

You have the folder of an installation that somebody else made. Everything is in it, and nothing is in the head of the
person before you. Five commands, none changes anything:

<!-- test: run:install -->
```sh
cat README
./bigbrotr status
./bigbrotr doctor
./bigbrotr key show
./bigbrotr config check
```

1. `README`: what this folder is, and what each file is for.
2. `status`: does it work now? `backup off` there says that this host makes no backup, as after a restore:
   [choose its target](restore.md#take-over).
3. `doctor`: is the record whole, where is the backup, and when was it last proven?
4. `key show`: the names of this installation on the network, and which copies must be off this host. Ask for them.
5. `config check`: what it collects, and what that costs.

Ask the person before you for three things that no command can show: where `notify_url` and `heartbeat_url` point, who has
the copies of `identity_key` and, when the write probe is on, of `probe_key`, and the account of the backup target. If
nobody knows, [set them up](setup.md) new.

## With another user of the host

The files belong to the user that installed it, and all services run as that user. When you are root on this host, change
nothing: you can use the folder as it is, and no service may run as root. Else, to make the files yours, stop everything
first:

1. `docker compose down`
2. `sudo chown -R "$(id -u):$(id -g)" .`, and the same for the data folder and for a backup folder on this host.
3. In `.env`, write your numbers into `BIGBROTR_UID` (`id -u`) and `BIGBROTR_GID` (`id -g`).
4. `./bigbrotr config env && docker compose up -d`
