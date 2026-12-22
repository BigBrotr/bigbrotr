Title: config check prints each value under its table in 80 columns, as the file writes it, and a refused file prints only its errors
Type: Feature
Milestone: v0.3
Lane: app

**Goal.** The text of `bigbrotr config check` is the example of `docs/spec/config.md#config-check` at any size of the file.

**Context.** `docs/spec/config.md#config-check` (the default example, the rules after it, the tests), `#kinds` (`--kinds <list>`), `docs/spec/cli.md#first-screen`. Seen on 2026-12-22 (`crates/bigbrotr/src/render.rs`, `config_check`): with the staging file of 200 relays every row of the table has more than 5,000 columns; a refused file prints `error:<TAB>file`, a `relays see` line and a `setup` line before its errors; a missing file names its path three times; values print in other units than the file (`6.00 GB` for `"6GB"`, `524,288 B` for `"512KiB"`, `live about 2209.32 GB a month`, `4 sockets × 576 KiB = 0.00 GB`); the labels have two widths; `--kind N` is repeatable where every other command has `--kinds <list>`.

**Design.** The values print under the table of the file that holds their key, with the origin in the last column; a value longer than its column wraps under it; a list prints its count and its first three items, and `--json` holds them all. A size prints as the file writes it, an estimate with two digits. The summary lines share one label column. A file that is refused prints its errors and the count line only; a file that is not there is the one error of the spec. `--kinds <list>` replaces `--kind`. The same pull request replaces both blocks of `config.md#config-check` (the one under `Built today:` and the target) with one, the example of `config.md#kinds`, and the parsers of `tests/config/check.rs` that read them (`check_origins`, the `--kind` example test). The lines `not applied in this build` stay while a key is not built, and `texts::no_build_phase_text` fails a release build that holds one. Out of scope: the estimate lines of #2130.

**Acceptance**
- [ ] `check::text_fits_80_columns`: the default file, a file with 200 relays and each example file of `docs/spec/config.md#examples` print no line longer than 80 columns, and `--json` holds every relay
- [ ] `check::default_example`: the default file prints the example of `config.md#config-check`, line by line
- [ ] `check::refused_file_prints_only_errors` and `check::missing_file_is_one_error`, with the texts of the spec, exit 2
- [ ] `check::values_print_as_written`: `"6GB"`, `"512KiB"` and `"5MB/s"` print as written; an estimate prints two digits
- [ ] `check::kinds_flag`: `config check --kinds 1,4,20001` prints the three rows of `config.md#kinds`; `--kind 1` exits 2
