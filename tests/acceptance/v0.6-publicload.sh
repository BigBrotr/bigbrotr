#!/bin/sh
# v0.6 exit, row 5 of docs/EXIT.md#v0.6: the public load (docs/spec/code.md#load-test): serve in `public` mode;
# anonymous reads from 1,000 client addresses at the per-address limits plus 10,000 addresses of one IPv6 /48; the
# writer at 10 x live; one token request per second, `bigbrotr event` and `bigbrotr sql` from the operator.
# The script reads the measures of row `public` (docs/spec/code.md#load-report) of the newest report.json of
# `tests/load/run --public-load` with the code under test, else it runs the harness now, and judges each value itself:
# - setup: anon_addresses >= 1,000; addresses_one_48 >= 10,000; writer_live_x >= 10; token_requests_per_s >= 1;
#   operator_event_requests > 0; operator_sql_requests > 0; over_budget_requests > 0 (so the two checks of the
#   over-budget requests judge something);
# - each of the 1,000 addresses refused at least once with 429 (it reached its limit): addresses_at_limit (counted over
#   the anon_addresses) == anon_addresses, so an address that never reached its limit fails;
# - live p95 at most 5 s; 0 read pauses;
# - every over-budget anonymous request refused with 422, 429 or 503 (over_budget_other_status 0: it counts any other
#   status, 200 included), none slower than its budget (over_budget_slower 0);
# - the operator's point-read p99 at most 200 ms (v0.3 row 17) and no `503 busy` (start values).
# Tools: jq, git.
set -eu
ACC_NAME=v0.6-publicload
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git
rep=$(report loadtest "--public-load")
[ "$(jq -r .format "$rep")" = loadtest/1 ] || acc_fail "$rep is not loadtest/1"
m() { measure "$rep" public "$1"; }
anon=$(m anon_addresses)
check "$anon" ">=" 1000 "anonymous client addresses"
check "$(m addresses_at_limit)" == "$anon" "of the anonymous client addresses, those refused at least once with 429"
check "$(m addresses_one_48)" ">=" 10000 "addresses of one IPv6 /48"
check "$(m writer_live_x)" ">=" 10 "writer rate, x live"
check "$(m token_requests_per_s)" ">=" 1 "token requests per second"
check "$(m operator_event_requests)" ">" 0 "operator bigbrotr event requests"
check "$(m operator_sql_requests)" ">" 0 "operator bigbrotr sql requests"
check "$(m over_budget_requests)" ">" 0 "over-budget anonymous requests"
check "$(m live_p95_s)" "<=" 5 "live p95 s"
check "$(m read_pauses)" == 0 "read pauses"
check "$(m over_budget_other_status)" == 0 "over-budget anonymous requests answered with any status other than 422, 429, 503 (200 included)"
check "$(m over_budget_slower)" == 0 "over-budget anonymous requests answered after their budget"
check "$(m operator_point_p99_ms)" "<=" 200 "operator point-read p99 ms"
check "$(m operator_503_busy)" == 0 "operator requests answered 503 busy"
echo "$ACC_NAME: every value of the row passes in $rep"
