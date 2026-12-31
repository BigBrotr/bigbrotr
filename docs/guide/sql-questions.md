# Questions and views

Find your question, then the view that answers it. Every view is in the database `bb`, which the read-only user `reader`
can read. A view with a column `as_of` reads a table that a job writes once a day: `as_of` is the last day that is in it.
A view that is slow scans the events themselves: always give it a kind and a `created_at` range.

`SELECT * FROM bb.help` lists the views in the database itself: the parameters of each, what a read costs and a query that
runs. The recipes with a number are in [SQL recipes](sql-recipes.md).

| Question | View | Speed |
|---|---|---|
| The deletion and vanish requests, and the current version of each coordinate with what marks it | `bb.deletion`; `bb.current_*` | seconds |
| Who follows whom now; the declared relays of an author now and at a past instant | `bb.follows`; `bb.relay_list`, `bb.write_relay_span` | seconds: they read every row. One key in ms: `bigbrotr.list_span` by `kind` and `target`, `bigbrotr.relay_list` and `bigbrotr.write_relay_span` by `pubkey`, each `= unhex('…')` |
| The kinds of every author, with the first and the last event | `bb.author_kind` | seconds |
| One row for each copy that came to a relay or vanished from it | `bb.presence_change` | slow: always with a `created_at` range |
| RTT and check results of a relay, per day | `bb.relay_health_day(relay)` | ms |
| Who followed a key, from when to when; who mutes it in public | `bb.follow_span`; `bb.mutes` | seconds for `bb.follow_span`, which reads every row: one key in ms is `bigbrotr.list_span` by `kind` and `target`; ms for `bb.mutes` |
| How many notes and replies a key signed, how many reactions and reports it got (no one-time key) | `bb.author_counts` | seconds: it reads every row. One key in ms: `bigbrotr.author_counts` by `pubkey` |
| Which keys are closest to the seeds of this installation, with their followers and counts; every run, with its seeds and its graph | `bb.rank` (`position`); `bb.rank_runs` | under 1 s |
| Checks of one relay over time | `bb.relay_check_latest` (latest); the `checks` rows through `bigbrotr relay show <url> --checks` | ms |
| One event by id | `bb.event_by_id(id)` | ms |
| On which relays an event appeared, how and when, and where it vanished | `bb.presence_changes_of(id)` | ms |
| Did relay R have event E at instant T; which relays had it then | `bb.presence(relay, id, at)`; `bb.presence_of(id, at)` | under 1 s |
| Which stretches of the history of a relay were read, for which kinds | `bb.coverage(relay, method, access)` | ms |
| Everything of one author; events with a tag | `bb.events_of(author, kinds)`, `bb.tagged(name, value)` | ms |
| The current profile, follow list, relay list of every author; the current version of each coordinate | `bb.current_profile`, `bb.current_follows`, `bb.current_relay_list`; `bb.current` | seconds: they read the whole kind. One author: `bb.events_of(author, kinds)`, newest first, in ms (recipe 3) |
| Events in the record that requests mark; active authors or the overlap of two relays at an earlier cut | `bb.event`, `bb.presence_change` (recipes 11 to 13) | slow: always with a kind and a `created_at` range |
| Anything else over events and where they were | `bb.event`, `bb.presence_change` | slow: always with a kind and a `created_at` range |
| What was asked of a relay, how far it got, and why it ended | `bb.reading` | slow: always with a relay (`relay_id`, its registry number) |
