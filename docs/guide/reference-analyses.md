# Reference analyses

Eight queries, A01 to A08, that study one question from start to end: private keys that people published by mistake.
A private key in its text form starts with `nsec1`, so the queries look for that string in the events. They are also
the check that a copy of a record is complete: run them on two installations, or on one and on its export folder, and
each one gives the same rows.

They read only `bb.events`, `bb.copy_changes`, `bb.current_profiles` and `bb.current_follows`, so they run in ClickHouse as
the user `reader`, and in an export folder with `duckdb -init views.sql`.

- `S` is the set of the authors of the events that A02 or A03 find. In a small record it can be empty: then A04 to A08
  have no row, and two empty answers prove nothing.
- `T`, the number 1796813892 in A08, is a time in seconds since 1970: write one that both records have the events before.
- In `bb.copy_changes` an import stands as a relay of its own, `import:` and its name, with every event that it brought. It is no
  relay, so A01 and A04 leave it out.
- A02 to A08 read the content and the tags of every event. On a large record give them time:
  `SETTINGS max_execution_time = 3600`, the most that `reader` may ask for.

## A01: Snapshot counts

The size of the record: its events, the relays that had one, and the pairs of an event and a relay.

```sql
-- A01. Snapshot counts: events, relays that had one, event-relay pairs
WITH copies AS (SELECT DISTINCT id, relay FROM bb.copy_changes WHERE relay NOT LIKE 'import:%')
SELECT (SELECT count(*) FROM bb.events) AS events,
       (SELECT count(DISTINCT relay) FROM copies) AS relays_with_events,
       (SELECT count(*) FROM copies) AS event_relay_pairs;
```

## A02: Events whose content holds the string

The events with `nsec1` in their content, in any case, and their authors, by kind.

```sql
-- A02. Events whose content holds the string nsec1, by kind
SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors
FROM bb.events WHERE content ILIKE '%nsec1%'
GROUP BY kind ORDER BY kind;
```

## A03: Events whose tags hold the string

The same for a tag value.

```sql
-- A03. Events whose tags hold the string nsec1, by kind
SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors
FROM bb.events WHERE CAST(tags AS VARCHAR) ILIKE '%nsec1%'
GROUP BY kind ORDER BY kind;
```

## A04: On how many relays these events were seen

How many of the events of A02 and A03 were seen on one relay, on two, and so on.

```sql
-- A04. On how many relays the events of A02 and A03 were seen
WITH hits AS (SELECT id FROM bb.events WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT relays, count(*) AS events
FROM (SELECT id, count(DISTINCT relay) AS relays FROM bb.copy_changes
      WHERE id IN (SELECT id FROM hits) AND relay NOT LIKE 'import:%' GROUP BY id)
GROUP BY relays ORDER BY relays;
```

## A05: The events of each key

For each key of `S`, its events and the first and last `created_at`.

```sql
-- A05. Per key of S: events, first and last created_at
WITH s AS (SELECT DISTINCT pubkey FROM bb.events WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT pubkey, count(*) AS events, min(created_at) AS first, max(created_at) AS last
FROM bb.events WHERE pubkey IN (SELECT pubkey FROM s)
GROUP BY pubkey ORDER BY pubkey;
```

## A06: The followers of each key

The current follow lists that name each key of `S` in a `p` tag. This is the one analysis with two forms, because the two
engines spell the join with an array in two ways: the first is for ClickHouse, the second for DuckDB. Both give the same
rows.

```sql
-- A06. Followers of each key of S: current kind 3 lists that tag the key with p (ClickHouse form)
WITH s AS (SELECT DISTINCT pubkey FROM bb.events WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT t[2] AS pubkey, count(DISTINCT f.pubkey) AS followers
FROM bb.current_follows AS f ARRAY JOIN f.tags AS t
WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s)
GROUP BY pubkey ORDER BY pubkey;
```

```sql
-- A06, DuckDB form: the same rows
WITH s AS (SELECT DISTINCT pubkey FROM bb.events WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT t[2] AS pubkey, count(DISTINCT follower) AS followers
FROM (SELECT pubkey AS follower, unnest(tags) AS t FROM bb.current_follows)
WHERE t[1] = 'p' AND t[2] IN (SELECT pubkey FROM s)
GROUP BY t[2] ORDER BY pubkey;
```

## A07: The current profile of each key

The profile that stands for each key of `S` now, and whether its author asked to delete it.

```sql
-- A07. The current profile of each key of S
WITH s AS (SELECT DISTINCT pubkey FROM bb.events WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT pubkey, created_at, id, CAST(deletion_requested AS INTEGER) AS deletion_requested
FROM bb.current_profiles WHERE pubkey IN (SELECT pubkey FROM s)
ORDER BY pubkey;
```

## A08: The last 90 days of each key

The events of each key of `S` in the 90 days before `T`.

```sql
-- A08. Events of each key of S in the 90 days before the cut T (here T = 1796813892)
WITH s AS (SELECT DISTINCT pubkey FROM bb.events WHERE content ILIKE '%nsec1%' OR CAST(tags AS VARCHAR) ILIKE '%nsec1%')
SELECT pubkey, count(*) AS events
FROM bb.events WHERE pubkey IN (SELECT pubkey FROM s)
  AND created_at >= 1796813892 - 7776000 AND created_at < 1796813892
GROUP BY pubkey ORDER BY pubkey;
```
