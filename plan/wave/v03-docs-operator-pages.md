Title: The guide has the pages that the binary links: requirements and cost, setup, the alert targets, try it small, remove an installation
Type: Task
Milestone: v0.3
Locks: docs
Depends on: #653, v03-app-texts-name-the-site, v03-app-notify-chat-and-test

**Goal.** Every documentation URL that the binary prints opens a page that answers it, and an evaluator reads the cost before the first command.

**Context.** `docs/spec/deploy.md#compose` (the table "What it needs and what it costs", the Docker check as the first line, three commands), `#monitoring` (the alert targets, `notify test`, the keys `text` and `content`, the override for a Prometheus outside Compose), `#remove`, `docs/spec/cli.md#init` (the `next:` block prints `./bigbrotr`, the link line), `#rules` (the closed list of pages). #653 writes the v0.3 guide in `docs/guide/` with its check `docs/guide/check`. The binary prints URLs of the pages `setup`, `backup`, `restore`, `requirements`, `disk`, `alerts` and `problems` (#v03-app-texts-name-the-site).

**Design.** Pages of `docs/guide/`: `requirements` (the smallest machine, Docker 27, the cost table with the numbers of `cli.md#init`, each marked estimate); `setup` (one section per setup gap: the backup target, `notify_url`, `heartbeat_url`, each ending with the command that proves it); in `setup`, the URL form for Slack, Mattermost, Discord, ntfy and a dead-man service, each tried once against the real service and dated; `try` (`init --yes --relays seeds:20 --since 7d`, what it costs, how to grow); `remove`; the anchors `restore#rollback` and `disk#move`. The install page starts with the Docker check, prints `./bigbrotr`, and shows the link line. The keys, alerts and metrics pages are the output of `bigbrotr schema config`, `schema alerts` and `schema metrics` of the build. Out of scope: the pages of v0.4 and later.

**Acceptance**
- [ ] `texts::docs_urls_exist`: each page and anchor of the closed list of the binary exists in `docs/guide/`
- [ ] `docs/guide/check` exits 0 with the new pages, and its docs job runs the install block (the Docker check, `init --yes --relays seeds:20 --since 7d`, `docker compose up -d`, `./bigbrotr status`) and the remove block with exit 0
- [ ] The docs job runs `notify test` against a local receiver from the `setup` page and reads `text` in the post
- [ ] `docs::cost_table_equals_the_spec`: `docs/guide/requirements.md` holds the cost table, and each of its numbers equals the number of `docs/spec/deploy.md#compose`
