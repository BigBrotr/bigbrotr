Title: The small differences between cli.md and the binary: --version, no --progress, a path the container cannot see, an event reference that is refused
Type: Task
Milestone: v0.3
Lane: app
Locks: docs
Depends on: #2268

**Goal.** Five small texts and flags of the binary are those of `docs/spec/cli.md`.

**Context.** Seen on 2026-12-22. `--version` prints `bigbrotr 0.1.0`; `cli.md` line 8 has the schema of both engines and the target too. #2268 puts the commit of a build that is not a release into the version. The global flag `--progress auto|plain` is in the binary and not in `cli.md#command-tree`: the ASCII form follows the locale and `TERM` (`cli.md#output`), which the `cli` service passes with #564. A path that the `cli` container cannot see gives `No such file or directory (os error 2)` (`cli.md#rules`, the path rule). `event abc` says `the reference is refused: hex`. A command that is not built says `is not in this build`, which no release may print.

**Design.** `--version` prints the long form of `cli.md`; the commit is that of #2268, inside the version, with no second source; `same_build` of `docs/guide/guide.py`, which the site build runs, compares only the first two words of the output with `bigbrotr <version>` and treats a `+` with the commit as #2268 left it; with no schema to name (the static binary outside an installation) it leaves that part out. `--progress` goes; ASCII follows `LC_ALL`, `LC_CTYPE`, `LANG` and `TERM=dumb` only. Every "cannot read the file" error of a path argument adds the container line when the working folder is `/work`, and `key import identity -` reads standard input as `relay add --file -` does. The text of a refused event reference says what an id is and how long the input was, never the input. `texts::no_build_phase_text` fails a build with the release profile whose strings hold `in this build`.

**Acceptance**
- [ ] `version::long_form`: `--version` prints the version of #2268 (with `+` and 7 hex digits in a build with a commit) and the target; in an installation also `schema ch <n> pg <n>`; `same_build` accepts the output of a build with a commit and of one without, and refuses another version (`docs/guide/test`)
- [ ] `cli::no_progress_flag`: `--progress plain` exits 2; with `LANG=C` a progress bar prints `#` and `.`
- [ ] `key::import_from_stdin` and `texts::path_outside_the_install_folder`: `key import identity -` reads the key from standard input; `key import identity /nonexistent` in `/work` prints the container line
- [ ] `event::reference_text_never_echoes`: `event abc` exits 2 with `an id has 64 hex characters, and this has 3`; the text holds no byte of the input
- [ ] `texts::no_build_phase_text` passes on the release profile
