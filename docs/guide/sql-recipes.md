# SQL recipes

Most questions have a page, and a command with the same answer: `./bigbrotr --help` lists them. Here are some that only SQL
answers. Give a query to `./bigbrotr sql "…"`, with your own kinds and times in the place of the examples: a time of an event
(`created_at`) is in seconds since 1970, and `date -ud 2026-11-01 +%s` gives one.

They read the events and the copies themselves, so give them a range of `created_at` as here. Without one they read the whole
record, and stop at the time limit of a reader.

**They run on an export too.** In a folder that `./bigbrotr export --to DIR` wrote, type `duckdb -init views.sql`
([DuckDB](https://duckdb.org)): each table has the name that it has here.

[Questions and views](sql-questions.md) names the view for every other question. [Reference analyses](reference-analyses.md) are
eight queries on one study, and the way to look for a part of a word: `events --search` finds whole words.

## What authors want deleted { #deletions }

The events of a month that their author asked to delete (NIP-09), or that a request to vanish of their author names (NIP-62),
by kind. They stay in the record, and the two marks say what was asked. A mark is empty until the first day is counted.

```sql
-- Events of 2026-11 that their author wants deleted, by kind
SELECT kind, count(*) AS events, sum(deletion_requested) AS deletion_requested, sum(vanish_requested) AS vanish_requested
FROM bb.events
WHERE created_at >= 1793491200 AND created_at < 1796083200
GROUP BY kind ORDER BY events DESC, kind;
```

## Private kinds that a relay gives to anyone { #private-kinds }

Direct messages (kind 4), gift wraps (1059) and the data of applications (78 and 30078) are for their parties. These relays gave
them to this installation, which had not logged in (NIP-42).

```sql
-- Relays that gave private kinds of 2026-11 without a login
SELECT relay, kind, count(DISTINCT id) AS events, min(noticed_at) AS first, max(noticed_at) AS last
FROM bb.copy_changes
WHERE kind IN (4, 78, 1059, 30078) AND state <> 'not_found' AND method IN ('live', 'req') AND NOT with_auth
  AND created_at >= 1793491200 AND created_at < 1796083200
GROUP BY relay, kind ORDER BY relay, kind;
```

## Kinds that one-time keys sign { #one-time-keys }

Some programs sign each event with a new key, and a count of authors then counts programs. The counts of BigBrotr leave the
keys of kinds 445 and 1059 out. Another kind in this answer is worth a [report](https://github.com/BigBrotr/bigbrotr/issues).
This one reads a table that is counted once a day, so it needs no time.

```sql
-- Kinds of which more than 95 % of the keys signed one event in all, and that more than 1 % of the keys use; one key in 16
WITH signers AS (SELECT pubkey, sum(events) AS signed FROM bb.author_kinds WHERE pubkey < '1' GROUP BY pubkey)
SELECT k.kind AS kind, count(*) AS keys, round(sum(CASE WHEN s.signed = 1 THEN 1 ELSE 0 END) / count(*), 4) AS signed_once,
       round(count(*) / (SELECT count(*) FROM signers), 4) AS share_of_keys
FROM bb.author_kinds AS k JOIN signers AS s ON k.pubkey = s.pubkey
WHERE k.pubkey < '1'
GROUP BY k.kind
HAVING sum(CASE WHEN s.signed = 1 THEN 1 ELSE 0 END) > 0.95 * count(*) AND count(*) > 0.01 * (SELECT count(*) FROM signers)
ORDER BY keys DESC, kind;
```

## A sample { #sample }

An id is a hash, so its first characters are random: `id < '1'` is one event in 16, `id < '04'` one in 64, and the same events
each time. It prefers no author, no relay and no time, so a share in the sample is the share in the whole, with the error of a
sample of that size. Add the condition to any query that takes too long.

```sql
-- One note in 16 of 2026-11: how many, and the share of them that has a tag
SELECT count(*) AS notes,
       round(avg(CASE WHEN CAST(tags AS VARCHAR) = '[]' THEN 0 ELSE 1 END), 4) AS with_tags
FROM bb.events
WHERE kind = 1 AND created_at >= 1793491200 AND created_at < 1796083200 AND id < '1';
```
