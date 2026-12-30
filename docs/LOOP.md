# How the work goes

Three steps, one after the other (`ROADMAP.md`). The list of a step is the open issues of its milestone, and nothing else is work.

1. **`0.1.0`**: what is missing or wrong is finished: the faults, the slow pages, the dashboard. Then we install it.
2. **The rewrite**: the whole repository is read and written again, part by part, until a reader finds nothing to make better.
3. **`1.0.0`**: what only days on real machines prove.

A piece of a later step is not begun early. A thing found on the way goes to its home (`AGENTS.md`, "Where a find goes") and stops nobody.

## Who does what

| Who | Does |
|---|---|
| The lead | Decides for the owner: the order, the design, what is good enough. Tries the product by hand, measures it, looks at each page, and reads staging each day: status, alerts, doctor, memory. Changes the core files (`PROTECTED` in `tools/profile`) |
| The coordinator | One session. Gives the work out, joins what is ready into batches, starts the trains. Writes no code |
| An `implementer` | One issue, or one part of the rewrite, from the first line to `dev` |
| A `reviewer` | Reads what it did not write, repairs what it can, says yes or no |

At most eight agents that compile at once: the machine is shared, and more of them make all slower. An agent with no work of the step ends.

## How a change goes in

1. **One pull request holds one whole thing**, tried in the product itself, not only by its tests.
2. **One read.** Two questions: is it right, and is this the shortest clear form of it? The reader repairs on the branch, with a test, whatever a reader can. Only a wrong design goes back to its author. After a repair only the repaired lines are read; a repair by the reader that touches how data is written, a table or a security rule is read by another one. No pull request waits for words.
3. **One lane of batches.** All that is read clean is one batch on the newest `dev`, compiled whole here first (`cargo check --workspace --all-targets`). Its hosted run is a try: the coordinator writes the line `AUTO-TRY <sha> <name>` in its notes (`/work/scratch/coordinator-notes-*.md`), and a service of the lead starts it, since no agent may start a workflow. The next batch stands on the one that runs and starts when places are free. A green try lands its batch with no second run (`tools/merge-train`).
4. **A red test takes its own pull request out**, and the others go on at once. It comes back repaired in the next batch. A test that is red for no cause of the batch is repaired first of all.
5. **The number of open pull requests goes down.** With more than ten open, nobody begins a new one; those with free hands read, repair and join.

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

## A part of the rewrite

One author has one part, whole: its code, its tests, its tables and its texts.

1. **Read** the part from its first line to its last, with its callers. Write down on half a page what it has to do, then the smallest form that does all of it. That a thing is there is no reason to keep it.
2. **Ask of each file, function, type, table, test and paragraph**: does the product need it? Is it there twice? Is there a simpler logic with the same result? Would a reader who sees it for the first time understand it? Would I be proud to show it?
3. The lead reads the half page and answers within the hour.
4. **Write** the new form whole, change every caller, take the old one away in the same pull request.
5. **Prove** that nothing is lost: the same commands, pages, documents and numbers before and after, on real data, and no slower.
6. A reader who does not know the part reads it as a stranger. What can be shorter or clearer, that reader writes. The part is done when a fresh reader finds nothing more.

The parts that others stand on come first. Two parts that share a file are not written at the same time.

## An owner change

A core file goes in as everything else: a branch, a pull request, one read, then `tools/merge-train --owner N`, which waits for the train that runs.

## When the run stops

`tools/merge-train` exits 3; the checkout cannot follow `dev`; a tool failed in three turns in a row. Then `tools/tick --stop "REASON"`. A red run stops nothing: it is repaired first. By hand: `tools/tick --stop "by hand"`, and `tools/tick --start <milestone>`, in tmux, to go on.
