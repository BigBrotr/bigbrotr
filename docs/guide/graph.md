# The follow graph

Who follows whom, now and in the past, as files for a graph tool, a notebook or [DuckDB](https://duckdb.org). BigBrotr draws no
graph: it has millions of keys, and a picture of them says nothing.

```text
./bigbrotr export --out graph --kinds 3 --graph
```

The folder has the follow lists (kind 3), and four tables of the whole installation, each a folder of Parquet files:

| Table | One row for each |
|---|---|
| `follows` | follow of today: `followed`, `follower` |
| `follow_span` | follow with its time: `t_from`, and `t_to` when it ended. And one for each list, with no `followed`: leave these out of a count |
| `rank` | key of the newest ranking, with its place, its rank and the counts beside it |
| `rank_runs` | ranking that was made, with its seeds |

`rank` and `rank_runs` are there when you have [seeds](ranking.md). All keys are 64 hex characters. An export of everything,
with no `--kinds`, has these tables too.

Go into the folder, start `duckdb -init views.sql`, and ask. A test runs these three on a folder that an export wrote.

**Who followed a key at a time**, here on 2026-11-01. The time is in seconds since 1970 (`date -ud 2026-11-01 +%s`):

```sql
-- 1. The followers of a key at a time
SELECT follower, t_from, t_to
FROM read_parquet('follow_span/*.parquet')
WHERE followed = '74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742'
  AND t_from <= 1793491200 AND (t_to IS NULL OR t_to > 1793491200)
ORDER BY t_from, follower;
```

**A list of edges**, as most graph programs read it: one line for each follow, from the follower to the followed key.

```sql
-- 2. The edges of the follow graph as CSV
COPY (SELECT follower AS source, followed AS target FROM read_parquet('follows/*.parquet') ORDER BY source, target)
TO 'edges.csv';
```

**How many follows go both ways:**

```sql
-- 3. Pairs of keys that follow each other
SELECT count(*) AS pairs
FROM read_parquet('follows/*.parquet') AS a JOIN read_parquet('follows/*.parquet') AS b
  ON a.follower = b.followed AND a.followed = b.follower
WHERE a.follower < a.followed;
```

What a follow of the past can and cannot say: [Follow history](ranking.md#history).

On the installation the same tables are the views `bb.follows`, `bb.follow_span`, `bb.rank` and `bb.rank_runs`
([Questions and views](sql-questions.md)).
