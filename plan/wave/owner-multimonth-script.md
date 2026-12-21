Title: Owner: the held-out check of the multi-month row judges the peak disk need at 1.4 x and the wait for replaced parts, and reports the chain during the hot OPTIMIZE
Type: Task
Labels: needs-owner
Milestone: v1.0
Depends on: v10-gates-multimonth-optimize-chain

**Goal.** `tests/acceptance/v1.0-multimonth.sh` judges `docs/EXIT.md#v1.0` row 7 as the row now says: peak disk need at most 1.4 × the largest partition, no backlog rewrite over replaced parts, and the chain p95 during the hot `OPTIMIZE` printed beside the one before it.

**Context.** The plan PR of this file changed row 7 (the risk review of 2026-12-21, risk 6, options 1 and 2): one `OPTIMIZE FINAL` took 1.34 × for `sightings` and its replaced parts went 651 s after the end (#523); back to back up to about 2 × (#950). The new measures of row `multimonth` of `docs/spec/code.md#load-report`: `rewrites_over_replaced`, `optimize_hot_s`, `optimize_chain_p95_ms`, `before_chain_p95_ms`; the harness: #v10-gates-multimonth-optimize-chain. The script keeps its pick of the report; #2077 changes that pick, and the two edits do not overlap.

**Design.** In the header, the line of the disk check becomes:

```sh
# - peak disk need at most 1.4 x the largest partition: `peak_disk_need_bytes` <= 1.4 x `largest_partition_bytes`,
#   and no backlog rewrite started over the parts that the one before it replaced: `rewrites_over_replaced` = 0;
# - reported only: the chain p95 while the OPTIMIZE FINAL of a hot month ran, beside the one before it.
```

The check of the disk and the new lines, in place of the two lines of the 1.2 x check:

```sh
check "$(m peak_disk_need_bytes)" "<=" "$(awk -v l="$(m largest_partition_bytes)" 'BEGIN { printf "%.0f", 1.4 * l }')" \
  "peak disk need against 1.4 x the largest partition (bytes)"
check "$(m rewrites_over_replaced)" "==" 0 "backlog rewrites over replaced parts"
echo "  reported only: chain p95 $(m optimize_chain_p95_ms) ms during the hot OPTIMIZE ($(m optimize_hot_s) s), $(m before_chain_p95_ms) ms before it"
```

**Acceptance**
- [ ] `tests/acceptance/v1.0-multimonth.sh` holds the lines above, and `shellcheck` passes on it
- [ ] Run on a report with the new measures (one of `gates/multimonth/run --self-test`, copied into `loadtest/` for the run and then removed), it prints the 1.4 x check, the check of `rewrites_over_replaced` and the reported line
