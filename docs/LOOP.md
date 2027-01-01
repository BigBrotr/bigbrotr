# How the work goes

The product is made better one piece at a time, the heaviest first. One piece is finished before the next one is written. The order of the pieces, and what is wrong today in each, is #2640: nothing else is the plan. The rules of the work itself are in `AGENTS.md`, "How we work".

The design of each piece, the faults of the past and what was measured stand on the branch `notes` (`git show origin/notes:README.md`). They are proposals: the code is read again before anything is said or written.

## The branch `next`

All of this work stands on one branch, `next`, begun from `dev` on 31 December 2026 (the owner). `dev` and its staging stay as they are. When the whole product on `next` is right, finished and better than the one on `dev`, it goes to `dev` as one pull request. On that day, with the yes of the owner, the coordinator changes, once, the check that GitHub requires for `dev`: `gate`, the job of `ci.yml`, in place of `gate/full`, which nothing writes any more.

- The author of a piece commits on `next` and pushes it. No pull request for a piece.
- Each push of `next` starts the whole tests on GitHub by itself (`.github/workflows/ci.yml`); read them with `gh run list --workflow ci.yml --branch next`. The job `gate` says it in one word. Green before the next piece begins. A newer push ends the run of the one before it. `next` is never pushed by force.
- `next` has an installation of its own, with an empty record. Nothing has to read the record of `dev`: a table takes its best form, with no way over from the old one.
- `dev` gets only the repair of a fault that loses data or stops it. `next` takes it by a merge of `dev`, or holds the property in its own form.

## One piece

1. **Understand.** The coordinator reads the whole path in the code, from where the data comes in to where a person sees it, and measures. A reason that stands only in a text does not count.
2. **Talk, and wait for the yes.** The coordinator tells the owner, in simple words and with an example: what is wrong today and how that is known; if this is really the piece to do now; how it will be done; what a person will notice, what is won, what is lost, and with what else it can be done. The two talk until it is clear. A real choice that turns up later, while the piece is written, is talked over in the same way: the choices, what each one costs, and which one you would take. Nothing is written before the owner says yes; only work on the tests alone needs none (#2640). A feature is never dropped when no other tool gives its answer: it gets a cheaper form, or it comes later.
3. **Write** the whole piece, code, tests and texts. The agreed plan is a draft, and the best product is the aim: what turns out badly designed, or works worse than something else, the author changes at once, names and orders of the lead too, and says so afterwards in two lines on the issue (the owner, 31 December 2026). Only one thing goes to the owner first: something useful that a person can do today and could not do any more. One author, on `next`. What hinders it is written again too, wherever it stands.
4. **Prove it in minutes, here.** Compile once, run the tests of the piece, run the program and look. What writes or removes data is killed at each step on a small installation of its own.
5. **Read.** While it is tried, one who did not write it reads it (`.claude/agents/reviewer.md`) and repairs what is wrong. The coordinator posts the report on the issue of the piece as it is, with the commits that it read.
6. **The whole tests** run on GitHub, in the background (above). Nobody waits for them: the facts of the next piece are collected meanwhile. A real red is repaired before anything else is written.
7. **The installation of `next`** runs it, and the number that was bad is measured again.
8. **Close it.** The coordinator shows the owner what a person has now, with the number before and after, ticks the piece in #2640, looks at the order again, and begins the next one at step 1.

A piece that turns out wrong is written again at once, whole. A piece that takes much longer than it was thought: the coordinator says so to the owner and changes the way, and adds no rule. A new idea of the owner is an example of a need: find the need, and look at the whole product for it.

## Who does what

- **The owner** says yes or no to each piece, and what changes for a person.
- **The coordinator**, one session, holds the work: understands, talks, writes the piece or gives it to one author, reads all of it, answers for it. What the next session has to know stands on GitHub, in #2640 and the issue of the piece, never only in the session.
- **At most three helpers**, each with a whole task: the author of the piece (`implementer`), its reader (`reviewer`), one who collects the facts of the next piece and changes nothing.
- **The lead**, a session of the owner outside this repository, gives a second opinion when the owner asks for one, and looks after the staging of `dev`. Nothing in the repository waits for it.

**An order to a helper has four lines**: what must be true at the end; why; where to begin to read; what must not break. It never says "change only this file".
