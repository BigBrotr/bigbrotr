# shellcheck shell=sh
# tests/acceptance/lib.sh: the helpers of the held-out scripts that install BigBrotr from a build, sourced by them.
# It has no product code: it follows the documented operator steps (docs/spec/deploy.md#compose) and reads the
# engines with its own SQL. Each script sets ACC_NAME (its name in messages) before it sources this file.
#   CANDIDATE  the folder of the build under test: its compose.yaml and SHA256SUMS, the two files that hosted CI makes
#              for each push run and a test makes for a local build (docs/spec/cli.md#upgrade); default target/candidate
#   ACC_WORK   where the install folders go (default /work/scratch/acceptance); each run makes its folders again
# Every install folder is its own Compose project (COMPOSE_PROJECT_NAME in the user's lines of .env) and publishes no
# port (compose.override.yaml), so several installations and the staging stack run side by side on one host.
ACC_WORK=${ACC_WORK:-/work/scratch/acceptance}
CANDIDATE=${CANDIDATE:-target/candidate}
ACC_DIRS=""

acc_fail() { echo "$ACC_NAME: $*" >&2; exit 1; }

# candidate: check the build folder and its checksums; set IMAGE, the BigBrotr image that its compose.yaml pins.
candidate() {
  { test -s "$CANDIDATE/compose.yaml" && test -s "$CANDIDATE/SHA256SUMS"; } \
    || acc_fail "no $CANDIDATE/compose.yaml and SHA256SUMS: set CANDIDATE to the folder of the build under test (docs/spec/cli.md#upgrade); the product is not built yet"
  (cd "$CANDIDATE" && sha256sum -c --quiet --ignore-missing SHA256SUMS) > /dev/null || acc_fail "$CANDIDATE/compose.yaml does not match its SHA256SUMS"
  IMAGE=$(sed -n 's/^ *image: *\([^ #]*bigbrotr[^ #]*\).*/\1/p' "$CANDIDATE/compose.yaml" | grep -v -e clickhouse -e postgres | head -n 1)
  test -n "$IMAGE" || acc_fail "$CANDIDATE/compose.yaml names no BigBrotr image"
}

# install NAME [init flags]: a new install folder $ACC_WORK/NAME from the build: compose.yaml, then `init --yes` as
# the operator's uid (docs/spec/deploy.md#compose). Sets DIR to the folder. The folder of an earlier run goes first.
install() {
  dir="$ACC_WORK/$1"; shift
  if [ -d "$dir" ]; then
    (cd "$dir" && docker compose down -v --remove-orphans > /dev/null 2>&1) || true
    rm -rf "$dir"
  fi
  mkdir -p "$dir"
  cp "$CANDIDATE/compose.yaml" "$dir/compose.yaml"
  printf 'services:\n  clickhouse:\n    ports: !reset []\n' > "$dir/compose.override.yaml"
  docker run --rm --user "$(id -u):$(id -g)" -v "$dir:/work" -w /work "$IMAGE" init --yes "$@" > "$dir/init.out" 2>&1 \
    || { tail -n 20 "$dir/init.out" >&2; acc_fail "init --yes in $dir failed"; }
  echo "COMPOSE_PROJECT_NAME=acc-$(basename "$dir")" >> "$dir/.env"
  ACC_DIRS="$ACC_DIRS $dir"
  # shellcheck disable=SC2034 # DIR is read by the script that sources this file
  DIR=$dir
}

# up DIR: config check, config env, then docker compose up -d --wait, as the operator does.
up() {
  (cd "$1" && ./bigbrotr config check > /dev/null && ./bigbrotr config env > /dev/null && docker compose up -d --wait > /dev/null 2>&1) \
    || acc_fail "the stack in $1 did not start (config check, config env, docker compose up -d --wait)"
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
