# How the work goes

The product is made better one piece at a time, the heaviest first. One piece is finished before the next one is written. The order of the pieces, and what is wrong today in each, is #2640: nothing else is the plan. The rules of the work itself are in `AGENTS.md`, "How we work".

## One piece

1. **Understand.** The lead reads the whole path in the code, from where the data comes in to where a person sees it, and measures. A reason that stands only in a text does not count.
2. **Talk.** What a person can notice (added, changed, taken away) is explained to the owner with an example: what it is for, what is won, what is lost, with what else it can be done. The owner says yes or no, once for a piece. What is only inside is decided by the lead. A feature is never dropped when no other tool gives its answer: it gets a cheaper form, or it comes later.
3. **Write** the whole piece, code, tests and texts. One author. What hinders it is written again too, wherever it stands.
4. **Prove it in minutes, here.** Compile once, run the tests of the piece, run the program and look. What writes or removes data is killed at each step on a small installation of its own.
5. **Read.** While it is tried, one who did not write it reads it (`.claude/agents/reviewer.md`) and repairs what is wrong.
6. **Let it in.** The whole tests run on GitHub in the background: the branch with the newest `dev` is pushed as `train/try-<PR>` and the lead starts `ci.yml` on it. When it is green `tools/merge-train` lands it. Nobody waits for the run: the next piece is prepared meanwhile. A real red is repaired before the next piece is written.
7. **Staging** runs it, and the number that was bad is measured again. Then the piece is ticked in #2640 with what a person has now and the number before and after, and the order is looked at again.

A piece that turns out wrong is written again at once, whole. A piece that takes much longer than it was thought: the lead says so to the owner and changes the way, and adds no rule.

## Who does what

- **The owner** says what changes for a person.
- **The lead**, one session, understands, talks, writes the piece or leads its author, reads all of it, and answers for it. The lead alone changes the core files (`PROTECTED` in `tools/profile`) and staging.
- **At most three helpers**, each with whole tasks: one reads the piece, one writes its tests, one collects the facts of the next piece and changes nothing. A piece that the lead gives away has one `implementer` as its author.

**An order to a helper has four lines**: what must be true at the end; why; where to begin to read; what must not break. It never says "change only this file".

A core file goes in the same way; its train has the option `--owner N`, and only the lead runs it.
