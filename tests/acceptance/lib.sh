# shellcheck shell=sh
# tests/acceptance/lib.sh: what the scripts of this folder share (docs/EXIT.md). It has no product code: it takes the
# builds from the artefacts of CI (docs/spec/code.md#artefacts), follows the documented steps of an operator
# (docs/spec/deploy.md) and reads the engines with its own SQL. The scripts run from the root of the repository.
#   COMMIT    the commit under test (default: the head of origin/dev)
#   ACC_WORK  where the downloads, the installations and the logs go
#   ACC_BACKUP  where a script makes the folder of its backups ; no default: on another disk than ACC_WORK and the system
# Each installation is a Compose project of its own, with no published port and its own `edge` subnet, so several run
# side by side with staging.
ACC_NAME=$(basename "$0" .sh)
ACC_WORK=${ACC_WORK:-/work/scratch/acceptance}
ACC_DIRS=""
ACC_SUBNETS=""
# shellcheck disable=SC2034 # read by the scripts
ORACLE=$(pwd)/tests/acceptance/oracle

acc_fail() { echo "$ACC_NAME: $*" >&2; exit 1; }
[ -z "$(git status --porcelain -- tests/acceptance 2>&1)" ] || acc_fail "tests/acceptance has changes that are not committed: it judges nothing"

# need TOOL...: fail with one line that names the first tool that is not installed.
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

# artefact NAME: the folder with the CI artefact NAME of the commit under test, from its newest green push run.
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

# candidate [DIR]: use the build in DIR (default: the artefact `candidate`), after a check of its sums. Sets CANDIDATE,
# IMAGE (the image that its compose.yaml pins) and VERSION (from its first line).
candidate() {
  if [ -n "${1:-}" ]; then CANDIDATE=$1; else CANDIDATE=$(artefact candidate) || exit 1; fi
  { test -s "$CANDIDATE/compose.yaml" && test -s "$CANDIDATE/SHA256SUMS"; } || acc_fail "no compose.yaml and SHA256SUMS in $CANDIDATE"
  (cd "$CANDIDATE" && sha256sum -c --quiet --ignore-missing SHA256SUMS) > /dev/null || acc_fail "$CANDIDATE/compose.yaml does not match its SHA256SUMS"
  IMAGE=$(sed -n 's/^ *image: *\([^ #]*bigbrotr[^ #]*\).*/\1/p' "$CANDIDATE/compose.yaml" | grep -v -e clickhouse -e postgres -e replay | head -n 1)
  test -n "$IMAGE" || acc_fail "$CANDIDATE/compose.yaml names no BigBrotr image"
  VERSION=$(sed -n '1s/.*[Bb]ig[Bb]rotr \([0-9][0-9a-z.-]*\).*/\1/p' "$CANDIDATE/compose.yaml")
  test -n "$VERSION" || acc_fail "the first line of $CANDIDATE/compose.yaml names no version"
}

# install NAME [init flags]: a new installation in $ACC_WORK/NAME from the build of `candidate`, by `init --yes`
# (docs/spec/deploy.md#compose). Sets DIR. The installation of an earlier run with this name goes first.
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
  DIR=$dir
}

# edge_subnet: a free 172.31.N.0/28 for the `edge` network of an installation (staging has the default, N = 255).
edge_subnet() {
  used="$(docker network ls -q | xargs -r docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}} {{end}}' 2> /dev/null) $ACC_SUBNETS"
  n=1
  while [ $n -le 254 ]; do
    case " $used " in *" 172.31.$n.0/28 "*) n=$((n + 1)) ;; *) echo "172.31.$n.0/28"; return 0 ;; esac
  done
  acc_fail "no free 172.31.N.0/28 subnet for the edge network"
}

# staging [FOLDER]: DIR is the install folder of the running stack that the script reads (default: staging), and RUNS
# the folder of its runs, where deploy/staging/install looks for RUN_START.
staging() {
  DIR=$(cd "${1:-/data/staging/current}" 2> /dev/null && pwd -P) || acc_fail "no stack in ${1:-/data/staging/current} (docs/spec/deploy.md#staging)"
  { [ -s "$DIR/compose.yaml" ] && [ -s "$DIR/secrets/ch_admin" ]; } || acc_fail "$DIR holds no compose.yaml with secrets/ch_admin"
  # shellcheck disable=SC2034 # read by the scripts
  RUNS=$(dirname "$DIR")
  export STAGING="$DIR"   # oracle.py reads this stack
}

# seconds LENGTH: the seconds of 65m, 12h or 7d.
seconds() {
  case $1 in
    *[!0-9]*[!0-9]* | [!0-9]* | "") acc_fail "a length is a number with m, h or d, not '$1'" ;;
    *m) echo $((${1%m} * 60)) ;;
    *h) echo $((${1%h} * 3600)) ;;
    *d) echo $((${1%d} * 86400)) ;;
    *) acc_fail "a length is a number with m, h or d, not '$1'" ;;
  esac
}

# ran LENGTH: RUN is the folder of the run of run.sh with this length, START its start in ms. It ran the commit under
# test and it is over.
ran() {
  RUN=$RUNS/run-$1
  [ -s "$RUN/RUN_START" ] || acc_fail "no $RUN/RUN_START: run.sh start $1 did not run"
  START=$(cat "$RUN/RUN_START"); len=$(seconds "$1") || exit 1
  [ "$(date +%s%3N)" -ge $((START + len * 1000)) ] || acc_fail "the run of $1 is not over"
  [ "$(cat "$RUN/commit")" = "$(sha)" ] || acc_fail "the run is of the build $(cat "$RUN/commit"), not of $(sha): name it with COMMIT"
}

# hold DIR SERVICE...: `docker compose up -d` leaves these services stopped (docs/spec/deploy.md#compose-override).
hold() {
  d=$1; shift
  for v in "$@"; do
    sed -i "/^services:\$/a\\  $v: {profiles: [held]}" "$d/compose.override.yaml"
  done
}

# up DIR [SERVICE...]: config env, config check, then docker compose up -d --wait.
up() {
  d=$1; shift
  (cd "$d" && ./bigbrotr config env > /dev/null && ./bigbrotr config check > /dev/null && docker compose up -d --wait "$@" > /dev/null 2>&1) \
    || acc_fail "the stack in $d did not start (config env, config check, docker compose up -d --wait $*)"
}

# down_all: stop every stack of this script; the folders stay to read after a failure.
down_all() {
  for d in $ACC_DIRS; do (cd "$d" && docker compose down --remove-orphans > /dev/null 2>&1) || true; done
}

# run_migrate DIR [ARGS]: the service `migrate` with its own command, or with ARGS, at most 1,800 s. Its output is on
# stdout. The engines must run; --no-deps keeps them as they are, also with their merges stopped.
run_migrate() {
  d=$1; shift
  (cd "$d" && timeout 1800 docker compose run --rm --no-deps -T migrate "$@" < /dev/null 2>&1)
}

# bb DIR ARGS: a command of the product in that installation, through its wrapper.
bb() { d=$1; shift; (cd "$d" && ./bigbrotr "$@"); }

# ch DIR QUERY: SQL on ClickHouse as admin; tab-separated rows.
ch() {
  (cd "$1" && CLICKHOUSE_PASSWORD=$(cat secrets/ch_admin) docker compose exec -T -e CLICKHOUSE_PASSWORD clickhouse \
    clickhouse-client --user admin --query "$2" < /dev/null)
}

# pg DIR QUERY: SQL on PostgreSQL; space-separated rows.
pg() {
  (cd "$1" && docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -F ' ' -v ON_ERROR_STOP=1 -c "$2" < /dev/null)
}

# cid DIR SERVICE: the container of a service.
cid() { (cd "$1" && docker compose ps -q "$2" | head -n 1); }

# counts DIR [WHERE]: "<view> <rows>" for each scan view of `bb`, by the script's own SQL. A lookup view needs its
# arguments, so it has no count. Three views read tables that no backup holds and that census and maintain write again
# (docs/spec/deploy.md#backup). WHERE applies to the views with a column insert_day.
counts() {
  for v in $(ch "$1" "SELECT t.name || if(t.name IN (SELECT table FROM system.columns WHERE database = 'bb' AND name = 'insert_day'), ':day', '')
                      FROM system.tables AS t WHERE t.database = 'bb' AND t.engine = 'View' AND position(t.create_table_query, '{') = 0
                        AND t.name NOT IN ('relay_check_latest', 'relay_health_day', 'derived_state') ORDER BY t.name"); do
    w=""; case $v in *:day) w=${2:+"WHERE $2"} ;; esac
    n=$(ch "$1" "SELECT count() FROM bb.\`${v%:day}\` $w") || acc_fail "bb.${v%:day} on $(basename "$1") cannot be counted"
    echo "${v%:day} $n"
  done
}

# day_window: an export holds closed insert days only (docs/spec/data.md#export), so a script that exports collects at
# the end of a UTC day and exports after the job of 00:15 UTC. Outside this window it stops at once.
day_window() {
  hm=$(date -u +%H%M)
  { [ "$hm" -ge 2220 ] && [ "$hm" -lt 2315 ]; } || acc_fail "starts only between 22:20 and 23:15 UTC (now $(date -u +%H:%M)): it exports the insert day of its collect after the job of 00:15 UTC"
}

# day_closed DIR DAY HOURS [TABLE]: wait until maintain has done the insert day DAY (days since 1970-01-01) for TABLE,
# or for each table of the day job, by their names in the code under test. A table with no row in `derived` is not
# waited for, but `current` is.
day_closed() {
  stop=$(($(date -u +%s) + $3 * 3600))
  if [ -n "${4:-}" ]; then
    tables="'$4'"
  else
    s=$(sha) || exit 1
    tables=$(git show "$s:crates/jobs/src/stats/day/step.rs" | sed -n "s/^ *table: \"\([a-z0-9_]*\)\",\$/'\1'/p" | sort -u | paste -sd, -)
    case $tables in *"'current'"*) ;; *) acc_fail "crates/jobs/src/stats/day/step.rs of $s names no table 'current': day_closed must learn where the day job lists its tables" ;; esac
  fi
  until [ "$(pg "$1" "SELECT count(*) FILTER (WHERE state != 'ok' OR done_ins < $2), count(*) FILTER (WHERE tbl = '${4:-current}')
                      FROM derived WHERE tbl IN ($tables)")" = "0 1" ]; do
    [ "$(date -u +%s)" -lt "$stop" ] \
      || acc_fail "maintain has not closed the insert day $(date -u -d "@$(($2 * 86400))" +%F) on $(basename "$1") after $3 h (a derived row not ok or behind)"
    sleep 30
  done
}

# room FOLDER GB: fail when the disk of FOLDER has less free space.
room() {
  [ "$(df -B1000000000 --output=avail "$1" | tail -n 1)" -ge "$2" ] || acc_fail "$1 has less than $2 GB free for the backup"
}

# backup_folder GB: BACKUP is an empty folder of this script inside ACC_BACKUP, on another file system than ACC_WORK
# (docs/spec/deploy.md#backup), with this room.
backup_folder() {
  [ -n "${ACC_BACKUP:-}" ] || acc_fail "name ACC_BACKUP: a folder on another disk than $ACC_WORK and the system"
  BACKUP=$(cd "$ACC_BACKUP" && pwd)/bigbrotr-acceptance-$ACC_NAME || acc_fail "no folder ACC_BACKUP=$ACC_BACKUP"
  rm -rf "$BACKUP"; mkdir -p "$BACKUP" "$ACC_WORK"
  [ "$(stat -c %d "$BACKUP")" != "$(stat -c %d "$ACC_WORK")" ] || acc_fail "$BACKUP is on the file system of $ACC_WORK: name another place with ACC_BACKUP"
  [ "$(stat -c %d "$BACKUP")" != "$(stat -c %d /)" ] || acc_fail "$BACKUP is on the disk of the system: name another place with ACC_BACKUP"
  room "$BACKUP" "$1"
}

# rebuild DIR TABLE: `rebuild TABLE`, asked again for an hour while a job of maintain holds the lock of the table.
rebuild() {
  end=$(($(date +%s) + 3600)); log="$ACC_WORK/$ACC_NAME-rebuild.log"
  until bb "$1" rebuild "$2" --json < /dev/null > "$log" 2>&1; do
    { grep -q rebuild-running "$log" && [ "$(date +%s)" -lt "$end" ]; } || { tail -n 20 "$log" >&2; acc_fail "rebuild $2 on $(basename "$1") failed"; }
    sleep 30
  done
}

# snapshot DIR: the state that "nothing written" compares, one line per object. ClickHouse: engine, time of the last
# change, rows, newest part and count of mutations of each table and view. PostgreSQL: each relation with the MD5 of its
# columns, then each table with its rows and its count of changed rows. Call `quiesce` before the first one.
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

# quiesce DIR: stop the merges of ClickHouse and wait, at most 600 s each, until no merge and no other query runs. A
# query of a client that went away runs on. A restart of the engine starts the merges again.
quiesce() {
  ch "$1" "SYSTEM STOP MERGES" > /dev/null || acc_fail "SYSTEM STOP MERGES failed"
  for q in "system.merges" "system.processes WHERE query_id != queryID()"; do
    i=0
    while [ "$(ch "$1" "SELECT count() FROM $q")" != 0 ]; do
      i=$((i + 1)); [ $i -le 120 ] || acc_fail "${q%% *} is not empty after 600 s"
      sleep 5
    done
  done
}

# same_build DIR SERVICE...: each service runs the build of the commit under test, by the revision label of its image.
same_build() {
  d=$1; shift
  s=$(sha) || exit 1
  for v in "$@"; do
    c=$(cid "$d" "$v")
    [ -n "$c" ] || acc_fail "$v does not run in $d"
    r=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$c" 2> /dev/null)
    [ "$r" = "$s" ] || acc_fail "$v in $d runs the build of '${r:-no revision label}', not of the commit under test $s"
  done
}

# fingerprint: the fingerprint of the file of tables on stdin (docs/spec/data.md#fingerprint), by our own reader.
fingerprint() { python3 "$ORACLE/fingerprint.py"; }

# ledger_equal DIR [FINGERPRINT]: the ledger of each engine has one row for each migration file of the commit under test,
# with its version, name and fingerprint, and no other row (docs/spec/data.md#migrations). With FINGERPRINT the last row
# of the ClickHouse ledger is that of one more file, which has this fingerprint.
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
      if [ -n "${2:-}" ]; then
        more=$(printf '%s\n' "$got" | tail -n 1); got=$(printf '%s\n' "$got" | sed '$d')
        [ "${more##* }" = "$2" ] || acc_fail "the last row of the ClickHouse ledger is '${more:-none}', not that of the added migration $2"
      fi
    else
      got=$(pg "$1" "SELECT version, name, sha256 FROM schema_migrations ORDER BY version")
    fi
    if [ "$got" != "$want" ]; then
      d1=$(printf '%s\n' "$want" | grep -vxF -e "$got" | head -n 1); d2=$(printf '%s\n' "$got" | grep -vxF -e "$want" | head -n 1)
      acc_fail "the $e ledger differs from migrations/$e/ of $s: file row '${d1:-none}', ledger row '${d2:-none}'"
    fi
  done
}

# harness KIND COMMAND...: run a harness of this checkout, which must be the commit under test with no change, and
# print the path of the one report.json that it wrote (docs/spec/code.md#load-report). KIND names the folder of the
# reports, and the log $ACC_WORK/$ACC_NAME-KIND.log.
harness() {
  need jq git
  kind=$1; shift
  s=$(sha) || exit 1
  [ "$(git rev-parse HEAD)" = "$s" ] || acc_fail "this checkout is not at the commit under test $s: the harness builds what is checked out"
  [ -z "$(git status --porcelain)" ] || acc_fail "this checkout has changes: the harness would not measure $s"
  [ -x "$1" ] || acc_fail "$1 does not exist: not built, so not passed"
  base=$(git rev-parse --path-format=absolute --git-common-dir)
  case $kind in
    density) base=${BB_SCRATCH:-/work/scratch}/density ;;
    crash-drill) base=$base/crash-drill ;;
    *) base=$base/loadtest ;;
  esac
  mkdir -p "$ACC_WORK"
  log="$ACC_WORK/$ACC_NAME-$kind.log"; mark="$ACC_WORK/$ACC_NAME-$kind.start"; : > "$mark"
  "$@" > "$log" 2>&1 || { tail -n 20 "$log" >&2; acc_fail "$* failed ($log)"; }
  f=$(find "$base" -mindepth 2 -maxdepth 2 -name report.json -newer "$mark")
  [ "$(printf '%s\n' "$f" | grep -c .)" = 1 ] || acc_fail "$* wrote no report of its own in $base (found: ${f:-none})"
  [ "$(jq -r '.commit // ""' "$f")" = "$s" ] || acc_fail "$f does not name the commit $s"
  echo "$f"
}

# measure FILE ROW NAME [KEY VALUE ...]: the value of the one measure of a load report that matches; the pairs select
# by step, during, path, parts or view.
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

# check VALUE OP LIMIT TEXT: fail with TEXT unless VALUE is a number and VALUE OP LIMIT holds (OP: <= < >= > ==).
check() {
  awk -v a="$1" -v b="$3" -v op="$2" 'BEGIN { if (a !~ /^-?[0-9]+(\.[0-9]+)?([eE][-+]?[0-9]+)?$/) exit 1
    if (op == "<=") exit !(a + 0 <= b + 0); if (op == "<") exit !(a + 0 < b + 0); if (op == ">=") exit !(a + 0 >= b + 0)
    if (op == ">") exit !(a + 0 > b + 0); if (op == "==") exit !(a + 0 == b + 0); exit 1 }' \
    || acc_fail "$4: $1, want $2 $3"
}

# run_marks RUN DIR SERVICE...: after RUN_START: "<service> <container> <StartedAt>" of each service, to RUN/restarts.
# The raw StartedAt, because two starts can fall in one second; not RestartCount, which `docker restart` sets to 0.
run_marks() {
  r=$1; d=$2; shift 2
  t0=$(cat "$r/RUN_START") || acc_fail "no $r/RUN_START: write it before run_marks"
  : > "$r/restarts"
  for v in "$@"; do
    c=$(cid "$d" "$v")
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

# no_oom RUN DIR: oom_kill 0 since RUN_START for each service of RUN/restarts. First the cgroup of that container, read
# from the host, then that the same container still runs with the same start. This order matters: until Docker sees a
# kill of the main process it can still say running, but then its cgroup says oom_kill 1 or is gone.
no_oom() {
  r=$1; d=$2
  test -s "$r/restarts" || acc_fail "no $r/restarts: the start mode did not run"
  while read -r v c0 s0; do
    k=$(sed -n 's/^oom_kill \([0-9]*\)$/\1/p' "/sys/fs/cgroup/system.slice/docker-$c0.scope/memory.events" 2> /dev/null)
    [ "${k:-x}" = 0 ] || acc_fail "oom_kill of $v is ${k:-unknown: its cgroup cannot be read, so the container of RUN_START ended}"
    c=$(cd "$d" && docker compose ps -a -q "$v" | head -n 1)
    m=$(docker inspect -f '{{.Id}} {{.State.StartedAt}} {{.State.Status}}' "$c" 2> /dev/null) || m=""
    [ "$m" = "$c0 $s0 running" ] || acc_fail "$v is not the container of RUN_START with its start ('$c0 $s0 running' then, '$m' now): it restarted or stopped, so an OOM kill is not excluded"
  done < "$r/restarts"
}

# no_insert_rejected RUN DIR: since RUN_START no INSERT ended with an exception, and InsertRejected did not fire.
no_insert_rejected() {
  r=$1; d=$2; t=$(cat "$r/RUN_START")
  ch "$d" "SYSTEM FLUSH LOGS" > /dev/null || acc_fail "SYSTEM FLUSH LOGS failed"
  m=$(ch "$d" "SELECT countIf(type IN ('ExceptionBeforeStart', 'ExceptionWhileProcessing')), countIf(type = 'QueryFinish')
               FROM system.query_log WHERE query_kind = 'Insert'
                 AND event_time_microseconds >= fromUnixTimestamp64Milli(toInt64($t)) FORMAT TSV") || acc_fail "system.query_log cannot be read"
  read -r n ok <<EOF
$m
EOF
  [ "$n" = 0 ] || acc_fail "$n inserts were rejected since RUN_START (system.query_log)"
  [ "${ok:-0}" -gt 0 ] || acc_fail "system.query_log holds no finished INSERT since RUN_START: rejected inserts cannot be counted"
  a=$(pg "$d" "SELECT count(*) FROM alert_state WHERE alert = 'InsertRejected' AND (state = 'firing'
               OR since >= to_timestamp($t / 1000.0) OR resolved_at >= to_timestamp($t / 1000.0))") || acc_fail "alert_state cannot be read"
  [ "$a" = 0 ] || acc_fail "InsertRejected fired since RUN_START (alert_state)"
}

# The tables that hold the rows of the last run of a job and no record and no statistic (docs/spec/statistics.md#working-new).
# shellcheck disable=SC2034 # read by the scripts
WORKING_TABLES='^(prune_keys|day_bodies|day_pairs|day_events|day_new|day_tags|day_faults|list_versions|month_bodies|month_events|author_month_work|holder_groups|absence_pairs|rank_seeds|rank_targets|rank_follows|rank_nodes|rank_scores)$|_(slice|next|part)$'
