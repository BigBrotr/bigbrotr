# How the work goes

The product is made better one piece at a time, the heaviest first. One piece is finished before the next one is written. The order of the pieces, and what is wrong today in each, is #2640: nothing else is the plan. The rules of the work itself are in `AGENTS.md`, "How we work".

The design of each piece, the faults of the past and what was measured stand on the branch `notes` (`git show origin/notes:README.md`). They are proposals: the code is read again before anything is said or written.

## One piece

1. **Understand.** The coordinator reads the whole path in the code, from where the data comes in to where a person sees it, and measures. A reason that stands only in a text does not count.
2. **Talk, and wait for the yes.** The coordinator tells the owner, in simple words and with an example: what is wrong today and how that is known; if this is really the piece to do now; how it will be done; what a person will notice, what is won, what is lost, and with what else it can be done. The two talk until it is clear. Nothing is written before the owner says yes; only work on the tests alone needs none (#2640). A feature is never dropped when no other tool gives its answer: it gets a cheaper form, or it comes later.
3. **Write** the whole piece, code, tests and texts. One author, in a worktree: `tools/merge-train` needs the main checkout on `dev`. What hinders it is written again too, wherever it stands.
4. **Prove it in minutes, here.** Compile once, run the tests of the piece, run the program and look. What writes or removes data is killed at each step on a small installation of its own.
5. **Read.** While it is tried, one who did not write it reads it (`.claude/agents/reviewer.md`) and repairs what is wrong. The coordinator posts the report on the pull request as it is: the train reads its first two lines, and takes no pull request with a commit after the one that they name.
6. **Let it in.** `tools/merge-train`, in the background: it runs the whole tests on GitHub and lands the piece when they are green. Nobody waits for it: the facts of the next piece are collected meanwhile. A real red is repaired before anything else is written.
7. **Staging** runs it, and the number that was bad is measured again.
8. **Close it.** The coordinator shows the owner what a person has now, with the number before and after, ticks the piece in #2640, looks at the order again, and begins the next one at step 1.

A piece that turns out wrong is written again at once, whole. A piece that takes much longer than it was thought: the coordinator says so to the owner and changes the way, and adds no rule. A new idea of the owner is an example of a need: find the need, and look at the whole product for it.

## Who does what

- **The owner** says yes or no to each piece, and what changes for a person.
- **The coordinator**, one session, holds the work: understands, talks, writes the piece or gives it to one author, reads all of it, answers for it. What the next session has to know stands on GitHub, in #2640 and the issue of the piece, never only in the session.
- **At most three helpers**, each with a whole task: the author of the piece (`implementer`), its reader (`reviewer`), one who collects the facts of the next piece and changes nothing.
- **The lead**, a session of the owner outside this repository, gives a second opinion when the owner asks for one, and does what no agent may: the core files (`PROTECTED` in `tools/profile`, with the train option `--owner N`), staging, and its secrets. The coordinator asks for it in one message with the exact command, and goes on with what does not need it.

**An order to a helper has four lines**: what must be true at the end; why; where to begin to read; what must not break. It never says "change only this file".
