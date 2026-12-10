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

# release_build TAG: the compose.yaml and SHA256SUMS of the release TAG (for example v0.3.0) into
# $ACC_WORK/releases/TAG (once); print that folder. The build of the tag before a stage (docs/spec/code.md#artefacts).
release_build() {
  need gh
  d="$ACC_WORK/releases/$1"
  if [ ! -e "$d/.done" ]; then
    rm -rf "$d" && mkdir -p "$d"
    gh release download "$1" -p compose.yaml -p SHA256SUMS -D "$d" > /dev/null 2>&1 || acc_fail "release $1 has no compose.yaml and SHA256SUMS"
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
  cp "$CANDIDATE/compose.yaml" "$dir/compose.yaml"
  sub=$(edge_subnet) || exit 1
  ACC_SUBNETS="$ACC_SUBNETS $sub"
  {
    echo "services:"
    echo "  clickhouse: {ports: !reset []}"
    if grep -q '^  serve:' "$dir/compose.yaml"; then
      echo "  serve: {ports: !reset [], environment: {BIGBROTR_EDGE_SUBNET: \"$sub\"}}"
    fi
    if grep -q '^  edge:' "$dir/compose.yaml"; then
      echo "networks:"
      echo "  edge: {ipam: {config: !override [{subnet: \"$sub\"}]}}"
    fi
  } > "$dir/compose.override.yaml"
  docker run --rm --user "$(id -u):$(id -g)" -v "$dir:/work" -w /work "$IMAGE" init --yes "$@" > "$dir/init.out" 2>&1 \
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

# up DIR [SERVICE...]: config check, config env, then docker compose up -d --wait (of the services named, else all).
up() {
  d=$1; shift
  (cd "$d" && ./bigbrotr config check > /dev/null && ./bigbrotr config env > /dev/null && docker compose up -d --wait "$@" > /dev/null 2>&1) \
    || acc_fail "the stack in $d did not start (config check, config env, docker compose up -d --wait $*)"
}

# down_all: stop every stack this script started; the folders stay in $ACC_WORK to read after a failure.
down_all() {
  for d in $ACC_DIRS; do (cd "$d" && docker compose down --remove-orphans > /dev/null 2>&1) || true; done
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

# snapshot DIR: the state that "nothing written" compares (docs/EXIT.md#upgrades), one line per table: every
# ClickHouse table outside the system databases with its row count and the newest modification_time of its active
# parts, then every PostgreSQL table with its exact row count and n_tup_ins + n_tup_upd + n_tup_del.
snapshot() {
  ch "$1" "SELECT 'ch', t.database, t.name, sum(p.rows), max(p.modification_time)
           FROM system.tables AS t
           LEFT JOIN (SELECT database, table, rows, modification_time FROM system.parts WHERE active) AS p
                  ON p.database = t.database AND p.table = t.name
           WHERE t.database NOT IN ('system', 'information_schema', 'INFORMATION_SCHEMA') AND NOT t.is_temporary
             AND t.engine NOT IN ('View', 'MaterializedView', 'Dictionary')
           GROUP BY t.database, t.name ORDER BY t.database, t.name FORMAT TSV" || acc_fail "the ClickHouse snapshot failed"
  pg "$1" "SELECT 'pg', schemaname, relname,
                  (xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM %I.%I', schemaname, relname),
                                                       false, true, '')))[1]::text::bigint,
                  n_tup_ins + n_tup_upd + n_tup_del
           FROM pg_stat_user_tables ORDER BY schemaname, relname" | tr ' ' '\t' || acc_fail "the PostgreSQL snapshot failed"
}

# ledger_equal DIR: the migration ledger of each engine equals the migration files of the commit under test
# (docs/spec/data.md#migrations): one row per file, version and name from the file name NNNN_name.sql, sha256 of the
# file bytes, and no other row. Fails with one line that names the first difference.
ledger_equal() {
  s=$(sha) || exit 1
  for e in clickhouse postgres; do
    want=$(git ls-tree --name-only "$s" "migrations/$e/" | while read -r f; do
      b=$(basename "$f" .sql)
      case $b in [0-9][0-9][0-9][0-9]_*) ;; *) continue ;; esac
      printf '%d %s %s\n' "$(echo "${b%%_*}" | sed 's/^0*//; s/^$/0/')" "${b#*_}" "$(git show "$s:$f" | sha256sum | cut -c1-64)"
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
# (KIND crash-drill) whose `flags` equal FLAGS and whose commit has the code of the commit under test (no change in
# crates/, migrations/ or compose.yaml between them). The reports are under the git common directory, so they outlive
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
      [ -z "$(git diff --name-only "$c" "$s" -- crates migrations compose.yaml)" ] || continue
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

# check VALUE OP LIMIT TEXT: fail with TEXT unless VALUE OP LIMIT holds (OP one of <= < >= > ==), numbers as awk reads them.
check() {
  awk -v a="$1" -v b="$3" -v op="$2" 'BEGIN { if (a == "" || a == "null") exit 1
    if (op == "<=") exit !(a + 0 <= b + 0); if (op == "<") exit !(a + 0 < b + 0); if (op == ">=") exit !(a + 0 >= b + 0)
    if (op == ">") exit !(a + 0 > b + 0); if (op == "==") exit !(a + 0 == b + 0); exit 1 }' \
    || acc_fail "$4: $1, want $2 $3"
}
