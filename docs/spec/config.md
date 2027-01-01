<a id="config"></a>
# Configuration

`prune` and `keep`, until their piece takes them. Every setting stands in `crates/bigbrotr/src/settings/table.rs`, and `bigbrotr settings --all` prints it.

<a id="prune-keep"></a>
## Freeing space: prune and keep

The file never deletes. To declare is reversible; to destroy is explicit. A typing error in the file never deletes data: what `[keep]` would take waits for a yes. No key acts on an event because its author took it back: only the command does ([Marked events](#marked)).

Statistics count what was observed. `prune` and `keep` remove rows from the record and from the locators, not from the statistics tables. `prune` says so before it asks. A table that is counted again counts only what the record still has. Two exceptions: `--author` takes that author out of them ([data.md#stays-removed](data.md#stays-removed)), and `--import` starts their rebuild without the rows of that import.

<a id="prune"></a>
### prune

`bigbrotr prune` deletes. It shows what it would delete, then asks for confirmation (the object name on a terminal, `--confirm=<name>` in a script). Grammar and output: [cli.md#prune](cli.md#prune).

| Form | Deletes | How space returns | From |
|---|---|---|---|
| `--before YYYY-MM` | events, sightings and transitions of whole `created_at` months before that month, and the `samples` of the `asked_at` months before it | at once: whole partitions go | v0.3 |
| `--kinds <list> [--to lean\|meta] [--before YYYY-MM]` | the stored rows of these kinds, or only their content (`--to lean`) or their content, signature and tags but `d` and `expiration` (`--to meta`) | when maintain compacts each partition it touched | v0.5 |
| `--marked --to lean\|meta` | of every event that is deleted, vanished or expired up to the last closed insert day: its content (`--to lean`), or its content, signature and tags but `d` and `expiration` (`--to meta`), for good; not of kinds 5 and 62, nor of what this installation signed | when maintain compacts each partition it touched | v0.5 |
| `--author <pubkey>` | every stored event of one author, with its sightings, transitions and `samples`; with none stored nothing, and what the author dated up to then stays away all the same | when maintain compacts each partition it touched | v0.5 |
| `--id <id>` | one event with its sightings, transitions and `samples` | when maintain compacts each partition it touched | v0.5 |

The rewriting forms delete rows with a lightweight delete, or with `--marked` write a row that wins over the old one ([data.md#marked-level](data.md#marked-level)); neither frees space by itself. Every prune writes a `prune_log` action; a partition with a `prune_log` action since its last compaction is compacted by maintain with `OPTIMIZE TABLE … PARTITION … FINAL`, under the same order and free-space rules as every compaction ([data.md#compaction](data.md#compaction)). So space returns after the prune, not when a partition happens to pass a part-count threshold.

`--kinds <list> --to lean|meta` writes the poorer copy first and then deletes the richer rows, partition by partition under the governor, so a crash between the two steps loses nothing ([data.md#prune](data.md#prune)). The rewrites that return space run under the history guard but never under the collection guard, smallest partition first, and only while free space minus the partition size stays above the engine refusal; each rewrite returns space before the next starts. `--marked` rewrites nothing itself, so it needs only the room of the rows it writes ([data.md#marked-level](data.md#marked-level)). So a full disk is freed by `--before` at once, and by the other forms as soon as free space is above the collection guard. Under it, or with no room for its next partition, a rewrite exits 1 (not enough disk) and changes nothing; one that loses its room between two partitions exits 1 too, with its row `running`, and the next prune or start of maintain with room goes on ([data.md#prune](data.md#prune)). `prune` and `status disk` say which forms free space now, and list the partitions that can be dropped now, with their sizes.

`prune` stops (exit 2) when the file still collects what it would delete:

- `--kinds <list>` while the file stores kind N at a level richer than the target (change `kinds` in `[keep]` first);
- `--before M` while history asks for months before M by `events` in `[keep]` (change it first);

The file has no author or id filter. What `--author` or `--id` removed stays away all the same: no copy of a relay and no import brings it back ([data.md#stays-removed](data.md#stays-removed)), and `prune` says so before it asks. `--marked` is refused by no value of the file.

<a id="marked"></a>**Marked events.** An event is marked when its author deleted it (a kind 5) or vanished (a kind 62 with `ALL_RELAYS`), or when its `expiration` passed. A mark is an observation beside the event: the event stays at the level of its kind, and every surface serves it as it is stored. `--marked --to lean|meta` is the one way to take the content of marked events out ([data.md#marked-level](data.md#marked-level)).

- The marks, and where and when the event was seen, stay, so the answers about deletion do not change. The requests (kinds 5 and 62) are never lowered, and neither are the events of a key that signs for this installation.
- An event that becomes marked after a run stays whole until the next run. The command says so before it asks. An operator who wants it again and again runs it from a timer, with `--confirm=marked`, once in 90 days (start value), not every day: the events that become marked in one day are in almost every month, so each run makes almost every month due for a compaction (its cost: [cli.md#prune](cli.md#prune)) and for a new base in the backup. A run each day would keep up to 35 copies of `events` at the backup target.
- When the content is gone from the disk and from the backups: [data.md#marked-gone](data.md#marked-gone). An operator who wants the whole record and a public face without the content of marked events runs two installations.

Each prune of a period leaves a `removed` marker ([data.md#prune](data.md#prune)). The marker is an input of the presence rule and of `bb.coverage`: a question about that period and that data answers `unknown` with the reason `removed` ([data.md#presence](data.md#presence)), never `absent`, "covered" or "zero". Sessions and census checks are never pruned, so past coverage stays readable.

<a id="keep"></a>
### keep

`[keep]` of `bigbrotr.toml` says what the record keeps. It is a wish: the rule in force is one row of PostgreSQL (`keep_rule`), and every writer goes by it.

- The first start puts the file in force. A later change that takes nothing away is in force at the next start, or at once with `apply`.
- A change that takes something away waits whole, for new events too, until a person says yes to it. `bigbrotr keep` shows the rule in force, that of the file, and what would go, counted at that minute; then it asks. In a script `--confirm=<code>` is the yes: a code fits one change of one rule, so an older one is refused.
- After the yes the rule goes on by itself. A time moves with the day. For a size `status` names the month that goes next, a day before.
- A month goes whole, the oldest first. For a size the 3 newest months never go, and a time below 3 months is an error.
- A date in the future, which anyone can write, moves nothing: a month counts as reached only when one of its events came in during it or later.
- What went does not come back by itself: history asks for nothing below the rule.

`prune` is beside it: it deletes what a person names, once.
