#!/bin/sh
# v0.3 exit, row 12 of docs/EXIT.md#v0.3: load test rows 6 and 7 (docs/spec/flow.md#load-test), on the replay server.
# Pass values, docs/EXIT.md#load-test, from the measures of docs/spec/code.md#load-report:
# - row 6, `id_index` rebuild at 10 x live: the setup, the writer rate over live at least 10 (`live_x` >= 10); live
#   p95 <= 5 s (`live_p95_s`), measured while the rebuild ran: the `id_index` rebuild ran through the whole window of
#   `live_p95_s` (`rebuild_covered` == 1);
# - row 7, ClickHouse data on an 8 GiB volume: the setup, the size of the ClickHouse data volume is 8 GiB
#   (`volume_bytes` == 8,589,934,592; the spec names no other size, so exact); credit 0 within 2 ticks (`credit_zero_ticks` <= 2); the guard closes
#   each live subscription (`live_held_at_guard` 0); 0 rejected inserts (`inserts_rejected`); `prune --before` frees
#   space (`prune_freed_bytes` > 0); resume under 60 s (`resume_s` < 60); gaps return as `req` (`gaps_not_req` 0).
# - memory passes on the cgroup (docs/EXIT.md#load-test): `oom_kill` 0 for collect and ClickHouse;
# - load test row 0 (completeness) passes during each of rows 6 and 7: `missing` 0 and `extra` 0
#   (docs/spec/code.md#load-report).
# The script reads the newest report.json of `tests/load/run --rows 6,7` with the code under test (tools/longrun job
# `loadtest-v03`), else it runs the harness now.
# Tools: jq, git.
set -eu
ACC_NAME=v0.3-loadtest
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
f=$(report loadtest "--rows 6,7")
[ "$(jq -r .format "$f")" = loadtest/1 ] || acc_fail "$f is not loadtest/1"
m() { measure "$f" "$@"; }
for r in 6 7; do
  check "$(m 0 missing during "$r")" == 0 "row 0 during row $r: missing"
  check "$(m 0 extra during "$r")" == 0 "row 0 during row $r: extra"
done
check "$(jq -r .oom_kill.collect "$f")" == 0 "oom_kill of collect"
check "$(jq -r .oom_kill.clickhouse "$f")" == 0 "oom_kill of ClickHouse"
check "$(m 6 live_x)" ">=" 10 "row 6: the setup, writer rate over live (10 x live)"
check "$(m 7 volume_bytes)" == 8589934592 "row 7: the setup, bytes of the ClickHouse data volume (8 GiB)"
check "$(m 7 history_guard_reached)" == 1 "row 7: free disk fell under the history guard (1)"
check "$(m 7 collection_guard_reached)" == 1 "row 7: free disk fell under the collection guard (1)"
check "$(m 6 live_p95_s)" "<=" 5 "row 6: live p95 s during the id_index rebuild at 10 x live"
check "$(m 6 rebuild_covered)" == 1 "row 6: the id_index rebuild ran through the whole window of live_p95_s (1)"
check "$(m 7 credit_zero_ticks)" "<=" 2 "row 7: ticks to credit 0"
check "$(m 7 live_held_at_guard)" == 0 "row 7: live subscriptions the guard did not close"
check "$(m 7 inserts_rejected)" == 0 "row 7: rejected inserts"
check "$(m 7 prune_freed_bytes)" ">" 0 "row 7: bytes that prune --before freed"
check "$(m 7 resume_s)" "<" 60 "row 7: resume s"
check "$(m 7 gaps_not_req)" == 0 "row 7: gaps that did not return as req"
echo "$ACC_NAME: rows 6 and 7 pass in $f"
