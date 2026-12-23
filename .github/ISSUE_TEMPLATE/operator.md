---
name: Operator report
about: A question about a BigBrotr that you run, or a problem with it. It asks for two files.
---
**What happened, and what you expected**


**When it began, and what changed before it** (an upgrade, a change of `bigbrotr.toml`, a stop of the host)


**Two files, dragged into this issue.** In the install folder:

```sh
./bigbrotr doctor --report > report.json
docker compose logs --since 1h --no-color > logs.txt
```

- `report.json` holds the checks of `doctor`, `status`, `status census` and `config check`, and the versions. It has no
  secret, no URL of an alert or backup target, no folder, host or user of yours, and a number in the place of each relay
  URL. The command exits 3 when it finds a problem: the file is whole then too.
- `logs.txt` holds the last hour of every service. Read it before you attach it: it can name relays and folders.
