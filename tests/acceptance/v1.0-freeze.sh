#!/bin/sh
# v1.0 exit, row 16 of docs/EXIT.md#v1.0: the freeze (docs/spec/data.md#freeze) and no trail
# (docs/spec/README.md#no-trail). Pass:
# - the tests schema::tables_match_data_md and schema::no_trail of bigbrotr-store pass on the tag: HEAD is the commit of
#   TAG (default v1.0.0); while the tag does not exist, HEAD is judged as the commit to tag, and the script says so;
# - rows 1 to 8 ran on that DDL: for the commit each run or report recorded, `git diff --stat <commit>..<tag> --
#   migrations/` is empty, so a run made before the last edit of a schema file runs again. The commits:
#   row 1: RUN_COMMIT of the run folder /data/staging/run72h (v1.0-run72h.sh);
#   rows 2, 3, 4: RUN_COMMIT of the run folder /data/staging/run7d (v1.0-run7d.sh; row 4 measures that run);
#   rows 5, 6 and 7: `commit` of the report that v1.0-scale.sh, v1.0-density.sh and v1.0-multimonth.sh judge on the
#          tag, by their rule: the newest loadtest report under the git common directory (docs/spec/code.md#load-report)
#          of flags "--scale", or with measures of row `density`, or of row `multimonth`, whose commit is an ancestor of
#          the tag with no change in a build path (ACC_BUILD_PATHS of lib.sh) since;
#   row 8: the results that v1.0-disks.sh judges, by its rule: of the reports in /data/staging/disks of each kind
#          (loadtest/1 "--rows 1-4", crash-drill/1 "--cycles 20"), the newest whose commit is an ancestor of the tag
#          with no change in a build path since, its `commit`; and the "#commit" line of cold.tsv (event by id cold is
#          a pass value of row 8), of optimize.txt and of restore.txt (the OPTIMIZE FINAL and restore times of row 8).
# Tools: cargo, git, jq.
set -eu
ACC_NAME=v1.0-freeze
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need cargo git jq
TAG=v1.0.0
name=$ACC_NAME
fail() { acc_fail "$@"; }

for t in tables_match_data_md no_trail; do
  grep -rqs "fn $t" crates/store/ || fail "the test schema::$t does not exist yet (lane store): not built, so not passed"
done
[ -d migrations ] || fail "migrations/ does not exist yet (lane store-schema): no DDL to freeze, so not passed"
if git rev-parse -q --verify "refs/tags/$TAG^{commit}" > /dev/null; then
  ref=$TAG
  [ "$(git rev-parse HEAD)" = "$(git rev-parse "$TAG^{commit}")" ] || fail "HEAD is not the commit of $TAG: check out the tag"
else
  ref=$(git rev-parse HEAD); echo "$name: the tag $TAG does not exist yet: HEAD $ref is judged as the commit to tag"
fi
echo "$name: judged commit $(git rev-parse "$ref^{commit}")"

# The tests, in a clean worktree of the judged commit (no local edit or untracked file counts), on the engines that
# the commit's own tools/gate uses: the defaults of BB_TEST_CLICKHOUSE and BB_TEST_POSTGRES from that tools/gate
# unless set, and `docker compose up -d --wait --no-recreate clickhouse postgres` (the dev engines, never recreated).
wt="$ACC_WORK/freeze-v1.0"
export CARGO_TARGET_DIR="$ACC_WORK/freeze-v1.0-target"
wt_rm() { git worktree remove --force "$wt" > /dev/null 2>&1 || rm -rf "$wt"; git worktree prune > /dev/null 2>&1 || true; }
wt_rm
mkdir -p "$ACC_WORK"
git worktree add -q --detach "$wt" "$ref^{commit}" > /dev/null 2>&1 || fail "git worktree add $wt $ref failed"
trap wt_rm EXIT
for v in BB_TEST_CLICKHOUSE BB_TEST_POSTGRES; do
  eval "x=\${$v:-}"
  [ -n "$x" ] || x=$(sed -n "s/^export $v=\\\${$v:-\(.*\)}\$/\1/p" "$wt/tools/gate")
  [ -n "$x" ] || fail "tools/gate of $ref sets no default for $v, and it is not set: engines not running"
  export "$v=$x"
done
(cd "$wt" && docker compose up -d --wait --no-recreate clickhouse postgres > "$wt/engines.out" 2>&1) \
  || { tail -n 5 "$wt/engines.out" >&2; fail "engines not running: docker compose up -d --wait --no-recreate clickhouse postgres failed in $wt"; }
for t in tables_match_data_md no_trail; do
  out=$(cd "$wt" && cargo test --locked -q -p bigbrotr-store "$t" 2>&1) || { echo "$out" | tail -n 20; fail "schema::$t fails"; }
  echo "$out" | grep -q 'test result: ok. [1-9]' || fail "schema::$t did not run"
done

# Rows 1 to 8 ran on this DDL.
base="$(git rev-parse --path-format=absolute --git-common-dir)/loadtest"
newest() {  # newest JQ-FILTER: the commit of the report that the row's script judges on the tag (its pick rule)
  for r in $(printf '%s\n' "$base"/*/report.json | sort -r); do
    [ -f "$r" ] || continue
    jq -e ".format == \"loadtest/1\" and ($1)" "$r" > /dev/null 2>&1 || continue
    c=$(jq -r '.commit // ""' "$r")
    git merge-base --is-ancestor "$c" "$ref" 2> /dev/null || continue
    # shellcheck disable=SC2086 # the paths are words
    [ -z "$(git diff --name-only "$c" "$ref" -- $ACC_BUILD_PATHS)" ] || continue
    echo "$c"; return 0
  done
  return 1
}
commits=""
for row in 1 2 3 4; do
  case $row in 1) f=/data/staging/run72h/RUN_COMMIT ;; *) f=/data/staging/run7d/RUN_COMMIT ;; esac
  test -s "$f" || fail "row $row: no $f: its run did not record its commit"
  commits="$commits $row=$(cat "$f")"
done
c=$(newest '.flags == "--scale"') || fail "row 5: no loadtest report of '--scale' with the code of $ref (the report v1.0-scale.sh judges)"
commits="$commits 5=$c"
c=$(newest 'any(.measures[]; .row == "density")') || fail "row 6: no loadtest report of row density with the code of $ref (the report v1.0-density.sh judges)"
commits="$commits 6=$c"
c=$(newest 'any(.measures[]; .row == "multimonth")') || fail "row 7: no loadtest report of row multimonth with the code of $ref (the report v1.0-multimonth.sh judges)"
commits="$commits 7=$c"
same_code() {  # same_code COMMIT: an ancestor of the judged commit with no build path changed since (v1.0-disks.sh)
  echo "$1" | grep -qxE '[0-9a-f]{40}' || return 1
  git merge-base --is-ancestor "$1" "$ref" 2> /dev/null || return 1
  # shellcheck disable=SC2086 # the paths are words
  [ -z "$(git diff --name-only "$1" "$ref" -- $ACC_BUILD_PATHS)" ]
}
for kind in "loadtest/1 --rows 1-4" "crash-drill/1 --cycles 20"; do
  c8=""
  for r in $(printf '%s\n' /data/staging/disks/*/report.json | sort -r); do
    [ -f "$r" ] || continue
    [ "$(jq -r '"\(.format) \(.flags)"' "$r" 2> /dev/null)" = "$kind" ] || continue
    c=$(jq -r '.commit // ""' "$r")
    if same_code "$c"; then c8=$c; break; fi
  done
  [ -n "$c8" ] || fail "row 8: no $kind report in /data/staging/disks with the code of $ref (the report v1.0-disks.sh judges)"
  commits="$commits 8=$c8"
done
for f in cold.tsv optimize.txt restore.txt; do
  c=$(sed -n '1s/^#commit \([0-9a-f]*\)$/\1/p' "/data/staging/disks/$f" 2> /dev/null || true)
  same_code "$c" || fail "row 8: /data/staging/disks/$f has no #commit with the code of $ref (v1.0-disks.sh judges it)"
  commits="$commits 8=$c"
done
for rc in $commits; do
  row=${rc%%=*}; c=${rc#*=}
  git cat-file -e "$c^{commit}" 2> /dev/null || fail "row $row: '$c' is not a commit of this repository"
  stat=$(git diff --stat "$c" "$ref" -- migrations/)
  [ -z "$stat" ] || { echo "$stat" >&2; fail "row $row ran on $c, and migrations/ changed since: it did not run on the frozen DDL"; }
  echo "$name: row $row ran on $c: migrations/ unchanged to $ref"
done
