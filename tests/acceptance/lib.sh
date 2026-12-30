# shellcheck shell=sh
# tests/acceptance/lib.sh: the shared helpers of the held-out scripts, sourced by them. One file, the same on every
# branch of tests/acceptance. It has no product code: it follows the documented operator steps (docs/spec/deploy.md),
# takes the builds from the CI artefacts (docs/spec/code.md#artefacts), reads the load test reports
# (docs/spec/code.md#load-report) and reads the engines with its own SQL. A script sets ACC_NAME (its name in messages)
# before it sources this file, and names its tools in a line "# Tools: ..." at its top.
#   COMMIT    the commit under test (default: the head of origin/dev); its artefacts come from its newest green push run
#   ACC_WORK  where the install folders and the downloaded artefacts go (default /work/scratch/acceptance)
# Every install folder is its own Compose project (COMPOSE_PROJECT_NAME in the user's lines of .env), publishes no
# port and has its own `edge` subnet, which its serve trusts (compose.override.yaml), so several installations and the
# staging stacks run side by side on one host.
ACC_WORK=${ACC_WORK:-/work/scratch/acceptance}
ACC_DIRS=""
# The paths whose change makes another build or another test: a load report or a run of an older commit counts only when
# none of them changed since (the record path of docs/EXIT.md#runs is a part of them).
ACC_BUILD_PATHS="crates design/study/system design/brand/png/social-card.png migrations compose.yaml Cargo.toml Cargo.lock rust-toolchain.toml Dockerfile deploy .github/workflows tests/load gates config"
ACC_RECORD_PATHS="crates/core crates/net crates/store crates/bigbrotr/src/collect migrations Cargo.toml Cargo.lock"
ACC_SUBNETS=""

acc_fail() { echo "$ACC_NAME: $*" >&2; exit 1; }

# need TOOL...: fail with one line that names the first tool that is not installed (docs/spec/code.md#acceptance).
need() {
  for t in "$@"; do
    case $t in
      "docker compose") docker compose version > /dev/null 2>&1 || acc_fail "tool 'docker compose' is not installed" ;;
      *) command -v "$t" > /dev/null 2>&1 || acc_fail "tool $t is not installed: install it on this host" ;;
    esac
  done
}

# sha: the full commit under test.
sha() { git rev-parse --verify --quiet "${COMMIT:-origin/dev}^{commit}" || acc_fail "commit ${COMMIT:-origin/dev} not found"; }

# artefact NAME: download the CI artefact NAME of the commit under test, from its newest green push run of ci.yml,
# into $ACC_WORK/artefacts/<sha>/NAME (once); print that folder. Use: dir=$(artefact candidate).
artefact() {
  need gh git
  s=$(sha) || exit 1
  d="$ACC_WORK/artefacts/$s/$1"
  if [ ! -e "$d/.done" ]; then
    r=$(gh run list --workflow ci.yml --commit "$s" --event push --status success --limit 1 --json databaseId \
          -q '.[0].databaseId' 2> /dev/null) || r=""
    [ -n "$r" ] || acc_fail "no green push run of ci.yml for $s, so no artefact $1 (docs/spec/code.md#artefacts)"
    rm -rf "$d" && mkdir -p "$d"
    gh run download "$r" -n "$1" -D "$d" > /dev/null 2>&1 || acc_fail "run $r of $s has no artefact $1 (docs/spec/code.md#artefacts)"
    : > "$d/.done"
  fi
  echo "$d"
}

# candidate [DIR]: use the build in DIR (default: the CI artefact `candidate` of the commit under test); check its
# checksums; set CANDIDATE to DIR, IMAGE to the BigBrotr image that its compose.yaml pins and VERSION to the version of
# its first line (docs/spec/cli.md#upgrade).
candidate() {
  if [ -n "${1:-}" ]; then CANDIDATE=$1; else CANDIDATE=$(artefact candidate) || exit 1; fi
  { test -s "$CANDIDATE/compose.yaml" && test -s "$CANDIDATE/SHA256SUMS"; } || acc_fail "no compose.yaml and SHA256SUMS in $CANDIDATE"
  (cd "$CANDIDATE" && sha256sum -c --quiet --ignore-missing SHA256SUMS) > /dev/null || acc_fail "$CANDIDATE/compose.yaml does not match its SHA256SUMS"
  IMAGE=$(sed -n 's/^ *image: *\([^ #]*bigbrotr[^ #]*\).*/\1/p' "$CANDIDATE/compose.yaml" | grep -v -e clickhouse -e postgres -e replay | head -n 1)
  test -n "$IMAGE" || acc_fail "$CANDIDATE/compose.yaml names no BigBrotr image"
  VERSION=$(sed -n '1s/.*[Bb]ig[Bb]rotr \([0-9][0-9a-z.-]*\).*/\1/p' "$CANDIDATE/compose.yaml")
  test -n "$VERSION" || acc_fail "the first line of $CANDIDATE/compose.yaml names no version"
}

# install NAME [init flags]: a new install folder $ACC_WORK/NAME from the build of `candidate`: its compose.yaml, then
# `init --yes` as the operator's uid (docs/spec/deploy.md#compose). Sets DIR. The folder of an earlier run goes first.
install() {
  dir="$ACC_WORK/$1"; shift
  if [ -d "$dir" ]; then
    (cd "$dir" && docker compose down -v --remove-orphans > /dev/null 2>&1) || true
    rm -rf "$dir"
  fi
  mkdir -p "$dir"
  sub=$(edge_subnet) || exit 1
  ACC_SUBNETS="$ACC_SUBNETS $sub"
  {
    echo "services:"
    echo "  clickhouse: {ports: !reset []}"
    if grep -q '^  serve:' "$CANDIDATE/compose.yaml"; then
      echo "  serve: {ports: !reset [], environment: {BIGBROTR_EDGE_SUBNET: \"$sub\"}}"
    fi
    if grep -q '^  edge:' "$CANDIDATE/compose.yaml"; then
      echo "networks:"
      echo "  edge: {ipam: {config: !override [{subnet: \"$sub\"}]}}"
    fi
  } > "$dir/compose.override.yaml"
  docker run --rm --user "$(id -u):$(id -g)" -v "$dir:/run/bigbrotr" -w /run/bigbrotr \
    -v "$CANDIDATE/compose.yaml:/usr/share/bigbrotr/compose.yaml:ro" "$IMAGE" init --yes "$@" > "$dir/init.out" 2>&1 \
    || { tail -n 20 "$dir/init.out" >&2; acc_fail "init --yes in $dir failed"; }
  echo "COMPOSE_PROJECT_NAME=acc-$(basename "$dir" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9_\n-' '-')" >> "$dir/.env"
  ACC_DIRS="$ACC_DIRS $dir"
  # shellcheck disable=SC2034 # DIR is read by the script that sources this file
  DIR=$dir
}

# edge_subnet: a /28 for the `edge` network of a new install that no Docker network of this host uses
# (172.31.N.0/28, N from 1 to 254, and none that this script gave already; the default 172.31.255.0/28 stays for
# the staging stack), so installs run side by side.
edge_subnet() {
  used="$(docker network ls -q | xargs -r docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}} {{end}}' 2> /dev/null) $ACC_SUBNETS"
  n=1
  while [ $n -le 254 ]; do
    case " $used " in *" 172.31.$n.0/28 "*) n=$((n + 1)) ;; *) echo "172.31.$n.0/28"; return 0 ;; esac
  done
  acc_fail "no free 172.31.N.0/28 subnet for the edge network"
}

# hold DIR SERVICE...: put the services in a Compose profile that is never turned on, in the operator's own
# compose.override.yaml of that install (docs/spec/deploy.md#compose-override), keeping its other lines; so
# `docker compose up -d` leaves them stopped.
hold() {
  d=$1; shift
  for v in "$@"; do
    sed -i "/^services:\$/a\\  $v: {profiles: [held]}" "$d/compose.override.yaml"
  done
}

# up DIR [SERVICE...]: config env (the documented step after a change of .env, secrets or bigbrotr.toml,
# docs/spec/deploy.md#compose), config check, then docker compose up -d --wait (of the services named, else all).
up() {
  d=$1; shift
  (cd "$d" && ./bigbrotr config env > /dev/null && ./bigbrotr config check > /dev/null && docker compose up -d --wait "$@" > /dev/null 2>&1) \
    || acc_fail "the stack in $d did not start (config env, config check, docker compose up -d --wait $*)"
}

# down_all: stop every stack this script started; the folders stay in $ACC_WORK to read after a failure.
down_all() {
  for d in $ACC_DIRS; do (cd "$d" && docker compose down --remove-orphans > /dev/null 2>&1) || true; done
}

# run_migrate DIR [ARGS]: the service `migrate` of that installation with its own command, as `docker compose up -d`
# runs it (it has every engine secret, docs/spec/deploy.md#secrets), at most 1,800 s; returns its exit code, its output
# on stdout. ARGS replace the command. --no-deps: the engines must already run (start them with `up DIR clickhouse
# postgres` or `docker compose up -d --wait clickhouse postgres` first); compose never recreates an engine here, so an
# engine setting such as SYSTEM STOP MERGES stays.
run_migrate() {
  d=$1; shift
  (cd "$d" && timeout 1800 docker compose run --rm --no-deps -T migrate "$@" < /dev/null 2>&1)
}

# bb DIR ARGS: a command of the product in that installation, through its wrapper.
bb() { d=$1; shift; (cd "$d" && ./bigbrotr "$@"); }

# ch DIR QUERY: the script's own SQL on the ClickHouse of that installation, as admin; tab-separated rows.
ch() {
  (cd "$1" && CLICKHOUSE_PASSWORD=$(cat secrets/ch_admin) docker compose exec -T -e CLICKHOUSE_PASSWORD clickhouse \
    clickhouse-client --user admin --query "$2" < /dev/null)
}

# pg DIR QUERY: the script's own SQL on the PostgreSQL of that installation; space-separated rows.
pg() {
  (cd "$1" && docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' ' -v ON_ERROR_STOP=1 -c "$2" < /dev/null)
}

# bb_counts DIR: one line "<view> <rows>" per scan view of the database bb (a parametric lookup view needs its
# arguments, so it has no count of its own), in name order, counted by the script's own SQL.
bb_counts() {
  for v in $(ch "$1" "SELECT name FROM system.tables WHERE database = 'bb' AND engine = 'View'
                       AND position(create_table_query, '{') = 0 ORDER BY name"); do
    echo "$v $(ch "$1" "SELECT count() FROM bb.\`$v\`")"
  done
}

# day_window: an export holds only closed insert days (docs/spec/data.md#export), so v0.4 rows 3 and 4 collect at the end
# of a UTC day and export after its statistics job of 00:15 UTC. Outside their start window they stop at once.
day_window() {
  hm=$(date -u +%H%M)
  { [ "$hm" -ge 2220 ] && [ "$hm" -lt 2315 ]; } || acc_fail "starts only between 22:20 and 23:15 UTC (now $(date -u +%H:%M)): it exports the insert day of its collect after the job of 00:15 UTC"
}

# closed_day DIR DAY HOURS [TABLE]: wait until maintain of that installation has run its job for the insert day DAY (days
# since 1970-01-01): the `derived` row of each table that the job of an insert day fills (docs/spec/statistics.md; not a
# locator, relay_health_day or a table of months), or of TABLE alone, has state ok and `done_ins` at least DAY. The job
# can still work on the tables of months then, and hold its locks. A table with no row yet is not waited for, but `current` is. It fails HOURS hours after the call.
closed_day() {
  stop=$(($(date -u +%s) + $3 * 3600))
  tables="'active_authors', 'author_day', 'author_kind', 'author_relay', 'coverage_month', 'coverage_span', 'current',
    'deletion', 'facet_month', 'follows', 'kind_day', 'relay_day', 'relay_declared', 'relay_kind_month', 'relay_list',
    'relay_list_stats', 'relay_span', 'replication', 'seen_day', 'write_relay_span'"
  [ -z "${4:-}" ] || tables="'$4'"
  until [ "$(pg "$1" "SELECT count(*) FILTER (WHERE state != 'ok' OR done_ins < $2), count(*) FILTER (WHERE tbl = '${4:-current}')
                      FROM derived WHERE tbl IN ($tables)")" = "0 1" ]; do
    [ "$(date -u +%s)" -lt "$stop" ] \
      || acc_fail "maintain has not closed the insert day $(date -u -d "@$(($2 * 86400))" +%F) on $(basename "$1") after $3 h (a derived row not ok or behind)"
    sleep 30
  done
}

# snapshot DIR: the state that "nothing written" compares (docs/EXIT.md#upgrades), one line per object. ClickHouse:
# every table and view outside the system databases with its engine, metadata_modification_time, row count, the newest
# modification_time of its active parts and its count of mutations. PostgreSQL: every relation of the user schemas with
# its kind and the MD5 of its columns and types, then every table with its exact row count and
# n_tup_ins + n_tup_upd + n_tup_del. Take the first one after `quiesce`.
snapshot() {
  ch "$1" "SELECT 'ch', t.database, t.name, t.engine, t.metadata_modification_time, ifNull(p.r, 0), p.m, ifNull(u.n, 0)
           FROM system.tables AS t
           LEFT JOIN (SELECT database, table, sum(rows) AS r, max(modification_time) AS m FROM system.parts
                      WHERE active GROUP BY database, table) AS p ON p.database = t.database AND p.table = t.name
           LEFT JOIN (SELECT database, table, count() AS n FROM system.mutations GROUP BY database, table) AS u
                  ON u.database = t.database AND u.table = t.name
           WHERE t.database NOT IN ('system', 'information_schema', 'INFORMATION_SCHEMA') AND NOT t.is_temporary
           ORDER BY t.database, t.name FORMAT TSV" || acc_fail "the ClickHouse snapshot failed"
  out=$(pg "$1" "SELECT 'pg-rel', n.nspname::text, c.relname::text, c.relkind::text,
                        md5(coalesce((SELECT string_agg(a.attname || ':' || format_type(a.atttypid, a.atttypmod), ',' ORDER BY a.attnum)
                                      FROM pg_attribute AS a WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped), ''))
                 FROM pg_class AS c JOIN pg_namespace AS n ON n.oid = c.relnamespace
                 WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%'
                 UNION ALL
                 SELECT 'pg', schemaname::text, relname::text,
                        (xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM %I.%I', schemaname, relname),
                                                             false, true, '')))[1]::text,
                        (n_tup_ins + n_tup_upd + n_tup_del)::text
                 FROM pg_stat_user_tables ORDER BY 1, 2, 3") || acc_fail "the PostgreSQL snapshot failed"
  [ -n "$out" ] || acc_fail "the PostgreSQL snapshot is empty"
  printf '%s\n' "$out" | tr ' ' '\t'
}

# quiesce DIR: stop the background merges of that installation's ClickHouse (SYSTEM STOP MERGES: an engine setting of
# a test stack, no data), then wait, at most 600 s each, until no merge or mutation part runs (system.merges) and no
# other query runs (system.processes: a query whose HTTP client went away, such as one of an exited migrate, runs on).
# A queued mutation does not run while merges are stopped, so it stays in system.mutations for the snapshot to count.
# Call it before each snapshot; again after anything that may restart the engine (a restart starts the merges).
quiesce() {
  ch "$1" "SYSTEM STOP MERGES" > /dev/null || acc_fail "SYSTEM STOP MERGES failed"
  i=0
  while [ "$(ch "$1" "SELECT count() FROM system.merges")" != 0 ]; do
    i=$((i + 1)); [ $i -le 120 ] || acc_fail "merges still run after 600 s"
    sleep 5
  done
  i=0
  while [ "$(ch "$1" "SELECT count() FROM system.processes WHERE query_id != queryID()")" != 0 ]; do
    i=$((i + 1)); [ $i -le 120 ] || acc_fail "a ClickHouse query still runs after 600 s"
    sleep 5
  done
}

# same_build DIR SERVICE: the image that SERVICE of that Compose project runs is the build of the commit under test:
# its label org.opencontainers.image.revision equals the full commit (docs/spec/code.md#artefacts).
same_build() {
  s=$(sha) || exit 1
  c=$(cd "$1" && docker compose ps -q "$2" | head -n 1)
  [ -n "$c" ] || acc_fail "$2 does not run in $1"
  r=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$c" 2> /dev/null)
  [ "$r" = "$s" ] || acc_fail "$2 in $1 runs the build of '${r:-no revision label}', not of the commit under test $s"
}

# fingerprint: the fingerprint of the file of tables on stdin (docs/spec/data.md#fingerprint), by the script's own reader
# of that rule. The path is taken here, because a script can change its folder.
ACC_FINGERPRINT=$(pwd)/tests/acceptance/oracle/fingerprint.py
fingerprint() { python3 "$ACC_FINGERPRINT"; }

# ledger_equal DIR: the migration ledger of each engine equals the migration files of the commit under test
# (docs/spec/data.md#migrations): one row per file, version and name from the file name NNNN_name.sql, sha256 the
# fingerprint of the file, and no other row. Fails with one line that names the first difference.
ledger_equal() {
  s=$(sha) || exit 1
  for e in clickhouse postgres; do
    want=$(git ls-tree --name-only "$s" "migrations/$e/" | while read -r f; do
      b=$(basename "$f" .sql)
      case $b in [0-9][0-9][0-9][0-9]_*) ;; *) continue ;; esac
      printf '%d %s %s\n' "$(echo "${b%%_*}" | sed 's/^0*//; s/^$/0/')" "${b#*_}" "$(git show "$s:$f" | fingerprint)"
    done | sort -n)
    [ -n "$want" ] || acc_fail "the commit $s has no file in migrations/$e/"
    if [ "$e" = clickhouse ]; then
      got=$(ch "$1" "SELECT version, name, sha256 FROM bigbrotr.schema_migrations ORDER BY version FORMAT TSV" | tr '\t' ' ')
    else
      got=$(pg "$1" "SELECT version, name, sha256 FROM schema_migrations ORDER BY version")
    fi
    if [ "$got" != "$want" ]; then
      d1=$(printf '%s\n' "$want" | grep -vxF -e "$got" | head -n 1); d2=$(printf '%s\n' "$got" | grep -vxF -e "$want" | head -n 1)
      acc_fail "the $e ledger differs from migrations/$e/ of $s: file row '${d1:-none}', ledger row '${d2:-none}'"
    fi
  done
}

# report KIND FLAGS [COMMAND]: print the path of the newest report.json of the load test (KIND loadtest) or of the crash drill
# (KIND crash-drill) whose `flags` equal FLAGS and whose commit has the code of the commit under test (an ancestor, with
# no change in ACC_BUILD_PATHS between them). The reports are under the git common directory, so they outlive
# the checkout of a tools/longrun job (docs/spec/code.md#load-report). With no such report, the script runs the harness
# now: COMMAND (default tests/load/run FLAGS for loadtest, tests/load/crash-drill FLAGS for crash-drill), for example
# gates/density/run for a report whose FLAGS are empty.
report() {
  need jq git
  s=$(sha) || exit 1
  base="$(git rev-parse --path-format=absolute --git-common-dir)/$1"
  pick() {
    for f in $(printf '%s\n' "$base"/*/report.json | sort -r); do
      [ -f "$f" ] || continue
      [ "$(jq -r '.flags // ""' "$f" 2> /dev/null)" = "$2" ] || continue
      c=$(jq -r '.commit // ""' "$f")
      git merge-base --is-ancestor "$c" "$s" 2> /dev/null || continue
      # shellcheck disable=SC2086 # the paths are words
      [ -z "$(git diff --name-only "$c" "$s" -- $ACC_BUILD_PATHS)" ] || continue
      echo "$f"; return 0
    done
    return 1
  }
  if f=$(pick "$1" "$2"); then echo "$f"; return 0; fi
  case $1 in
    loadtest) h=${3:-tests/load/run} ;;
    crash-drill) h=${3:-tests/load/crash-drill} ;;
    *) acc_fail "report: unknown kind $1" ;;
  esac
  [ -x "$h" ] || acc_fail "$h does not exist yet and no report of '$1 $2' has the code of $s: not built, so not passed"
  mkdir -p "$ACC_WORK"
  # shellcheck disable=SC2086 # FLAGS are words
  "$h" $2 > "$ACC_WORK/$ACC_NAME.harness.log" 2>&1 || { tail -n 20 "$ACC_WORK/$ACC_NAME.harness.log" >&2; acc_fail "$h $2 failed"; }
  f=$(pick "$1" "$2") || acc_fail "$h $2 wrote no report.json with these flags and commit $s"
  echo "$f"
}

# measure FILE ROW NAME [KEY VALUE ...]: the value of one measure of a report (docs/spec/code.md#load-report); the
# pairs select by step, during, path, parts or view. Fails unless exactly one measure matches.
measure() {
  f=$1; r=$2; n=$3; shift 3
  sel=".row == \"$r\" and .name == \"$n\""
  while [ $# -ge 2 ]; do
    case $1 in step|parts) sel="$sel and .$1 == $2" ;; *) sel="$sel and (.$1 | tostring) == \"$2\"" ;; esac
    shift 2
  done
  v=$(jq -r "[.measures[] | select($sel) | .value] | if length == 1 then .[0] | tostring else \"count=\" + (length | tostring) end" "$f") \
    || acc_fail "$f is not a load test report"
  case $v in count=*) acc_fail "$f: ${v#count=} measures match ($sel), want 1" ;; esac
  echo "$v"
}

# check VALUE OP LIMIT TEXT: fail with TEXT unless VALUE is a number and VALUE OP LIMIT holds (OP one of <= < >= > ==).
check() {
  awk -v a="$1" -v b="$3" -v op="$2" 'BEGIN { if (a !~ /^-?[0-9]+(\.[0-9]+)?([eE][-+]?[0-9]+)?$/) exit 1
    if (op == "<=") exit !(a + 0 <= b + 0); if (op == "<") exit !(a + 0 < b + 0); if (op == ">=") exit !(a + 0 >= b + 0)
    if (op == ">") exit !(a + 0 > b + 0); if (op == "==") exit !(a + 0 == b + 0); exit 1 }' \
    || acc_fail "$4: $1, want $2 $3"
}

# The rows of a run (docs/EXIT.md#runs). RUN is the run folder, DIR the staging install folder.
# run_marks RUN DIR SERVICE...: in the start mode, after RUN_START: "<service> <container Id> <raw State.StartedAt>" of
# each service, to RUN/restarts. The raw StartedAt keeps its fraction of a second, because two starts can fall in one
# second. RestartCount is no mark: Docker sets it to 0 on `docker restart`, on a stop and start and on a daemon restart.
# A service that started at or after RUN_START fails: an OOM kill and a restart by the policy between RUN_START and
# this mark would leave no trace in the marks.
run_marks() {
  r=$1; d=$2; shift 2
  t0=$(cat "$r/RUN_START") || acc_fail "no $r/RUN_START: write it before run_marks"
  : > "$r/restarts"
  for v in "$@"; do
    c=$(cd "$d" && docker compose ps -q "$v" | head -n 1)
    [ -n "$c" ] || acc_fail "$v does not run in $d at the start of the run"
    m=$(docker inspect -f '{{.Id}} {{.State.StartedAt}} {{.State.Status}}' "$c") || acc_fail "cannot inspect $v"
    read -r id st status <<EOF
$m
EOF
    [ "$status" = running ] || acc_fail "$v is $status, not running, at the start of the run"
    [ "$(date -d "$st" +%s%3N)" -lt "$t0" ] || acc_fail "$v started at $st, not before RUN_START: a kill before it could be missed"
    echo "$v $id $st" >> "$r/restarts"
  done
}

# run_commit RUN: RUN_COMMIT is an ancestor of the commit under test and the record path is the same in both.
run_commit() {
  s=$(sha) || exit 1
  rc=$(cat "$1/RUN_COMMIT" 2> /dev/null) || rc=""
  echo "$rc" | grep -qxE '[0-9a-f]{40}' || acc_fail "no RUN_COMMIT in $1"
  git merge-base --is-ancestor "$rc" "$s" 2> /dev/null || acc_fail "RUN_COMMIT $rc is not an ancestor of the commit under test $s"
  # shellcheck disable=SC2086 # the paths are words
  ch_paths=$(git diff --name-only "$rc" "$s" -- $ACC_RECORD_PATHS | head -n 3 | tr '\n' ' ')
  [ -z "$ch_paths" ] || acc_fail "the record path changed since RUN_COMMIT $rc ($ch_paths): the run starts again"
}

# run_build RUN: sets COMMIT to RUN_COMMIT, the commit whose artefacts RUN installed, when it counts for the commit under
# test: an ancestor of it, with no change since in a build path or in the test migration.
run_build() {
  s=$(sha) || exit 1
  rc=$(cat "$1/RUN_COMMIT" 2> /dev/null) || rc=""
  echo "$rc" | grep -qxE '[0-9a-f]{40}' || acc_fail "no RUN_COMMIT in $1"
  git merge-base --is-ancestor "$rc" "$s" 2> /dev/null || acc_fail "RUN_COMMIT $rc is not an ancestor of the commit under test $s"
  # shellcheck disable=SC2086 # the paths are words
  ch_paths=$(git diff --name-only "$rc" "$s" -- $ACC_BUILD_PATHS tests/upgrade | head -n 3 | tr '\n' ' ')
  [ -z "$ch_paths" ] || acc_fail "the build changed since RUN_COMMIT $rc ($ch_paths): judge the run with COMMIT=$rc, or start it again"
  COMMIT=$rc
}

# no_oom RUN DIR: oom_kill 0 for each service of RUN/restarts, by the marks of docs/EXIT.md#runs. First oom_kill 0 in
# the cgroup memory.events of the container of RUN_START, read from the host (the image may have no `cat`; systemd
# cgroup driver, cgroup v2); a file that cannot be read is not 0. Then the state: the service has the same container
# Id and the same raw StartedAt as at RUN_START, and State.Status is running (State.Running stays true while the
# restart policy waits). This order matters: until Docker sees a kill of the main process it can still answer running
# with the old StartedAt, but then the cgroup of the killed start reads oom_kill 1 or is gone. A kill of the main
# process gives a new StartedAt or a stopped container; a kill of a child adds 1 to the cgroup counter. The `oom`
# events of `docker events` see no kill that these marks miss, and the daemon keeps only its last 256 events, so the
# check does not read them.
no_oom() {
  r=$1; d=$2
  test -s "$r/restarts" || acc_fail "no $r/restarts: the start mode did not run run_marks"
  while read -r v c0 s0; do
    k=$(sed -n 's/^oom_kill \([0-9]*\)$/\1/p' "/sys/fs/cgroup/system.slice/docker-$c0.scope/memory.events" 2> /dev/null)
    [ "${k:-x}" = 0 ] || acc_fail "oom_kill of $v is ${k:-unknown: its cgroup cannot be read, so the start of RUN_START ended}"
    c=$(cd "$d" && docker compose ps -a -q "$v" | head -n 1)
    m=$(docker inspect -f '{{.Id}} {{.State.StartedAt}} {{.State.Status}}' "$c" 2> /dev/null) || m=""
    [ "$m" = "$c0 $s0 running" ] || acc_fail "$v is not the running container of RUN_START with its start ('$c0 $s0 running' at RUN_START, '$m' now): it restarted or stopped, so an OOM kill is not excluded"
  done < "$r/restarts"
}

# no_insert_rejected RUN DIR: no INSERT with an exception in ClickHouse system.query_log since RUN_START, and the
# alert_state row of InsertRejected not firing, with since and resolved_at before RUN_START or empty.
no_insert_rejected() {
  r=$1; d=$2; t=$(cat "$r/RUN_START")
  ch "$d" "SYSTEM FLUSH LOGS" > /dev/null || acc_fail "SYSTEM FLUSH LOGS failed"
  n=$(ch "$d" "SELECT count() FROM system.query_log WHERE query_kind = 'Insert'
               AND type IN ('ExceptionBeforeStart', 'ExceptionWhileProcessing')
               AND event_time_microseconds >= fromUnixTimestamp64Milli(toInt64($t))") || acc_fail "system.query_log cannot be read"
  [ "$n" = 0 ] || acc_fail "$n inserts were rejected since RUN_START (system.query_log)"
  ok=$(ch "$d" "SELECT count() FROM system.query_log WHERE query_kind = 'Insert' AND type = 'QueryFinish'
                AND event_time_microseconds >= fromUnixTimestamp64Milli(toInt64($t))") || acc_fail "system.query_log cannot be read"
  [ "${ok:-0}" -gt 0 ] || acc_fail "system.query_log holds no finished INSERT since RUN_START: query logging is off, so rejected inserts cannot be counted"
  a=$(pg "$d" "SELECT count(*) FROM alert_state WHERE alert = 'InsertRejected' AND (state = 'firing'
               OR since >= to_timestamp($t / 1000.0) OR resolved_at >= to_timestamp($t / 1000.0))") || acc_fail "alert_state cannot be read"
  [ "$a" = 0 ] || acc_fail "InsertRejected fired since RUN_START (alert_state)"
}

# The tables of the record: every one but the working tables of the jobs (docs/spec/statistics.md#working-new) with their
# _slice, _next and _part, which hold the rows of the last run. A condition on system.parts for the bytes per event.
RECORD_TABLES="NOT match(table, '^(day_bodies|day_pairs|day_events|day_new|day_tags|day_faults|list_versions|month_bodies|month_events|author_month_work|holder_groups|absence_pairs|rank_seeds|rank_targets|rank_follows|rank_nodes|rank_scores)\$|_(slice|next|part)\$')"

# conn_budget DIR FILTER_RELAY FILTER_HOST: the connection budget that refills (docs/spec/collect.md#limits), from the
# rows of checks that made a connection. In any stretch of m minutes at most 12 + m/5 of them reached one relay and
# 60 + m one host. One line for a relay and one for a host, the fullest of each: "who id over most at": `over` is the
# largest count of a stretch less m/5 (or m), so the budget is 12 (or 60), and `slack` = 5 s for the time between
# the budget and the `at` of the row. Then one line "unreached relay id most": the most dials that reached nothing,
# to one relay in 60 minutes. They are said and not judged: one of live or census is given back, one of history is not,
# and the rows of live and history are the same.
# An `open` that failed reached nothing when it has no address that answered (`ip`; empty through Tor too) and no time
# of TLS or of the upgrade: both writers fill these. The other checks have the reason only. The rule lets a relay or a
# host have one or two more (collect.md#limits), so the callers pass 14 and 62.
conn_budget() {
  d=$1; fr=$2; fh=$3; slack=5
  lost="((type = 'open' AND status != 'ok' AND ip IS NULL AND tls_ms IS NULL AND upgrade_ms IS NULL) OR (type != 'open' AND reason IN ('dns', 'no-name', 'port-closed', 'unreachable')))"
  for w in "relay $fr" "host $fh"; do
    k=${w%% *}; f=${w#* }; [ "$k" = relay ] && step=300 || step=60
    ch "$d" "SELECT '$k', id, ceil(over - $slack / $step), toString(toDateTime(t, 'UTC')) FROM (
        SELECT id, t, n - t / $step - min(n - t / $step) OVER (PARTITION BY id ORDER BY n ROWS UNBOUNDED PRECEDING) + 1 AS over FROM (
          SELECT toString($k) AS id, toUnixTimestamp64Milli(at) / 1000 AS t, row_number() OVER (PARTITION BY $k ORDER BY at) AS n
          FROM bigbrotr.checks WHERE ($f) AND NOT $lost)) ORDER BY over DESC, id LIMIT 1 FORMAT TSV" || return 1
  done
  ch "$d" "SELECT 'unreached', id, max(c), '' FROM (
      SELECT toString(relay) AS id, count() OVER (PARTITION BY relay ORDER BY toUnixTimestamp(at) RANGE BETWEEN 3599 PRECEDING AND CURRENT ROW) AS c
      FROM bigbrotr.checks WHERE ($fr) AND $lost) GROUP BY id ORDER BY max(c) DESC, id LIMIT 1 FORMAT TSV"
}
