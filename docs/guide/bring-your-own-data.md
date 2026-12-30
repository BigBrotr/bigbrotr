# Bring your own data

You have Nostr events that another program collected. `bigbrotr import` puts them into the record of an installation.
They keep their source: every answer shows them as imported, never as collected by this installation, and
`bigbrotr prune --import 1` takes import 1 out again.

## Which form do you need

|You have|Do this|
|---|---|
| Events alone, one JSON object per line | `bigbrotr import events.jsonl --source my-archive`. No other step: the rest of this page is not for you |
| Events, and the relays that gave each one | Make a folder, as this page shows |
| A folder that `bigbrotr export` wrote | `bigbrotr import ./folder` |

## Make the folder

You need [DuckDB](https://duckdb.org), one program with no server. Work in an empty folder inside the install folder,
for example `mine`.

**1. Write your copies into `copies.jsonl`.** One line for each event on each relay that gave it: the event as the relay
sent it, with two more keys. `relay` is the URL of the relay. `seen` is when you got the copy, in seconds since 1970. An
event that two relays gave has two lines:

```json
{"id":"5c83…","pubkey":"a1b2…","created_at":1794787200,"kind":1,"tags":[["t","nostr"]],"content":"hello","sig":"9f02…","relay":"wss://one.example.com","seen":1794787202.25}
{"id":"5c83…","pubkey":"a1b2…","created_at":1794787200,"kind":1,"tags":[["t","nostr"]],"content":"hello","sig":"9f02…","relay":"wss://two.example.com","seen":1794787209}
```

**2. Save these lines as `make.sql`,** beside `copies.jsonl`. Change only the name, `My archive`:

```sql
CREATE TABLE copies AS
SELECT * FROM read_ndjson('copies.jsonl', columns = {
  id: 'VARCHAR', pubkey: 'VARCHAR', created_at: 'UBIGINT', kind: 'UINTEGER', tags: 'VARCHAR[][]',
  content: 'VARCHAR', sig: 'VARCHAR', relay: 'VARCHAR', seen: 'DOUBLE'});

-- each event once
COPY (
  SELECT id, any_value(pubkey) AS pubkey, any_value(created_at) AS created_at, any_value(kind) AS kind,
         any_value(tags) AS tags, any_value(content) AS content, any_value(sig) AS sig
  FROM copies GROUP BY id
) TO 'events' (FORMAT parquet, ROW_GROUPS_PER_FILE 8, OVERWRITE);

-- each relay of each event, with the first time that you got it there
COPY (
  SELECT id, any_value(created_at) AS created_at, any_value(kind) AS kind, relay AS url,
         'req' AS method, 'anon' AS access, to_timestamp(min(seen)) AS first_seen
  FROM copies GROUP BY id, relay
) TO 'sightings' (FORMAT parquet, ROW_GROUPS_PER_FILE 8, OVERWRITE);

-- the manifest names every file, with its rows, its size and its SHA-256
COPY (
  SELECT 'bigbrotr.export/1' AS format, {name: 'My archive'} AS source,
         list({path: filename, rows: num_rows, bytes: size, sha256: sha256(content)}) AS files
  FROM read_blob('*/*.parquet') JOIN parquet_file_metadata('*/*.parquet') ON filename = file_name
) TO 'MANIFEST.json';
```

**3. Run them in that folder:** `duckdb < make.sql`. It now holds `events`, `sightings` and `MANIFEST.json`: the
smallest folder that an import takes. After a change in `copies.jsonl`, run the same command again.

**4. Import it,** from the install folder: `bigbrotr import ./mine`. The command says what it found before it writes
anything: how many events, sightings and relays, which contents your configuration does not keep, and the space on the
disk. Ctrl-C is safe at any time, and the same command goes on.

## What the columns say

An import looks for these columns by their names and leaves every other one alone, so your files can hold more.

|File|Column|Value|
|---|---|---|
| `events` | `id`, `pubkey`, `sig` | hexadecimal, in lower case |
| | `created_at`, `kind` | whole numbers |
| | `tags` | a list of lists of text |
| | `content` | text |
| `sightings` | `id`, `created_at`, `kind` | those of the event |
| | `url` | the relay |
| | `method` | how you got the copy: `req` (you asked for stored events), `live` (a subscription brought it as it came), `neg` (NIP-77), `import` (you do not know) |
| | `access` | `anon`, or `auth` when the relay gave it only after you signed in (NIP-42) |
| | `first_seen` | a time with its date, in UTC |

A file has at most 1,000,000 rows, and 1 GB of them before compression. The lines above end a file in time for ordinary
notes. Are your contents large? Write a smaller number after `ROW_GROUPS_PER_FILE`. Every compression that DuckDB writes
is read but brotli.

## Read the end

The import computes the id of each event again and verifies its signature. Only a row whose `level` is `lean` or `meta`
comes in as the folder states it: its content is not there, so no id can be computed. Such a row needs the column
`received_bytes`, the size of the content that it had. The line `not verifiable` counts these rows.

The last lines say what came in. `✓` means that every row was right. `!` and exit code 3 mean that rows were wrong, or
that no row of a file came in: the lines under it count the reasons, and `rejects/` in the install folder has each wrong
row with its number.

|Reason|What to do|
|---|---|
| id mismatch, bad signature | The event is not the one that its author signed. Often a program changed the content or the tags: import what the relay sent |
| a URL that the URL rules refuse | It names no public relay: `localhost`, an address of a home network, a text that is no `wss://` or `ws://` URL |
| an event that is not stored | The sighting names an event that is not in the folder, that was rejected, or whose kind your configuration skips |
| a time before 1970 or after the cut | `first_seen` is wrong: `seen` counts seconds, not milliseconds |

## What stays in the folder

A folder that `bigbrotr export` wrote holds more than an import takes: the sessions, the checks and the statistics of the
other installation. They say what that installation asked and measured, so they do not become facts of yours. The line
`stays` of the import names them. Read them where they are: start `duckdb -init views.sql` in the folder. Its views are
those of `bigbrotr sql`, and a view that takes a parameter has one other sign:
`FROM bb.relay_day(relay := 'wss://one.example.com')` in the folder, and `=` in place of `:=` in `bigbrotr sql`.

## Your relays in this installation

A relay that is new here enters as `dormant`: the folder cannot prove that it answers now. With
`relays = "discovered"` the census checks it once a day and makes it `active` when it answers. Then collect reads it too.

Do you want an installation that asks no relay, and only holds what you import? Write `relays = []` under `[collect]` in
`bigbrotr.toml`, then run `bigbrotr config env` and start the services as always. Collect and census do not run then, and
`bigbrotr status` has no line of them: it shows how many events are stored, and your last import. The statistics count
what you imported. Where only a relay that was read here could answer, as for how late the events arrive, they say
`not collected`, and never 0.

## Say who made it

The name in the manifest is what every answer shows: `export:My archive`. Anyone can write any name. To let others check
that a folder is yours, sign it: put your public key beside the name, `{name: 'My archive', npub: 'npub1…'}`, and write
the file `MANIFEST.sig` after the manifest. It holds one line, 128 hexadecimal digits: the BIP-340 signature of the
SHA-256 of `MANIFEST.json`. `bigbrotr export` does this with the key of the installation, when it has one.

A signature proves that the holder of the key made this folder, and that no byte of it changed since: the manifest has the
SHA-256 of each file. An import refuses a folder whose signature does not hold.

**A signature does not prove that a relay ever had an event.** Each event with its content proves its author by its own
signature. Which relay gave it, and when, is the word of the person who made the folder. Import a folder when you would
believe that person.
