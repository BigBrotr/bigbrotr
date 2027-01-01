# How to cite

A number without its source and its day cannot be checked. BigBrotr writes the line for you, for a statistic and for a folder of
data.

## A number

`./bigbrotr data --cite` prints it, and the page Data has it:

```text
Lowmarsh, an installation of BigBrotr 0.5.0. As of 30 Dec 2026.
https://lowmarsh.example/v1/statistic/copies-per-event?as_of=2026-12-30
```

Write the word of your [statistic](methods.md) in the place of `copies-per-event`.

| Part | It says |
|---|---|
| the name | which installation counted. Two installations give two numbers, and both can be right |
| the version | the program that counted. A later one can count in another way |
| as of | the last day that is in the number. Later days bring more events of the same month |
| the address | asks the same installation again, and gives the numbers of that day |

The name and the address are `name` under `[identity]` and `url` under `[serve]` in `bigbrotr.toml`: set both before you publish a
number. Say too how much was read: [How many relays could have had it?](coverage.md)

**Asked again later.** `--as-of 2026-12-31`, in an address `as_of`, gives the number of that day: of each of the last 90 days, and of
the last day of each month. The ranking, the followers and the relays that are online are of now alone. To have those later,
save the answer today (`--json`).

## A folder of data

`./bigbrotr export --to DIR` writes the line into `README.md` of the folder. The folder can prove itself: one file has the sum of
each other one, and a Nostr event of your installation signs it, so the line names a folder that nobody can change. `README.md`
has the two commands that check it. So publish the whole folder, and cite the line with the place where the folder is. The secret
paths of paid relays are never in it.

Do not give the command again for a folder that you published: it writes what changed since.

## Events of others

The events are signed by their authors, and each one proves itself: cite it by its id. That an event was public does not say that its
author wants to be in a study. A paper rarely needs a name: use the counts.
