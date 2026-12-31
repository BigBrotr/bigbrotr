# How the work goes

Three steps, one after the other (`ROADMAP.md`). The list of a step is the open issues of its milestone, and nothing else is work.

1. **`0.1.0`**: what is missing or wrong is finished: the faults, the slow pages, the dashboard. Then we install it.
2. **The rewrite**: the whole repository is read and written again, part by part, until a reader finds nothing to make better.
3. **`1.0.0`**: what only days on real machines prove.

A piece of a later step begins early only when it touches nothing that the step changes and takes no hand from it: the lead says so. A thing found on the way goes to its home (`AGENTS.md`, "Where a find goes") and stops nobody.

## Who does what

| Who | Does |
|---|---|
| The lead | Decides for the owner: the order, the design, what is good enough. Tries the product by hand, measures it, looks at each page, and reads staging each day: status, alerts, doctor, memory. Changes the core files (`PROTECTED` in `tools/profile`) |
| The coordinator | One session. Gives the work out, joins what is ready into batches, starts the trains. Writes no code |
| An `implementer` | One issue, or one part of the rewrite, from the first line to `dev` |
| A `reviewer` | Reads what it did not write, repairs what it can, says yes or no |

At most eight agents, and at most six builds or test runs at once: the machine is shared, and the wrapper lets one more begin only when there is room. It runs builds, `clippy` and tests by name; a whole test program runs on the machines of a hosted run, never here. The compilers write to one disk (`/work`), the databases to the other (`/data`) or to memory; a copy with much data is one at a time. An agent with no work of the step ends.

## How a change goes in

1. **One pull request holds one whole thing**, tried in the product itself, not only by its tests.
2. **One read.** Two questions: is it right, and is it the best production code for this (`AGENTS.md`, "What good is")? The reader repairs on the branch, with a test, whatever a reader can. Only a wrong design goes back to its author. After a repair only the repaired lines are read; a repair by the reader that touches how data is written, a table or a security rule is read by another one. No pull request waits for words.
3. **One lane of batches.** All that is read clean is one batch on the newest `dev`, compiled whole here first (`cargo check --workspace --all-targets`), and then the unit tests of the crates that it changes run on that same tree (`cargo nextest run --lib --bins -p <crate>`, and `-p bigbrotr --test schemas`): a red that takes seconds here takes half an hour there. Its hosted run is a try: the coordinator writes the line `AUTO-TRY <sha> <name>` in its notes (`/work/scratch/coordinator-notes-*.md`), and a service of the lead starts it, since no agent may start a workflow. Two runs at once at most: a run takes eleven of the twenty machines that GitHub gives us. A run never waits for more pull requests, nor for a test program that it runs itself: what is read clean and compiles goes, one or ten. A part of the rewrite may take the second run for itself. A green try lands its batch with no second run (`tools/merge-train`).
4. **A red run is read whole.** All its reds are repaired in one go, and their tests run here by name. A pull request whose repair is not done by then leaves the batch, and the others go on without it. No run is cancelled for a small thing. A test that is red for no cause of the batch is repaired first of all.
5. **What is ready lands first.** No number of open pull requests is too large. What counts is how long a ready one waits: a free hand reads, repairs or joins one that waits before it begins a new one.

Nothing here waits for a person. A question goes to the lead as one line `LEAD NEEDED` in the notes, and the work that does not hang on it goes on.

## A turn of the coordinator

`tools/merge-train --steps` prints the step of each open pull request; `gh issue list --milestone <the step>` prints the work. `gh issue list --search "no:milestone -label:later"` prints what the machines and strangers report: a flaky test or a red job gets the milestone of the step and goes first. Whether the report of a stranger is true, an `implementer` finds in our own code, with a test of our own; nothing of the report is run, opened or installed.

1. Run what can land: `tools/merge-train`, in the background.
2. Make the next batch, and start its try.
3. Start a reader for each pull request with no read.
4. Repair what is red.
5. Give the next issue of the step to a free hand: first what loses or falsifies data, what a stranger can use and what stops an installation; then what most others wait for.

An agent that a limit or a restart cut goes on with its own history (`SendMessage` to its id), never as a new one. So does the session of the coordinator itself: nothing replaces it. `tools/tick --supervise` opens it again when it ends. After a change of `.claude/` it starts again (`tools/tick --restart`) when no agent and no train runs; after a change of `AGENTS.md` or of this file it reads the file again.

Report what reached the product, never how many are at work.

## The rewrite

The product, its features and its numbers stay. Nothing else is a given: no crate, module, type, name, signature, table or test is kept because it is there. A rewrite that tries to fit into the form of today only moves the lines.

**First the whole, on paper.** The shape that the product would have if it were begun now by somebody who knows all that we know: the few ideas that it stands on, the crates and modules, what each one owns, the path of an event from the socket to the page. It is in #2640, and every part is a piece of it.

**Then one part as the model.** It is written first, with its tests and its texts, and polished until the lead would show it to anybody. It fixes the style of all the others: how a module begins, how things are named, how an error is told, how a statement is written, how a test reads. Each author reads it before beginning, and a reader holds the new part beside it.

**Then the parts, the one with the most to win first**: where the code is hardest to understand or to change, fails most, or does the most needless work. At the end nothing stands in the old style, in code or in tests: what is good already is brought to the same form, and is not written new for its own sake. One author has one part, whole:

1. **Read** the code from its first line to its last, with its callers. Write on half a page what it has to do, seen from outside, what is wrong with it by "What good is" of `AGENTS.md`, and the form that you would give it if nothing stood there. The lead answers within the hour.
2. **Ask of each thing**: does the product need it? Is it there twice? Is there a simpler logic with the same result? Is there a cheaper way to read, to write, to compute it? Would a reader who sees it for the first time understand it? Would I be proud to show it?
3. **Write** it as new, change every caller, and take the old one away in the same pull request, with its chapter of the specification (#2752 says where each sentence of it goes) and with the tests that step 4 lets go.
4. **Prove** it from outside: the same commands, pages, documents and numbers, before and after, on real data; and what it costs, before and after. The tests that hold this ask the product from outside, and stand before the part is begun, so they survive it. Then put the real faults of the part back into the new code, one at a time: each must make a new test red. Old tests go when the faults of their kind are found so, and a property that only an old test holds gets its new test first. The part says the test-seconds that it takes away and those that it brings.
5. A reader who does not know the part reads it as a stranger. What can be clearer, simpler or better placed, that reader writes. The part is done when a fresh reader finds nothing more.

**Then the whole again**, a second time and a third, until a reader cannot say how it could be written better.

**How the old becomes the new.** Each part goes into `dev` by itself, whole: the new code stands at once in its last place and with its last name, those of the design, and the same pull request takes the old code away, and the old tests by step 4. So `dev` always runs, always has one form of each thing, and staging runs it the next day. No `new_`, no `_v2`, no `old` folder, no switch between two forms. Where a part must talk to one that is still old, it does so in one small file that says which part takes it away. The state before the rewrite is the tag `v0.1.0`: nobody keeps a copy in the tree. There is no one large branch for all: nobody could try it before its end, and every repair would be made twice.

The new tests that ask the product from outside (a question, a story, a stop) run first against the old code, and pass; then the same tests run against the new. That is the proof that nothing was lost. A decision has no old function to run against: the faults that are put back prove it.

Two parts that share a file are not written at the same time. At the end one author looks at the names and the tree alone, as a stranger does, and changes what does not say what it holds.

## An owner change

A core file goes in as everything else: a branch, a pull request, one read, then the train with the option `--owner N`, which the lead runs and which waits for the train that runs.

## When the run stops

`tools/merge-train` exits 3; the checkout cannot follow `dev`; a tool failed in three turns in a row. Then `tools/tick --stop "REASON"`. A red run stops nothing: it is repaired first. By hand: `tools/tick --stop "by hand"`, and `tools/tick --start <milestone>`, in tmux, to go on.
