# SQL recipes

Each recipe answers one question with the `bb.*` views. Run it as the read-only user `reader`, for example with
`./bigbrotr sql "…"`, and put your own ids, public keys, tag values and times in the place of the examples. A time of an
event (`created_at`) is in seconds since 1970: `date -ud 2026-11-01 +%s` gives one.

**They run on an export folder too.** A folder that `./bigbrotr export` wrote has the same views for
[DuckDB](https://duckdb.org): type `duckdb -init views.sql` in it. Between the brackets of a view, write `:=` in the place of
`=` there: `bb.events_of(author := '…', kinds := [])`. A recipe whose first line says "ClickHouse only" needs a view or a
function that a folder does not have. A test runs all the others on both and compares the rows.

A page and a command name a recipe by its number, which stays the same: "SQL recipe 13". Three groups, by what a read costs:

- [Look something up](#look-something-up): one event, one author, one tag. Milliseconds.
- [Read a statistic](#read-a-statistic): numbers that a job counts once a day, so there are none on the first day.
  Milliseconds.
- [Scan the record](#scan-the-record): everything else, over `bb.event` and `bb.sighting`. Always give a range of
  `created_at`, as the recipes do, and a kind where you can: a scan with neither reads the whole record, and stops at the
  time limit of `reader`.

[Questions and views](sql-questions.md) names the view for each question, and [Reference analyses](reference-analyses.md) are
eight larger queries.

## Look something up

### 1. One event by id { #1 }

The event with this id: its author, kind, time, storage level and the start of its content.

```sql
-- 1. One event by id
SELECT id, pubkey, kind, created_at, level, substring(content, 1, 48) AS content
FROM bb.event_by_id(id = '9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b');
```

### 2. Where an event was seen { #2 }

The relays that had the event, how each copy came, when it was first seen, and how long after its `created_at` a live copy
came.

```sql
-- 2. Which relays had it, seen when
SELECT relay, method, first_seen, round(delay_ms / 1000, 2) AS delay_s
FROM bb.sightings_of(id = '9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b')
ORDER BY first_seen, relay LIMIT 6;
```

### 3. The latest profile of an author { #3 }

The newest stored profile (kind 0) that is not dated more than a day ahead of now: the name and the NIP-05 address in it.

```sql
-- 3. The latest profile of an author · ClickHouse only
SELECT created_at, JSONExtractString(content, 'name') AS name, JSONExtractString(content, 'nip05') AS nip05
FROM bb.events_of(author = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742', kinds = [0])
WHERE created_at <= toUnixTimestamp(now()) + 86400
ORDER BY created_at DESC, id LIMIT 1;
```

### 4. Summary of an author { #4 }

What an author signed, by kind: how many events, and the first and the last `created_at`.

```sql
-- 4. Summary of an author
SELECT kind, count(*) AS events, min(created_at) AS first, max(created_at) AS last
FROM bb.events_of(author = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742', kinds = [])
GROUP BY kind ORDER BY events DESC, kind;
```

### 5. Who mentions a public key { #5 }

The events since 2026-11-01 that tag a public key with `p`, and their authors, by kind.

```sql
-- 5. Who mentions a public key, by kind, since a day
SELECT kind, count(*) AS events, count(DISTINCT pubkey) AS authors
FROM bb.tagged(name = 'p', value = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742')
WHERE created_at >= 1793491200
GROUP BY kind ORDER BY events DESC, kind;
```

### 6. Trend of a hashtag { #6 }

The events with the hashtag `t`, day by day (UTC).

```sql
-- 6. Trend of a hashtag, day by day
SELECT DATE '1970-01-01' + CAST(floor(created_at / 86400) AS INTEGER) AS day, count(*) AS events
FROM bb.tagged(name = 't', value = 'bitcoin')
WHERE created_at >= 1796083200 AND created_at < 1796774400
GROUP BY day ORDER BY day;
```

## Read a statistic

### 7. On how many relays the events of a month are { #7 }

For each kind and each number of relays, the events of the month that were seen on that many relays at any time.
`relays_covered` of the `relays_collected` were asked for the whole month: read the numbers against it
([How many relays could have had it?](coverage.md)).

```sql
-- 7. On how many relays an event was seen at any time, by kind, in one month, with the relays that covered it
SELECT kind, relays, events, relays_covered, relays_collected
FROM bb.replication
WHERE month = DATE '2026-11-01' AND kind IN (0, 1, 3, 7, 10002)
ORDER BY kind, relays;
```

### 9. How much history a relay gave { #9 }

The covered share of each month, by method: `req` asks for page after page, `neg` compares lists of ids (NIP-77). A month
with no session that ended well is unknown, not empty, and NULL is a month that your configuration does not ask for.

```sql
-- 9. Coverage of a relay's history, per month · ClickHouse only
SELECT month, method, covered_s / nullIf(window_s, 0) AS covered, statuses
FROM bb.coverage_month WHERE relay = 'wss://relay.primal.net'
ORDER BY month DESC, method LIMIT 12;
```

### 15. Kinds that one-time keys sign { #15 }

The kinds whose events are each signed by a fresh random key. Kinds 445 and 1059 are known: their keys are no authors in
any count. Another kind in this answer reads as many new authors, so it is worth a
[report](https://github.com/BigBrotr/bigbrotr/issues).

```sql
-- 15. Kinds that one-time keys sign: more than 95% of their keys signed one event in all, and they are more than 1% of all keys; on one key in 16
WITH signers AS (SELECT pubkey, sum(events) AS signed FROM bb.author_kind WHERE pubkey < '1' GROUP BY pubkey)
SELECT k.kind AS kind, count(*) AS keys, round(sum(CASE WHEN s.signed = 1 THEN 1 ELSE 0 END) / count(*), 4) AS single_use,
       round(count(*) / (SELECT count(*) FROM signers), 4) AS share_of_keys
FROM bb.author_kind AS k JOIN signers AS s ON k.pubkey = s.pubkey
WHERE k.pubkey < '1'
GROUP BY k.kind
HAVING sum(CASE WHEN s.signed = 1 THEN 1 ELSE 0 END) > 0.95 * count(*) AND count(*) > 0.01 * (SELECT count(*) FROM signers)
ORDER BY keys DESC, kind;
```

## Scan the record

### 16. The events of a month with their relays { #16 }

One row for each relay that had an event: what a table of events and relays needs. `bb.sighting` has a row for each way in
which a relay gave a copy, live and later in the history, so the recipe groups them and takes the first time. The join is on
`created_at` and `id` together: the copies are sorted by both, and a join on `id` alone reads more.

```sql
-- 16. The articles of 2026-11 with each relay that had them
SELECT e.created_at AS created_at, e.id AS id, e.pubkey AS pubkey, s.relay AS relay, min(s.first_seen) AS first_seen
FROM bb.event AS e JOIN bb.sighting AS s ON s.created_at = e.created_at AND s.id = e.id
WHERE e.kind = 30023 AND e.created_at >= 1793491200 AND e.created_at < 1796083200
  AND s.kind = 30023 AND s.created_at >= 1793491200 AND s.created_at < 1796083200
GROUP BY e.created_at, e.id, e.pubkey, s.relay
ORDER BY created_at, id, relay LIMIT 100;
```

### 17. What entered after a day { #17 }

The events of a month that entered this installation after an insert day, by the day on which they came. With the last whole
day that you read in the place of the example, it is what is new for you. `insert_day` is the clock of this host;
`created_at` is what the author wrote.

```sql
-- 17. The events of 2026-11 that entered after insert day 2026-12-01, by day and kind
SELECT insert_day, kind, count(*) AS events
FROM bb.event
WHERE created_at >= 1793491200 AND created_at < 1796083200 AND insert_day > DATE '2026-12-01'
GROUP BY insert_day, kind ORDER BY insert_day, kind;
```

### 18. A uniform sample { #18 }

An id is a hash, so its first characters are random: `id < '1'` is one event in 16, `id < '04'` one in 64, and the same
events each time. No author, relay or time is preferred, so a share in the sample is a share in the whole, with the error of a
sample of that size. A note at the level `meta` was stored without its tags, so it is in no share.

```sql
-- 18. A sample of one note in 16 of 2026-11: how many there are, and the share of them that has a tag
SELECT count(*) AS notes,
       round(avg(CASE WHEN level = 'meta' THEN NULL WHEN CAST(tags AS VARCHAR) = '[]' THEN 0 ELSE 1 END), 4) AS with_tags
FROM bb.event
WHERE kind = 1 AND created_at >= 1793491200 AND created_at < 1796083200 AND id < '1';
```

### 8. Publication delay { #8 }

How long events took from their `created_at` to the first live copy here, by kind. Only live copies of this
installation count; gift wraps (kind 1059) are left out, because their `created_at` is random on purpose.

```sql
-- 8. Publication delay, live sightings only, by kind, gift wraps left out · ClickHouse only
SELECT kind, round(quantile(0.5)(d), 2) AS p50_s, round(quantile(0.95)(d), 1) AS p95_s,
       countIf(d < -60) AS future_dated, count() AS events
FROM (SELECT id, kind, (toUnixTimestamp64Milli(min(first_seen)) - any(created_at) * 1000) / 1000 AS d
      FROM bb.sighting WHERE method = 'live' AND import_id IS NULL AND kind != 1059 AND created_at >= 1796083200 AND created_at < 1796774400 GROUP BY id, kind)
GROUP BY kind ORDER BY events DESC LIMIT 5;
```

### 10. A word in the content { #10 }

The events of a kind whose content holds a word, in any case, and their authors.

```sql
-- 10. A word in the content: always with a kind and a time range
SELECT count(*) AS hits, count(DISTINCT pubkey) AS authors
FROM bb.event WHERE kind = 1 AND created_at >= 1790812800 AND content ILIKE '%negentropy%';
```

### 11. Events that a request marks { #11 }

The events of one month that a deletion request (NIP-09) or a request to vanish (NIP-62) of their author marks, by
kind. The record keeps them; the marks say what was asked. An empty value is "not known": a job reads the requests once a
day, and it has not read a day yet.

```sql
-- 11. Events of one month in the record that a deletion (NIP-09) or vanish (NIP-62) request marks
SELECT kind, sum(deletion_requested) AS deletion_requested, sum(vanish_requested) AS vanish_requested,
       count(*) AS events
FROM bb.event WHERE created_at >= 1793491200 AND created_at < 1796083200
GROUP BY kind ORDER BY events DESC, kind LIMIT 10;
```

### 12. Active authors at an earlier cut { #12 }

The authors with an event in the month, as the record was at the end of an insert day. A group message (kind
445) and a gift wrap (kind 1059) are each signed by a fresh random key, so they make no author. For the record as it is
now, `bb.active_authors` answers in milliseconds.

```sql
-- 12. Monthly active authors of 2026-11 as of the end of insert day 2026-12-01; one-time keys are not authors
SELECT count(DISTINCT pubkey) AS authors
FROM bb.event WHERE created_at >= 1793491200 AND created_at < 1796083200 AND kind NOT IN (445, 1059)
  AND insert_day <= DATE '2026-12-01';
```

### 13. Events that two relays share, at an earlier cut { #13 }

The events of the month that both relays had, as this installation had seen it at the end of an insert day. For the
record as it is now, `bb.overlap` answers in less than a second.

```sql
-- 13. Events of 2026-11 held by two relays, as of the end of insert day 2026-12-01
SELECT count(*) AS shared FROM (
  SELECT id FROM bb.sighting
  WHERE created_at >= 1793491200 AND created_at < 1796083200 AND import_id IS NULL AND insert_day <= DATE '2026-12-01'
    AND relay IN ('wss://relay.damus.io', 'wss://nos.lol')
  GROUP BY id HAVING count(DISTINCT relay) = 2) AS both_had;
```

### 14. Restricted kinds served without a login { #14 }

The relays that gave restricted kinds (4 direct messages, 1059 gift wraps, 78 and 30078 application data) to this
installation with no login (NIP-42 AUTH), by relay and kind. That a relay serves them to a stranger is itself something to
know.

```sql
-- 14. Relays that serve restricted kinds to an anonymous reader: local sightings by live or req, without AUTH, per relay and kind
SELECT relay, kind, count(DISTINCT id) AS events, min(first_seen) AS first, max(first_seen) AS last
FROM bb.sighting
WHERE kind IN (4, 78, 1059, 30078) AND access = 'anon' AND method IN ('live', 'req') AND import_id IS NULL
  AND created_at >= 1793491200 AND created_at < 1796083200
GROUP BY relay, kind
ORDER BY relay, kind;
```
