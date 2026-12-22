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

## A word in the content

The events of a kind whose content holds a word, in any case, and their authors.

```sql
-- 10. A substring search in the content (q-88): always with a kind and a time range
SELECT count() AS hits, uniqExact(pubkey) AS authors
FROM bb.event WHERE kind = 1 AND created_at >= 1790812800
  AND positionCaseInsensitive(content, 'negentropy') > 0;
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
