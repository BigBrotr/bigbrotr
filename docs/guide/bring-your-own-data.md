# Bring your own data

You have Nostr events that another program collected. `bigbrotr import` puts them into the record of an installation.
They keep their source: every copy has the number of its import, never that of a relay that this installation read, and
`bigbrotr prune --import 1` takes import 1 out again.

## Events alone

Put the file into the install folder, one event as a JSON object on each line, as relays send it, `nak` prints it and
most tools write it:

```
bigbrotr import events.jsonl
```

The file can be packed with Zstandard (`events.jsonl.zst`), and a folder of such files is one import. From another disk or
another machine, send the file by standard input and give it a name:

```
bigbrotr import - --name my-archive < /mnt/big/events.jsonl.zst
```

The import computes the id of each event again and verifies its signature. An event that the record has already counts
once. Ctrl-C is safe at any time, and the same command goes on. A file of any size takes the same memory.

## Events, and the relays that had them

A line can say where you saw the event, and when you saw it there first and last, in milliseconds since 1970. Add one
key, `relays`, to the event:

```json
{"id":"5c83…","pubkey":"a1b2…","created_at":1794787200,"kind":1,"tags":[["t","nostr"]],"content":"hello","sig":"9f02…","relays":[{"url":"wss://one.example.com","first_seen_ms":1794787202250,"last_seen_ms":1796000000000},{"url":"wss://two.example.com","first_seen_ms":1794787209000}]}
```

`last_seen_ms` can be absent. You do not know the times? Write the URLs alone, `"relays":["wss://one.example.com"]`: then
the time is that of the import.

## From tables, with DuckDB

[DuckDB](https://duckdb.org) is one program with no server. It reads CSV, Parquet, JSON and the files of many databases,
and writes such lines. For example, your copies are in `copies.parquet`, one row for each event on each relay: the
columns of the event, `tags` as the text of its JSON, `relay`, and `seen`, the seconds since 1970 when you got it there:

```sql
COPY (
  SELECT id, any_value(pubkey) AS pubkey, any_value(created_at) AS created_at, any_value(kind) AS kind,
         any_value(tags)::JSON AS tags, any_value(content) AS content, any_value(sig) AS sig,
         list({url: relay, first_seen_ms: first, last_seen_ms: last}) AS relays
  FROM (
    SELECT id, relay, any_value(pubkey) AS pubkey, any_value(created_at) AS created_at, any_value(kind) AS kind,
           any_value(tags) AS tags, any_value(content) AS content, any_value(sig) AS sig,
           (min(seen) * 1000)::BIGINT AS first, (max(seen) * 1000)::BIGINT AS last
    FROM 'copies.parquet' GROUP BY id, relay)
  GROUP BY id
) TO 'my-archive.jsonl.zst' (FORMAT json, COMPRESSION zstd);
```

Save it as `lines.sql`, run `duckdb < lines.sql`, then `bigbrotr import my-archive.jsonl.zst`. Three things to look at:

- `id`, `pubkey` and `sig` are hexadecimal in lower case. Are they bytes in your table? Write `lower(hex(id))`.
- `tags` is a list of lists. Is it a list already, and no text? Leave `::JSON` out.
- `created_at` is in seconds, and `first_seen_ms` in milliseconds.

## From an export of another installation

The lines of `bigbrotr export` are such a file, and `--with-relays` gives them the relays with their times:

```text
./bigbrotr export --jsonl --with-relays --to lines     # there
./bigbrotr import lines --name their-archive           # here
```

You have only the tables of its folder, `events` and `copy_changes`? They make the same lines. In the folder:

```sql
COPY (
  SELECT e.id, e.pubkey, e.created_at, e.kind, e.tags, e.content, e.sig, c.relays
  FROM 'events/*.parquet' AS e
  JOIN (
    SELECT id, list({url: url, first_seen_ms: first, last_seen_ms: last}) AS relays
    FROM (SELECT id, url, epoch_ms(min(noticed_at)) AS first, epoch_ms(max(noticed_at)) AS last
          FROM 'copy_changes/*.parquet' WHERE import_id IS NULL AND change_number % 2 = 0 GROUP BY id, url)
    GROUP BY id) AS c USING (id)
  WHERE e.level = 'full'
) TO 'lines.jsonl.zst' (FORMAT json, COMPRESSION zstd);
```

## Read the end

```
import 1 is complete: my-archive, 1 file
new        3,103,208 events
there      6,776,751 events before
relays     14,220,871 copies that the lines name, kept as the word of this import
refused    1,201: the id is not that of the event: something was changed, or its text is missing
           the lines are in rejects/1.jsonl
undo       bigbrotr prune --import 1
```

A wrong line stops nothing: it is left out, and the command ends with exit code 3.

|What it says|What to do|
|---|---|
| the id is not that of the event, the signature is wrong | It is not the event that its author signed. Often a program changed the content or the tags: import what the relay sent |
| a field of a wrong form | Look at the line in `rejects/1.jsonl`: an id in capitals, or tags that are a text |
| left out: no relay, or a time that cannot be | The URL names no public relay (`localhost`, an address of a home network), or the last time is before the first, or still to come |
| not kept | `[collect.kinds]` of your `bigbrotr.toml` leaves the kind out, or a person removed the event with `bigbrotr prune` |

## Who says so

Each event proves its author by its own signature, whoever gives it to you. Which relay had it, and when, is the word of
the person who made the file: no signature proves it. Import those when you would believe that person. Every answer can
tell them from what this installation saw itself: their `import_id` is the number of the import.

## Your relays in this installation

A relay that is new here enters as `dormant`: a file cannot prove that it answers now. With `relays = "discovered"` the
census checks it once a day and makes it `active` when it answers. Then collect reads it too.

Do you want an installation that asks no relay, and only holds what you import? Write `relays = []` under `[collect]` in
`bigbrotr.toml`, then run `bigbrotr config env` and start the services as always. Collect and census do not run then, and
`bigbrotr status` has no line of them: it shows how many events are stored, and your last import. The statistics count
what you imported. Where only a relay that was read here could answer, as for how late the events arrive, they say
`not collected`, and never 0.
