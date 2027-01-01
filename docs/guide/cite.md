# How to cite

A number without its day, its source and its coverage cannot be checked. BigBrotr writes the line for you, for a statistic and
for a folder of data. Copy it as it is.

## A number

Add `--cite` to a question:

```text
./bigbrotr stats replication --month 2026-11 --kinds 1 --cite
```

The line stands under the answer. On a page of the browser it is in the part "Cite, download, query", and in the API it is the key
`cite`. An example:

<!-- cite: stats.replication -->

| Part | It says |
|---|---|
| the name and the `npub` | which installation counted. Two installations give two numbers, and both can be right |
| the version of BigBrotr, `config`, `schema` | the program and its settings |
| `as of insert day` | the last day that is in the number. Later days bring more events of the same month |
| `map` | the version of the [relay map](not-known.md#two-names-of-one-relay) |
| `imports` | the imports whose events are in it |
| `relays covered` | how much was read: [How many relays could have had it?](coverage.md) |
| the command | asks the same installation again; with `--as-of` the number is the same |

**The name.** Give your installation one before you publish a number: `name` under `[identity]` in `bigbrotr.toml`. Without it the
line has the `npub` alone.

**Asked again later.** With `--as-of` most questions give the number of that day again, for 90 days at least and for the last day of each
month after that. Some keep only their newest state: `authors`, `author-volume`, `overlap`, `deletion-compliance`,
`no-holder-left`, `selective-absence`, `relay-reach`, `relay-census`, `one-group`, the ranking, and `replication` with a
`--count-by` of `held_at_last_audit` or `content_groups`. Their line has no `--as-of`. To have such a number later, save the
document today (`--json`). Two of them can also be counted from the record: the
[authors](sql-recipes.md#12), and the
[events that two relays share](sql-recipes.md#13).

## A folder of data

`./bigbrotr export --to DIR` writes the line to cite into `README.md` of the folder:

```text
observatory (npub16277…af3ram) · bigbrotr 0.4.0 · export of kind=1,7 since=2026-11 until=2026-11 · 2026-12-09
```

The folder can prove itself. `checksums.txt` has the SHA-256 of each file, and `checksums.signed.json` is a Nostr event of your
installation over it, signed with the key of the `npub` of the line. So publish the whole folder, and cite the line with the
place where the folder is. The secret paths of paid relays are never in it.

Do not give the command again for a folder that you published: it writes what changed since.

## Events of others

The events are signed by their authors, and each one proves itself: cite it by its id. That an event was public does not say that its
author wants to be in a study. A paper rarely needs a name: use the counts.
