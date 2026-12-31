# Notes for the pieces of #2640

Not part of the product. This branch holds what was found on 31 December 2026, when the whole product (461 parts) was read and measured. The order of the work is #2640, the rules are `AGENTS.md` and `docs/LOOP.md` on `dev`.

**Everything here is a proposal.** Some reasons in it were wrong when they were looked at in the code. Read the code again and measure before you say or write anything.

| Piece of #2640 | Its design |
|---|---|
| 1 History that counts | `designs/subject-3.md`, `designs/subject-1-writer.md` |
| 2a Disk: statistics | `designs/subject-5.md`, `-tables`, `-columns` |
| 2b Disk: two copies of each batch | `designs/subject-1*.md` |
| 3 Live on more relays | `designs/subject-3-connections.md`, `designs/subject-9-settings.md` |
| 4 Remove without stopping | `designs/subject-8.md`, `designs/subject-1-writer.md` part 8 |
| 5 Who does something, 7 New questions | `designs/subject-5-questions.md` |
| 6 One truth | `designs/subject-7.md`, `designs/subject-9.md` |
| 8 Finding events | `designs/subject-6.md`, `-doors` |
| 9 Census | `designs/subject-4.md` |
| 10 Backup | `designs/subject-2-backup.md` |
| 11 Export and import | `designs/subject-8.md` |
| 12 Install and settings | `designs/subject-9.md`, `-settings` |
| The tests | `designs/subject-0.md`, `testing.md` |

- `parts.tsv`: each part of the product: what is proposed, why, what is lost, what must be tried first. `parts-by-piece.tsv`: the piece of each part.
- `faults/`: real faults of the past, each with what keeps it away. Each piece keeps a test for those of its own.
- `how-to-write.md`: twelve points on how the code is written, each with a good and a bad place of today.
- `study/`: the reading behind the designs.

**Void in the designs**: a new branch for everything, skeleton, areas, waves, authors and the "done when" of a wave. They come from a plan to write all of it at once, which the owner did not want. The work goes piece by piece.

Longer designs with their measurements are comments of 31 December in #2655, #3066, #3063, #2947, #3068, #3098, #3102.

## Work that was begun

| Where | What | For piece |
|---|---|---|
| PR #3127 | What an answer proves is one rule, and history gets past what stopped it | 1 |
| PR #3126 | A statistic says what the record has | 2a |
| Branches `3102-count`, `3102-form` | The arrival spread in a new frame, and a trial of a question as data | 2a, 5 |
| PR #3131 | A test world with a known truth | the tests |
| Branch `fill-3098` | The mark of the filled database is made by the build | the tests |
| Branch `testkit-views`, `two-flaky-tests` | Repairs of tests, not checked whole | the tests |
| Branch `export-marks-null` | The export has the marks that can be unknown (#3038) | 0, 11 |
| Branch `3038-three-bounds-2` | The count and the dates of a relay's events end no role (#3038) | 0, 9 |

Nothing in them has to be kept because it is written.
