# The columns of this folder

`MANIFEST.json` says what the folder holds. To read the files under the names of the `bb.*` views, start DuckDB in this folder: `duckdb -init views.sql`.

## relays

One row per relay URL of the registry, with its state at the cut. Files: `relays/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `relay_id` | UINTEGER | Registry number of the URL. |
| `url` | VARCHAR | The URL: canonical form with its path. |
| `relay` | VARCHAR | The canonical relay: the URL itself, or the relay it is an alias of (relay map). |
| `network` | VARCHAR | clearnet, tor, i2p, loki, or import for the pseudo relay of an import. |
| `state` | VARCHAR | active, dormant, alias or blocked; NULL when the URL has no state yet. |
| `state_reason` | VARCHAR | Why the state changed last, such as down-7d or refused-30d. |
| `health` | VARCHAR | up, down or unknown; NULL when the URL has no state yet. |
| `round_outcome` | VARCHAR | Outcome of the latest census round that changed it; NULL when none did. |
| `alias_of` | VARCHAR | The canonical relay of the target when state = alias, else NULL. |
| `discovered_at` | TIMESTAMP WITH TIME ZONE | When the URL entered the registry, UTC milliseconds. |
| `discovered_source` | VARCHAR | Where the URL was found first. |
| `software` | VARCHAR | The software that the latest NIP-11 document of the URL states; NULL with no document. |
| `version` | VARCHAR | The version that the same document states. |

## sessions

One row per closed session with a relay, the proof of coverage: what was asked of which URL, over which window, and how it ended. Files: `sessions/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `id` | UBIGINT | Session id, never reused. |
| `url` | VARCHAR | The URL that was asked. |
| `relay_id` | UINTEGER | Registry number of the URL. |
| `access` | VARCHAR | anon, or auth after NIP-42 AUTH. |
| `method` | VARCHAR | live (arrival window), req (REQ walk) or neg (NIP-77). |
| `filter` | VARCHAR | The filter as JSON: since and until (the asked window), skipped or kept kinds, saturated seconds. |
| `t_from` | UBIGINT | req, neg: start of the created_at window covered, included. |
| `t_to` | UBIGINT | req, neg: end of the created_at window covered, excluded; t_from = t_to covers nothing. |
| `started` | TIMESTAMP WITH TIME ZONE | When the session started; live: start of the arrival window covered. |
| `ended` | TIMESTAMP WITH TIME ZONE | When the session ended. |
| `found` | UBIGINT | Copies or ids found. |
| `missing` | UBIGINT | neg: ids that the relay announced and did not serve. |
| `remote_ids` | UBIGINT | neg: size of the set of the relay for the finished pieces; NULL for req and live. |
| `bytes` | UBIGINT | Bytes received in the session. |
| `messages` | UBIGINT | Relay messages received. |
| `pages` | UINTEGER | REQ pages or NEG-MSG rounds. |
| `rejected` | MAP(VARCHAR, UINTEGER) | Copies not stored, by reason. |
| `unserved` | VARCHAR[] | neg: the first 100 ids announced and not served, lower-case hex. |
| `tls` | VARCHAR | none for ws, verified for wss with a valid chain. |
| `status` | VARCHAR | How the session ended: ok, or why it did not. |
| `compared` | UBIGINT | neg audit: ids of the local set compared with the relay; NULL when it compared none. |
| `missing_known` | UBIGINT | req: known ids of the walked stretches that the walk did not return. |

## transitions

One row per event that a session found gone from inside the retained range of a relay, or back on it. Files: `transitions/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `id` | VARCHAR | Event id, lower-case hex. |
| `created_at` | UBIGINT | The time the author wrote, Unix seconds, as signed: any value up to 2^64 - 1. |
| `relay` | VARCHAR | The canonical relay: the URL itself, or the relay it is an alias of (relay map). |
| `change` | VARCHAR | gone: the relay no longer served the event; back: it served it again. |
| `observed_at` | TIMESTAMP WITH TIME ZONE | Start of the session that found the change, UTC milliseconds. |
| `ended` | TIMESTAMP WITH TIME ZONE | End of that session, UTC milliseconds: the relay can have dropped the event as late as that. |
| `session` | UBIGINT | That session (sessions.id). |

## retention

One row per horizon that an audit session found on a relay: it held nothing older in the audited window, of the kinds that the row speaks of (kinds_skipped). Files: `retention/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `relay` | VARCHAR | The canonical relay: the URL itself, or the relay it is an alias of (relay map). |
| `access` | VARCHAR | anon, or auth when the relay asked for NIP-42 AUTH. |
| `observed_at` | TIMESTAMP WITH TIME ZONE | Start of the audit session, UTC milliseconds. |
| `ended` | TIMESTAMP WITH TIME ZONE | End of the audit session, UTC milliseconds. |
| `session` | UBIGINT | That session (sessions.id). |
| `t_from` | UBIGINT | Start of the audited window of created_at, Unix seconds. |
| `t_min` | UBIGINT | The horizon: the relay held no event with created_at in [t_from, t_min), of the kinds outside kinds_skipped. |
| `gone_events` | UBIGINT | Known events of the relay in [t_from, t_min): gone since the horizon before. |
| `kinds_skipped` | STRUCT(first USMALLINT, last USMALLINT)[] | Kinds of which the row says nothing, as runs (first, last), both included: the audit did not ask for them, or they have a horizon of their own. |

## samples

One row per spot check: an event id that a relay was asked for again. Files: `samples/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `id` | VARCHAR | Event id, lower-case hex. |
| `created_at` | UBIGINT | The time the author wrote, Unix seconds, as signed: any value up to 2^64 - 1. |
| `kind` | USMALLINT | Event kind. |
| `relay` | VARCHAR | The canonical relay: the URL itself, or the relay it is an alias of (relay map). |
| `session` | UBIGINT | The session whose spot check asked the id (sessions.id). |
| `claim` | VARCHAR | Why the id was asked: known, announced, elsewhere or deleted_target. |
| `outcome` | VARCHAR | What the relay did: served, not_served or not_checkable. |
| `asked_at` | TIMESTAMP WITH TIME ZONE | The last request for the id, UTC milliseconds. |
| `insert_day` | DATE | The UTC day the row entered the installation that made the folder. |

## checks

One row per check of a relay URL or of its host. Files: `checks/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `type` | VARCHAR | The check: open, read, live, nip11 and the others. |
| `host` | VARCHAR | The host of the relay, lower case. |
| `url` | VARCHAR | The URL checked; NULL for a check of the host (dns, ssl, net, geo). |
| `relay` | VARCHAR | The canonical relay of the URL; NULL for a check of the host. |
| `checked_at` | TIMESTAMP WITH TIME ZONE | Start of the check, UTC milliseconds. |
| `port` | USMALLINT | ssl: the port of the handshake, else NULL. |
| `round` | UINTEGER | The census round; NULL for a row of collect. |
| `monitor` | USMALLINT | Vantage id of the census. |
| `method` | UTINYINT | Version of the check: from 1 for the census, from 128 for collect. |
| `status` | VARCHAR | ok, fail, skip or unknown. |
| `reason` | VARCHAR | Why it failed or was skipped, from a closed list; NULL when ok. |
| `reason_text` | VARCHAR | The text of the failure, with no URL and no IP address. |
| `http_status` | USMALLINT | HTTP status of the answer. |
| `ms` | UINTEGER | Time of the check in milliseconds; NULL when not measured. |
| `dns_ms` | UINTEGER | open: time of the name lookup. |
| `tcp_ms` | UINTEGER | open: time of the TCP connect. |
| `tls_ms` | UINTEGER | open: time of the TLS handshake. |
| `upgrade_ms` | UINTEGER | open: time of the WebSocket upgrade. |
| `family` | VARCHAR | v4 or v6: the address family used. |
| `ip` | VARCHAR | The address used. |
| `tcp_v4` | VARCHAR | open: the TCP outcome over IPv4; NULL when the host has no such address. |
| `tcp_v6` | VARCHAR | open: the TCP outcome over IPv6; NULL when the host has no such address. |
| `cdn` | VARCHAR | open: the provider when the address is one of a CDN, else NULL. |
| `host_sockets` | USMALLINT | open: sockets of the installation open to the host at the start. |
| `retry_after` | VARCHAR | open: the header Retry-After of a refusal. |
| `cf_mitigated` | VARCHAR | open: the header cf-mitigated of a refusal. |
| `via` | VARCHAR | open: the header Via of a refusal. |
| `auth_challenge` | BOOLEAN | read: true when an AUTH challenge arrived; write: true when the result is the answer after AUTH. |
| `events` | UINTEGER | read: events before EOSE; live: EVENT messages in the bucket. |
| `last_at` | TIMESTAMP WITH TIME ZONE | live: last message or pong of the bucket. |
| `doc` | VARCHAR | nip11: SHA-256 of the raw document, lower-case hex. |
| `doc_norm` | VARCHAR | nip11: hash of the document without its volatile fields. |
| `server` | VARCHAR | The header Server. |
| `a` | VARCHAR[] | dns: the IPv4 addresses, sorted. |
| `aaaa` | VARCHAR[] | dns: the IPv6 addresses, sorted. |
| `cname` | VARCHAR | dns: the CNAME. |
| `ns` | VARCHAR[] | dns: the name servers. |
| `ptr` | VARCHAR | dns: the reverse name. |
| `cert` | VARCHAR | ssl: fingerprint of the certificate, lower-case hex. |
| `verify` | VARCHAR | ssl: ok, or why the chain does not verify. |
| `tls_version` | VARCHAR | ssl: the TLS version. |
| `ip_edition` | VARCHAR | net, geo: edition of the address database. |
| `probe_event` | VARCHAR | write, stored, retained: id of the probe event. |
| `probe_age_s` | UINTEGER | retained: age of the previous probe event in seconds. |
| `conformance` | VARCHAR[] | nip11: codes of the rules that the document breaks. |
| `rule_version` | UTINYINT | nip11: version of those rules; NULL when none ran. |

## events

One row per event id. Files: `events/month=YYYY-MM/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `id` | VARCHAR | Event id, lower-case hex. |
| `pubkey` | VARCHAR | Public key of the author, lower-case hex. |
| `kind` | USMALLINT | Event kind. |
| `created_at` | UBIGINT | The time the author wrote, Unix seconds, as signed: any value up to 2^64 - 1. |
| `tags` | VARCHAR[][] | The tags; at level meta only the tags that the level keeps. |
| `content` | VARCHAR | The content; NULL unless level = full. |
| `sig` | VARCHAR | Signature, lower-case hex; zeros at level meta. |
| `level` | VARCHAR | Storage level: full keeps everything, lean drops content, meta also drops sig and the tags but d and expiration. |
| `received_bytes` | UINTEGER | Bytes of content as received, at every level. |
| `insert_day` | DATE | The UTC day the row entered the installation that made the folder. |
| `deletion_requested` | BOOLEAN | The author asked to delete it (kind 5) up to the cut of the folder; NULL for an author with a request stored without its tags, when no other one asks it. |
| `expired` | BOOLEAN | Its expiration tag (NIP-40) is at or before the last second of the cut. |
| `vanish_requested` | BOOLEAN | The author asked every relay to delete all until then (NIP-62) up to the cut of the folder; NULL as in deletion_requested. |

## requests

One row per request to delete (kind 5) or to vanish (kind 62) that is no row of `events`, because the filter leaves it out, and that names an event of the filter: a mark rests on it. Files: `requests/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `id` | VARCHAR | Event id, lower-case hex. |
| `pubkey` | VARCHAR | Public key of the author, lower-case hex. |
| `kind` | USMALLINT | Event kind. |
| `created_at` | UBIGINT | The time the author wrote, Unix seconds, as signed: any value up to 2^64 - 1. |
| `tags` | VARCHAR[][] | The tags; at level meta only the tags that the level keeps. |
| `content` | VARCHAR | The content; NULL unless level = full. |
| `sig` | VARCHAR | Signature, lower-case hex; zeros at level meta. |
| `level` | VARCHAR | Storage level: full keeps everything, lean drops content, meta also drops sig and the tags but d and expiration. |
| `received_bytes` | UINTEGER | Bytes of content as received, at every level. |
| `insert_day` | DATE | The UTC day the row entered the installation that made the folder. |
| `deletion_requested` | BOOLEAN | The author asked to delete it (kind 5) up to the cut of the folder; NULL for an author with a request stored without its tags, when no other one asks it. |
| `expired` | BOOLEAN | Its expiration tag (NIP-40) is at or before the last second of the cut. |
| `vanish_requested` | BOOLEAN | The author asked every relay to delete all until then (NIP-62) up to the cut of the folder; NULL as in deletion_requested. |

## sightings

One row per event, relay URL, method, access and import run: when that copy was seen first. Files: `sightings/month=YYYY-MM/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `id` | VARCHAR | Event id, lower-case hex. |
| `created_at` | UBIGINT | The time the author wrote, Unix seconds, as signed: any value up to 2^64 - 1. |
| `kind` | USMALLINT | Event kind. |
| `url` | VARCHAR | The registry URL that produced the row. |
| `relay` | VARCHAR | The canonical relay: the URL itself, or the relay it is an alias of (relay map). |
| `method` | VARCHAR | How the copy came: live, req, neg (announced by NIP-77, not served) or import. |
| `access` | VARCHAR | anon, or auth when the relay asked for NIP-42 AUTH. |
| `import_id` | USMALLINT | The import run that brought the row; NULL: the installation saw it itself. |
| `first_seen` | TIMESTAMP WITH TIME ZONE | First arrival, UTC milliseconds; live: local receive time. |
| `insert_day` | DATE | The UTC day the row entered the installation that made the folder. |

## stats/delay_first

The first live arrival of the events of each month of `created_at` and kind at the installation less their `created_at`, in log2 buckets of seconds, by class of the late ones, whatever the filter. Files: `stats/delay_first/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `month` | DATE | Month of created_at, UTC, as its first day. |
| `kind` | USMALLINT | Event kind. |
| `from_s` | UBIGINT | Start of the delay bucket, included, seconds; NULL: the event arrived before its created_at. |
| `to_s` | UBIGINT | End of the bucket, excluded, seconds. |
| `late` | VARCHAR | Class of an arrival an hour late or more: sync in a burst of old events, backdated when another address was asked before and had no such event, else unclassified; no for any other. |
| `events` | UBIGINT | Events whose first live arrival has this delay after created_at. |
| `as_of` | DATE | The last insert day in the count: the cut of the folder, UTC. |

## stats/kind_day

Distinct events seen per UTC day of `created_at` and kind, on the whole installation whatever the filter. Files: `stats/kind_day/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `day` | DATE | Day of created_at, UTC. |
| `kind` | USMALLINT | Event kind. |
| `name` | VARCHAR | Name of the kind in its NIP; NULL for a kind that the registry does not name. |
| `nip` | VARCHAR | The NIP that defines the kind, such as 01 or B0; NULL: none. |
| `family` | VARCHAR | Group of the kind: profile, note, reaction, message, list, payment, relay, moderation, media, market, group, machine, or other, also for a kind with no name. |
| `events` | UBIGINT | Distinct events seen. |
| `received_bytes` | UBIGINT | Bytes of their content as received. |
| `as_of` | DATE | The last insert day in the count: the cut of the folder, UTC. |

## stats/relay_day

Distinct events seen on each canonical relay per UTC day of `created_at`, whatever the filter. An event on two relays counts for both. Files: `stats/relay_day/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `relay` | VARCHAR | The canonical relay (relay map). |
| `day` | DATE | Day of created_at, UTC. |
| `events` | UBIGINT | Distinct events seen on the relay. |
| `as_of` | DATE | The last insert day in the count: the cut of the folder, UTC. |

## stats/relay_first

Events that each canonical relay delivered live on the day they were first seen, per month of `created_at` and by whether the author declares the relay, and those that came from it first, whatever the filter. An event that a one-time key signs (kinds 445 and 1059) is not counted. Not the fastest relay: the times hold the network distance from the installation. Files: `stats/relay_first/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `relay` | VARCHAR | The canonical relay (relay map). |
| `month` | DATE | Month of created_at, UTC, as its first day. |
| `declared` | VARCHAR | Whether the author declares the relay as a write relay at created_at (NIP-65): yes, no or unknown. |
| `arrived_first` | UBIGINT | Events whose first live arrival came from the relay. |
| `arrived_live` | UBIGINT | Events that the relay delivered live on the day they were first seen: the denominator. |
| `as_of` | DATE | The last insert day in the count: the cut of the folder, UTC. |

## stats/relay_kind_month

Distinct events seen on each canonical relay per month of `created_at` and kind, whatever the filter. Files: `stats/relay_kind_month/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `relay` | VARCHAR | The canonical relay (relay map). |
| `month` | DATE | Month of created_at, UTC, as its first day. |
| `kind` | USMALLINT | Event kind. |
| `events` | UBIGINT | Distinct events seen on the relay. |
| `as_of` | DATE | The last insert day in the count: the cut of the folder, UTC. |

## stats/relay_lag

The first live arrival on each canonical relay less the first live arrival anywhere, in log2 buckets of milliseconds per month of `created_at`, whatever the filter. It holds the network distance from the installation. Files: `stats/relay_lag/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `relay` | VARCHAR | The canonical relay (relay map). |
| `month` | DATE | Month of created_at, UTC, as its first day. |
| `from_ms` | UBIGINT | Start of the lag bucket, included, milliseconds. |
| `to_ms` | UBIGINT | End of the bucket, excluded, milliseconds. |
| `events` | UBIGINT | Live copies on the relay with this lag, whose author declares it as a write relay at created_at. |
| `as_of` | DATE | The last insert day in the count: the cut of the folder, UTC. |

## stats/relay_removal_month

Copies that each canonical relay stopped returning per month of the audits, by removal cause, whatever the filter. Only `unexplained` has no reason in the protocol: read it with `audited`. Files: `stats/relay_removal_month/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `relay` | VARCHAR | The canonical relay (relay map). |
| `month` | DATE | Month of the audits, UTC, as its first day. |
| `retention` | UBIGINT | Copies gone below the horizon of the relay. |
| `superseded` | UBIGINT | Copies gone with a newer version stored. |
| `deleted` | UBIGINT | Copies gone after a request of the author to delete or to vanish. |
| `expired` | UBIGINT | Copies gone after their expiration. |
| `unexplained` | UBIGINT | Copies gone with no cause in the record. |
| `back` | UBIGINT | Copies that the relay gave again. |
| `audited` | UBIGINT | Ids of one audit pass: per month of created_at the largest day of the month, summed. 0: not audited. |
| `unexplained_share` | DOUBLE | The unexplained of the months of created_at that an audit reached, over audited; NULL when the relay was not audited. |
| `as_of` | DATE | The last insert day in the count: the cut of the folder, UTC. |

## stats/replication

The events of each month of `created_at` and kind by the number of canonical relays seen holding them, with the coverage of the month for the kind, whatever the filter. Files: `stats/replication/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `month` | DATE | Month of created_at, UTC, as its first day. |
| `kind` | USMALLINT | Event kind. |
| `relays` | UINTEGER | Canonical relays that were seen holding the event at any time. |
| `events` | UBIGINT | Events seen on exactly that many relays. |
| `relays_collected` | UBIGINT | Denominator: relays that collect read since the start of the month; NULL for a month that history does not ask for. |
| `relays_covered` | UBIGINT | Those of them whose sessions covered the month for the kind. |
| `weighted_share` | DOUBLE | The share of the covered relays, each weighted by its events of the 3 months before; NULL when they had none. |
| `low_coverage` | BOOLEAN | The share of the relays or the weighted share is below 0.8: do not compare this month with another. |
| `as_of` | DATE | The last insert day in the count: the cut of the folder, UTC. |

## stats/restricted_served

Events of the restricted kinds that each canonical relay gave the installation, never a party of them, with no AUTH, per month of `created_at` and kind, whatever the filter. It says nothing of a relay that the installation does not read live or with REQ. Files: `stats/restricted_served/part-NNNN.parquet`.

| Column | Type | Meaning |
|---|---|---|
| `relay` | VARCHAR | The canonical relay (relay map). |
| `month` | DATE | Month of created_at, UTC, as its first day. |
| `kind` | USMALLINT | Event kind. |
| `events` | UBIGINT | Events of the kind that the relay gave with no AUTH. |
| `as_of` | DATE | The last insert day in the count: the cut of the folder, UTC. |
