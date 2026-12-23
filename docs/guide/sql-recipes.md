# SQL recipes

Each recipe answers one question with the `bb.*` views of the read-only user `reader`. Run it in any ClickHouse
client connected as `reader`; the limits of the profile `bb_reader` hold for every query. Put your own ids, public
keys, tag values and time ranges in place of the examples.

`SELECT * FROM bb.help` lists the views: the question that each one answers, its parameters, what a read costs, and a
query that runs.

`bb.event` and `bb.sighting` are scan views: always give them a kind and a `created_at` range, as the recipes do. A
scan with no kind and no range reads the whole archive and stops at the time limit of the profile. One id is
`bb.event_by_id` or `bb.sightings_of`, one author `bb.events_of`, one tag value `bb.tagged`: these read a lookup key
and answer in milliseconds.

[Questions and views](sql-questions.md) lists the view for each question, and
[Reference analyses](reference-analyses.md) are eight larger queries that also run on an export folder.

## One event by id

The event with this id: its author, kind, time, storage level and the start of its content.

```sql
-- 1. One event by id (q-1)
SELECT id, pubkey, kind, created_at, level, substring(content, 1, 48) AS content
FROM bb.event_by_id(id = '9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b');
```

## Where an event was seen

The relays that had the event, how each copy came, when it was first seen, and the delay of a live copy.

```sql
-- 2. Which relays had it, seen when (q-31, q-32)
SELECT relay, method, first_seen, round(delay_ms / 1000, 2) AS delay_s
FROM bb.sightings_of(id = '9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b')
ORDER BY first_seen LIMIT 6;
```

## The latest profile of an author

The newest stored profile (kind 0) that is not dated more than a day ahead of now: the name and the NIP-05 address in it.

```sql
-- 3. The latest profile of an author (q-23)
SELECT created_at, JSONExtractString(content, 'name') AS name, JSONExtractString(content, 'nip05') AS nip05
FROM bb.events_of(author = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742', kinds = [0])
WHERE created_at <= toUnixTimestamp(now()) + 86400
ORDER BY created_at DESC, id LIMIT 1;
```

## Summary of an author

How many events an author has, the first and the last day, and the kinds.

```sql
-- 4. Summary of an author (q-7)
SELECT count() AS events, toDate(toDateTime(min(created_at))) AS first, toDate(toDateTime(max(created_at))) AS last,
       arraySort(groupUniqArray(kind)) AS kinds
FROM bb.events_of(author = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742', kinds = []);
```

## Who mentions a public key

The events that tag a public key with `p` in the last 30 days, and their authors, by kind.

```sql
-- 5. Who mentions a pubkey, by kind, in the last 30 days (q-13)
SELECT kind, count() AS events, uniqExact(pubkey) AS authors
FROM bb.tagged(name = 'p', value = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742')
WHERE created_at >= toUnixTimestamp(now() - INTERVAL 30 DAY)
GROUP BY kind ORDER BY events DESC;
```

## Trend of a hashtag

The events with the hashtag `t`, day by day.

```sql
-- 6. Trend of a hashtag, day by day (q-15)
SELECT toDate(toDateTime(created_at)) AS day, count() AS events
FROM bb.tagged(name = 't', value = 'bitcoin')
WHERE created_at >= 1796083200 AND created_at < 1796774400
GROUP BY day ORDER BY day;
```

## On how many relays the events of a month are

For each kind and each number of relays, the events of the month that were seen on that many relays at any time.
`relays_covered` are the relays whose sessions covered the month: read the numbers against it.

```sql
-- 7. On how many relays an event was seen at any time, by kind, in one month, with the relays that covered it (q-64)
SELECT kind, relays, events, relays_covered, relays_collected
FROM bb.replication
WHERE month = '2026-11-01' AND kind IN (0, 1, 3, 7, 10002)
ORDER BY kind, relays;
```

## Publication delay

How long events took from their `created_at` to the first live copy here, by kind. Only live copies of this
installation count; gift wraps (kind 1059) are left out, because their `created_at` is randomised on purpose.

```sql
-- 8. Publication delay, live sightings only, by kind, gift wraps left out (q-67)
SELECT kind, round(quantile(0.5)(d), 2) AS p50_s, round(quantile(0.95)(d), 1) AS p95_s,
       countIf(d < -60) AS future_dated, count() AS events
FROM (SELECT id, kind, (toUnixTimestamp64Milli(min(first_seen)) - any(created_at) * 1000) / 1000 AS d
      FROM bb.sighting WHERE method = 'live' AND import_id IS NULL AND kind != 1059 AND created_at >= 1796083200 AND created_at < 1796774400 GROUP BY id, kind)
GROUP BY kind ORDER BY events DESC LIMIT 5;
```

## How much history a relay gave

The covered share of each month, by method: `req` is a walk with `REQ`, `neg` a NIP-77 sync. A month without an `ok`
session is unknown, not empty, and NULL is a month that the history setting does not ask for.

```sql
-- 9. Coverage of a relay's history, per month (q-53, q-58): a month without an ok session is unknown, not empty
SELECT month, method, covered_s / nullIf(window_s, 0) AS covered, statuses
FROM bb.coverage_month WHERE relay = 'wss://relay.primal.net'
ORDER BY month DESC, method LIMIT 12;
```

## A word in the content

The events of a kind whose content holds a word, in any case, and their authors.

```sql
-- 10. A substring search in the content (q-88): always with a kind and a time range
SELECT count() AS hits, uniqExact(pubkey) AS authors
FROM bb.event WHERE kind = 1 AND created_at >= 1790812800
  AND positionCaseInsensitive(content, 'negentropy') > 0;
```

## Events that a request marks

The events of one month that a deletion request (NIP-09) or a request to vanish (NIP-62) of their author marks, by
kind. The record keeps them; the marks say what was asked.

```sql
-- 11. Events of one month in the record that a deletion (NIP-09) or vanish (NIP-62) request marks (q-29)
SELECT kind, countIf(deletion_requested) AS deletion_requested, countIf(vanish_requested) AS vanish_requested,
       count() AS events
FROM bb.event WHERE created_at >= 1793491200 AND created_at < 1796083200
GROUP BY kind ORDER BY events DESC LIMIT 10;
```

## Active authors at an earlier cut

The authors with an event in the month, as the record was at the end of an insert day. A group message (kind
445) and a gift wrap (kind 1059) are each signed by a fresh random key, so they make no author. For the record as it is
now, `bb.active_authors` answers in milliseconds.

```sql
-- 12. Monthly active authors of 2026-11 as of the end of insert day 2026-12-01 (q-78); one-time keys are not authors
SELECT uniqExact(pubkey) AS authors
FROM bb.event WHERE created_at >= 1793491200 AND created_at < 1796083200 AND kind NOT IN (445, 1059)
  AND insert_day <= '2026-12-01';
```

## Events that two relays share, at an earlier cut

The events of the month that both relays had, as this installation had seen it at the end of an insert day. For the
record as it is now, `bb.overlap` answers in less than a second.

```sql
-- 13. Events of 2026-11 held by two relays, as of the end of insert day 2026-12-01 (q-72)
SELECT count() AS shared FROM (
  SELECT id FROM bb.sighting
  WHERE created_at >= 1793491200 AND created_at < 1796083200 AND import_id IS NULL AND insert_day <= '2026-12-01'
    AND relay IN ('wss://relay.damus.io', 'wss://nos.lol')
  GROUP BY id HAVING uniqExact(relay) = 2);
```

## Restricted kinds served without AUTH

The relays that served restricted kinds (4 direct messages, 1059 gift wraps, 78 and 30078 application data) to this
installation without NIP-42 AUTH, by relay and kind. That a relay serves them is itself an observation; collection never leaves
these kinds out.

```sql
-- 14. Relays that serve restricted kinds to an anonymous reader (collect.md#restricted): local sightings by live or req, without AUTH, per relay and kind
SELECT relay, kind, uniqExact(id) AS events, min(first_seen) AS first, max(first_seen) AS last
FROM bb.sighting
WHERE kind IN (4, 78, 1059, 30078) AND access = 'anon' AND method IN ('live', 'req') AND import_id IS NULL
  AND created_at >= 1793491200 AND created_at < 1796083200
GROUP BY relay, kind
ORDER BY relay, kind;
```

## Kinds that one-time keys sign

The kinds whose events are each signed by a fresh random key. Kinds 445 and 1059 are known: their keys are no authors in
any count. Another kind in this answer reads as many new authors, so it is worth a report.

```sql
-- 15. Kinds that one-time keys sign: more than 95% of their keys signed one event in all, and they are more than 1% of all keys; on one key in 16
WITH signers AS (
  SELECT pubkey, sum(events) AS signed, groupArray(kind) AS kinds FROM bb.author_kind WHERE pubkey < '1' GROUP BY pubkey)
SELECT kind, count() AS keys, round(countIf(signed = 1) / keys, 4) AS single_use,
       round(keys / (SELECT count() FROM signers), 4) AS share_of_keys
FROM signers ARRAY JOIN kinds AS kind
GROUP BY kind
HAVING countIf(signed = 1) > 0.95 * keys AND keys > 0.01 * (SELECT count() FROM signers)
ORDER BY keys DESC, kind;
```
