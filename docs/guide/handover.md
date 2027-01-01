# Take over an installation

You have the folder of an installation that somebody else made. Everything is in it, and nothing is in the head of the
person before you. Five commands, none changes anything:

<!-- test: run:install -->
```sh
cat README.md
./bigbrotr status
./bigbrotr doctor
./bigbrotr key
./bigbrotr settings
```

1. `README.md`: what this folder is, and what each file is for.
2. `status`: does it work now, and when was the last backup?
3. `doctor`: is the record whole?
4. `key`: the names of this installation on the network, and which copies must be off this host. Ask for them.
5. `settings`: what it collects, what that takes of this host, who can read it, and what it publishes.

Ask the person before you for three things that no command can show: where `notify_url` and `heartbeat_url` point, who has
the copies of `identity_key` and of the other keys that `key` lists, and the account of the backup target. If
nobody knows, [set them up](setup.md) new.

## With another user of the host

The files belong to the user that installed it, and all services run as that user. When you are root on this host, change
nothing: you can use the folder as it is, and no service may run as root. Else, to make the files yours, stop everything
first:

1. `docker compose down`
2. `sudo chown -R "$(id -u):$(id -g)" .`, and the same for the data folder and for a backup folder on this host.
3. `./bigbrotr apply`: it goes on as the user who has `secrets/`.
