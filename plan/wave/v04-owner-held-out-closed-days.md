Title: Owner: the v0.4 held-out scripts check the start window of row 3 and the statistics rows of the crash drill
Type: Task
Labels: needs-owner
Milestone: v0.4

**Goal.** `tests/acceptance/v0.4-roundtrip.sh` exits 1 at once outside its start window, and `tests/acceptance/v0.4-crash.sh` fails a cycle whose compared statistics tables hold no row, so that rows 3 and 9 of `docs/EXIT.md#v0.4` stay fast rows and never pass on empty tables.

**Context.** Plan PR "Plan v0.4" (2026-12-20, from the owner's plan audit of that day): a day closes only after its UTC day has ended. Row 3 now names its window (start between 22:20 and 23:15 UTC, at most about 2 h); the crash drill seeds two closed insert days and reports `statistics_rows` per cycle (`docs/spec/code.md#closed-days`, `DECISIONS.md` row "Closed insert days in a fast row"). Today `v0.4-roundtrip.sh` says "the wall time is up to about 24 h", and `v0.4-crash.sh` passes `statistics_differences` 0 on empty tables. `tests/acceptance/` is the owner's.

**Design.** In `v0.4-roundtrip.sh`, the last sentences of header step 6 become: "The script starts between 22:20 and 23:15 UTC (docs/EXIT.md#v0.4 row 3) and exits 1 at once outside that window, and exits 1 when step 5 ends after 00:00 UTC, so it ends in at most about 2 h." Right after `. tests/acceptance/lib.sh`:

```sh
# The start window of docs/EXIT.md#v0.4 row 3: the job of 00:15 UTC closes the day of the import.
hm=$(date -u +%H%M)
[ "$hm" -ge 2220 ] && [ "$hm" -le 2315 ] \
  || acc_fail "start between 22:20 and 23:15 UTC (docs/EXIT.md#v0.4 row 3); now $(date -u +%H:%M) UTC"
```

At the end of step 5, before the wait of step 6:

```sh
# The import of B must end on the day the script started (docs/EXIT.md#v0.4 row 3), or step 6 waits a day.
[ "$(date -u +%H)" -ge 22 ] || acc_fail "step 5 ended after 00:00 UTC: start earlier inside the window"
```

In `v0.4-crash.sh`, a header line after the `statistics_differences` one: "statistics_rows a number above 0 in each cycle (the drill seeds two closed insert days, docs/spec/code.md#closed-days: empty tables compare nothing);", and one item in the list of the `for` loop, after the `statistics_differences` item:

```sh
         'select((.statistics_rows | type) != "number" or .statistics_rows <= 0)|compared no statistics row' \
```

At the Close, the crash and load reports come first (`tools/longrun`); `tests/acceptance/run v0.4` starts so that its export ends inside the window (#v04-owner-held-out-loadtest).

**Acceptance**
- [ ] `tests/acceptance/` on `dev` holds both changes; `sh -n` passes on both files, and `v0.4-roundtrip.sh` started at 12:00 UTC exits 1 naming the window before any install
