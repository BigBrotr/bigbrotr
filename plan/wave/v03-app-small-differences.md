Title: The small differences between cli.md and the binary: --version, schema json by command words, no --progress, a path the container cannot see
Type: Task
Milestone: v0.3
Lane: app

**Goal.** Six small texts and flags of the binary are those of `docs/spec/cli.md`.

**Context.** Seen on 2026-12-22. `--version` prints `bigbrotr 0.1.0`; `cli.md` line 8 has the commit, its date, the schema of both engines and the target. `schema json` takes command words (`schema json stats active_authors`), and a document has the name of what it holds (`cli.md#json-contract`). The global flag `--progress auto|plain` is in the binary and not in `cli.md#command-tree`: the ASCII form follows the locale and `TERM` (`cli.md#output`), which the `cli` service passes with #564. A path that the `cli` container cannot see gives `No such file or directory (os error 2)` (`cli.md#rules`, the path rule). `event abc` says `the reference is refused: hex`. A command that is not built says `is not in this build`, which no release may print.

**Design.** `--version` prints the long form of `cli.md`, from values that the build script sets; with no schema to name (the static binary outside an installation) it leaves that part out. `schema json <document>` takes the name of a document (`stats.authors`, `backups`), and with no argument lists the names; no second spelling. `--progress` goes; ASCII follows `LC_ALL`, `LC_CTYPE`, `LANG` and `TERM=dumb` only. Every "cannot read the file" error of a path argument adds the container line when the working folder is `/work`, and `key import identity -` reads standard input as `relay add --file -` does. The text of a refused event reference says what an id is and how long the input was, never the input. `texts::no_build_phase_text` fails a build with the release profile whose strings hold `in this build`.

**Acceptance**
- [ ] `version::long_form`: `--version` prints the version, a commit of 7 hex digits with its date, and the target; in an installation also `schema ch <n> pg <n>`
- [ ] `schema::json_by_document_name`: `schema json status` and `schema json config.check` print their schemas; `schema json` alone lists every name; an unknown name exits 2
- [ ] `cli::no_progress_flag`: `--progress plain` exits 2; with `LANG=C` a progress bar prints `#` and `.`
- [ ] `key::import_from_stdin` and `texts::path_outside_the_install_folder`: `key import identity -` reads the key from standard input; `key import identity /nonexistent` in `/work` prints the container line
- [ ] `event::reference_text_never_echoes`: `event abc` exits 2 with `an id has 64 hex characters, and this has 3`; the text holds no byte of the input
- [ ] `texts::no_build_phase_text` passes on the release profile
