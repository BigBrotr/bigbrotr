Title: Owner: v0.2-crash.sh and v0.2-run.sh judge the cold months of EXIT v0.2 rows 3 and 4
Type: Task
Labels: needs-owner
Milestone: v0.2

**Goal.** The held-out scripts of `docs/EXIT.md#v0.2` rows 3 and 4 judge the new pass values: cold bytes held, relays pinned at the kills, skipped locator inserts in marked days, and cold bytes in the 65 min run.

**Context.** Plan PR "Plan v0.2" adds them to rows 3 and 4 and the fields to `crash-drill/1` (`docs/spec/code.md#load-report`); #crash-drill-cold-months writes the fields. `tests/acceptance/` is the owner's.

**Design.** In `tests/acceptance/v0.2-crash.sh`, after the `locator_gaps_outside_marked` check:

```
check "$(jq '[.cycles[] | select((.cold_bytes_max // 0) <= 0)] | length' "$f")" == 0 "cycles whose cold buffers held no byte"
check "$(jq '[.cycles[] | select((.pinned_relays | type) != "number" or (.skipped_inserts | type) != "number")] | length' "$f")" == 0 \
  "cycles with no number in pinned_relays or skipped_inserts"
check "$(jq '[.cycles[].pinned_relays] | add' "$f")" ">" 0 "relays with a pinned time at the kills of the 20 cycles"
check "$(jq '[.cycles[] | select(.skipped_outside_marked != 0)] | length' "$f")" == 0 "cycles with a skipped locator insert outside a marked day"
```

In `tests/acceptance/v0.2-run.sh`, start mode: replace `    sleep 600` with

```
    i=0
    while [ "$i" -lt 10 ]; do
      sleep 60
      $PG -c "SELECT $(date +%s), coalesce(sum(cold_bytes), 0) FROM relay_status" >> "$RUN_LOG/cold.tsv" || true
      i=$((i + 1))
    done
```

and in the check, after the `InsertRejected` line:

```
cold=$(awk '$2 > m { m = $2 } END { print m + 0 }' "$RUN_LOG/cold.tsv" 2> /dev/null || echo 0)
echo "cold bytes, largest reading of relay_status: $cold"
[ "$cold" -gt 0 ] || fail "no reading of relay_status held cold bytes: the run did not test the cold months"
```

Add the new pass values to the header comment of each script.

**Acceptance**
- [ ] Both scripts on `dev` hold these lines; `sh -n` passes on each
