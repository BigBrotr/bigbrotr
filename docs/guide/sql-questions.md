# Questions and views

Find your question, then the view that answers it. Every view is in the database `bb`, which the read-only user `reader`
can read. The views at the top read statistics tables, which a job writes once a day: their column `as_of` is the last
day that is in the counts. The views at the end scan the events themselves and are slow: always give them a kind and a
`created_at` range.

`SELECT * FROM bb.help` lists the views in the database itself: the parameters of each, what a read costs and a query that
runs. Most of the statistics also have a command: `bigbrotr stats` lists them, each one says what is missing, and with
`-v` what its numbers count. The recipes with a number are in [SQL recipes](sql-recipes.md). The last column is the
release of BigBrotr that fills the view: before it, the view is missing or has no row.

|Question|View|Speed|From|
|---|---|---|---|
| Events per day and kind, with the name, the NIP and the family of the kind | `bb.kind_day` | ms | v0.4 |
| The numbers of the front page as they were on each day | `bb.headline_log` | ms | v0.4 |
| Of which months are the events that arrived on a day | `bb.seen_day` | ms | v0.4 |
| The sizes, hours and levels of the events of a month and kind | `bb.facet_month` (`facet`) | ms | v0.4 |
| Which tag names, clients, media hosts and report types the events use, per month and kind; which hashtags, clients and bridges the notes use, per day | `bb.facet_month`; `bb.facet_day` (`facet`) | ms | v0.8 |
| Which events the most different authors replied to, quoted, reacted to, reposted or zapped on a day | `bb.cited_day` (`insert_day`, `reference`) | ms | v0.8 |
| On how many relays the events of a month were seen at any time, held at the last audit, or over distinct content groups, with the relays that covered it | `bb.replication`, `bb.replication_month`; each relay: `bb.coverage_month` | under 1 s | v0.4 |
| On how many relays an event of a month and kind is, in one row: mean, median, 90th percentile, share on one relay | `bb.replication_summary` | under 1 s | v0.4 |
| How many relays hold half of the events of a month; which events are on relays of one host or one network only | `bb.relay_cover`; `bb.holder_month` | ms; under 1 s for `bb.holder_month` | v0.4 |
| Daily, weekly and monthly active authors (no one-time key) | `bb.active_authors` | ms | v0.4 |
| How the events of a month are spread over their authors; how many authors stay, come and leave; events, kinds, lifetime and relays per author | `bb.author_volume_month`; `bb.author_cohort`; `bb.author_dist` | ms | v0.4 |
| Which relays the current relay lists name, how long and how old the lists are | `bb.relay_list_stats` | ms | v0.4 |
| New events per relay and day | `bb.relay_day(relay)` | ms | v0.4 |
| Events seen on only one collected relay, by whether the author declares it | `bb.seen_on_no_other`, which carries its denominator | under 1 s | v0.4 |
| Kinds per relay and month; the oldest and the newest event of each relay | `bb.relay_kind_month(relay)`; `bb.relay_span` | ms | v0.4 |
| How long after `created_at` events arrive live, by kind; late first live arrivals by class | `bb.delay_first`; the median and the 95th percentile: `bb.delay_summary`, of the copies on one relay: `bb.relay_lag_summary` | ms | v0.5 |
| From which relays events first arrive live, and whether their author declares them; restricted kinds served with no AUTH | `bb.relay_first`; `bb.restricted_served` | ms | v0.5 |
| Which relays hold the same events | `bb.overlap` | under 1 s, with a month | v0.4 |
| How much history each relay gave, per month | `bb.coverage_month` | ms | v0.4 |
| Deletion and vanish requests per month, and the current events they mark | `bb.kind_day` (kinds 5 and 62), `bb.deletion`, `bb.current_*` | ms; seconds for `bb.deletion` and `bb.current_*` | v0.4 |
| Where an author's events are found; follows; declared relays now and at a past instant | `bb.author_relay`, `bb.follows`, `bb.relay_list`, `bb.write_relay_span` | seconds: they read every row. One key in ms: `bigbrotr.author_relay` by `pk8`, `bigbrotr.list_span` by `kind` and `target`, `bigbrotr.relay_list` and `bigbrotr.write_relay_span` by `pubkey`, each `= unhex('…')` | v0.4 |
| Authors active in any range of days; the kinds of every author; how many of the events on a relay come from authors who list it | `bb.author_day`, `bb.author_kind`; `bb.relay_declared` | seconds; ms for `bb.relay_declared` | v0.4 |
| Which copies a relay stopped serving, per month and removal cause | `bb.relay_removal_month`; over all relays, by the age of the events: `bb.gone_month`; one row for each copy that came or vanished: `bb.presence_change` | ms; about 1 s for `bb.gone_month` | v0.5 |
| How many relays have each network, software, country, tested NIP or requirement, per day | `bb.relay_census_day` | ms | v0.5 |
| RTT and check results of a relay, per day | `bb.relay_health_day(relay)` | ms | v0.5 |
| Arrival spread across relays; deletion compliance; events no audited holder still has; author-selective absence | `bb.arrival_spread`, `bb.deletion_compliance`, `bb.no_holder_left`, `bb.selective_absence`, `bb.selective_absence_author` | ms | v0.8 |
| Relay reach | `bb.relay_reach(days)` | about 2 s with 20,000 relays and 30 days | v0.5 |
| Zap receipt amounts (unverified) | `bb.zap_month`, `bb.zap_signer_month` | under 1 s | v0.10 |
| Who followed a key, from when to when; who mutes it in public | `bb.follow_span`; `bb.mutes` | seconds for `bb.follow_span`, which reads every row: one key in ms is `bigbrotr.list_span` by `kind` and `target`; ms for `bb.mutes` | v0.10 |
| How many notes and replies a key signed, how many reactions and reports it got (no one-time key) | `bb.author_counts` | seconds: it reads every row. One key in ms: `bigbrotr.author_counts` by `pubkey` | v0.10 |
| How large the follow graph is, with no seeds: the followers and the follows of its keys, the follows with and without the follow back, the age of the lists; by how many lists a key is muted, and how many reports name it | `bb.author_dist` (`metric`) | ms | v0.10 |
| Which keys are closest to the seeds of this installation, with their followers and counts; every run, with its seeds and its graph | `bb.rank` (`position`); `bb.rank_runs` | under 1 s | v0.10 |
| Checks of one relay over time | `bb.relay_check_latest` (latest); the `checks` rows through `bigbrotr relay show <url> --checks` | ms | v0.3 |
| One event by id | `bb.event_by_id(id)` | ms | v0.3 |
| On which relays an event appeared, how and when, and where it vanished | `bb.presence_changes_of(id)` | ms | v0.3 |
| Did relay R have event E at instant T; which relays had it then | `bb.presence(relay, id, at)`; `bb.presence_of(id, at)` | under 1 s | v0.3 |
| Which stretches of the history of a relay were read, for which kinds | `bb.coverage(relay, method, access)` | ms | v0.3 |
| Everything of one author; events with a tag | `bb.events_of(author, kinds)`, `bb.tagged(name, value)` | ms | v0.3 |
| The current profile, follow list, relay list of every author; the current version of each coordinate | `bb.current_profile`, `bb.current_follows`, `bb.current_relay_list`; `bb.current` | seconds: they read the whole kind. One author: `bb.events_of(author, kinds)`, newest first, in ms (recipe 3) | v0.4 |
| Events in the record that requests mark; active authors or the overlap of two relays at an earlier cut | `bb.event`, `bb.presence_change` (recipes 11 to 13) | slow: always with a kind and a `created_at` range | v0.4 |
| Anything else over events and where they were | `bb.event`, `bb.presence_change` | slow: always with a kind and a `created_at` range | v0.3 |
| What was asked of a relay, how far it got, and why it ended | `bb.reading` | slow: always with a relay (`relay_id`, its registry number) | v0.3 |
