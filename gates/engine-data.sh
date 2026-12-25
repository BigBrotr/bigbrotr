#!/bin/sh
# The folder of the engine data of a long measurement, sourced by the runs that write many gigabytes: gates/density/run,
# gates/multimonth/run and gates/write-path/run. Their compose.yaml bind mounts ENGINE_DATA, never a Docker volume: the
# volumes of Docker are on /data, the disk of staging.
#   data_prepare BASE GB   before anything starts: takes the lock BASE/run.lock, ends what a killed run left, and fails
#                          with one line when another run holds the lock, when the engines of the project have their data
#                          in another place, or when the disk of BASE has less than GB free (DATA_FREE_GB sets another
#                          number). BASE is a folder of ${BB_SCRATCH:-/work/scratch}. Sets ENGINE_DATA, the name of the
#                          folder of this run
#   data_make SERVICE...   makes ENGINE_DATA with one folder for each service
#   data_end               in the EXIT trap, signals ignored: stops the engines and removes ENGINE_DATA
#   sh gates/engine-data.sh self-test   on containers of the image of ClickHouse with no server
# The caller defines compose (docker compose on its own project, whose service clickhouse exists) and log TEXT.
#
# The lock is an open file, so a killed run holds none once its last command has ended. Then its engines are stopped,
# and nothing uses its folder: only so is a folder of another run removed. The files belong to the users of the engines,
# so a container removes them. It sees that one folder and nothing else of the host, and rmdir removes what is left, an
# empty folder: no command here removes a tree of the host by a path.

data_prepare() {
  # A link would put the data on another disk than the one that is measured below.
  if [ -z "$1" ] || [ "$(realpath -m "$1")" != "$1" ] || ! mkdir -p "$1"; then
    log "'$1' is no place for the data of the engines: a full path with no link in it, that you may write (BB_SCRATCH)"
    return 1
  fi
  DATA_BASE=$1
  # The name before the folder: compose.yaml asks for it in every command, also in "down".
  ENGINE_DATA=$DATA_BASE/engines-$(date -u +%Y-%m-%dT%H%M%SZ)-$$
  export ENGINE_DATA
  exec 9> "$DATA_BASE/run.lock"
  flock -n 9 || { log "another run is active, it holds $DATA_BASE/run.lock"; return 1; }
  # The lock is of this place only: a run with another BB_SCRATCH has the same project, which "down" would stop.
  data_other=$(compose ps -qa | xargs -r docker inspect -f '{{range .Mounts}}{{println .Source}}{{end}}' |
    grep /engines- | grep -vF "$DATA_BASE/engines-" | head -n 1)
  if [ -n "$data_other" ]; then
    log "the engines of a run in another place have their data in $data_other: end it, or start with its BB_SCRATCH"
    return 1
  fi
  data_stop || return 1
  for data_old in "$DATA_BASE"/engines-*; do
    if [ -e "$data_old" ] || [ -L "$data_old" ]; then
      log "a run that was killed left $data_old"
      data_remove "$data_old" || true   # it is named, and the free space decides
    fi
  done
  data_want=${DATA_FREE_GB:-$2}
  data_free=$(df --output=avail -B 1000000000 "$DATA_BASE" | tail -n 1 | tr -d ' ')
  if ! [ "${data_free:=0}" -ge "$data_want" ]; then   # 0: df failed, and said why
    log "$DATA_BASE has $data_free GB free and this run wants $data_want GB: nothing was started"; return 1
  fi
}

data_make() {
  mkdir "$ENGINE_DATA" && chmod 700 "$ENGINE_DATA" || return 1
  # Each engine has a user of its own, so its folder is open; the folder above is closed to the other users of the host.
  for data_service in "$@"; do mkdir -m 777 "$ENGINE_DATA/$data_service" || return 1; done
}

data_end() {
  # A second Ctrl-C reaches docker too, which takes it though this shell ignores it, and gives up: so one more try.
  if { data_stop || data_stop; } && [ -e "$ENGINE_DATA" ]; then data_remove "$ENGINE_DATA"; fi
}

data_stop() {
  data_out=$(compose down --volumes 2>&1) || { log "the engines do not stop, their data stays: $data_out"; return 1; }
}

data_remove() {  # DIR: a folder that data_make made in DATA_BASE, whose engines do not run
  case ${1#"$DATA_BASE"/} in
    */*) data_out="no folder of $DATA_BASE" ;;
    engines-[0-9]*Z-[0-9]*) data_out= ;;
    *) data_out="not the name of such a folder" ;;
  esac
  if [ -L "$1" ] || ! [ -d "$1" ]; then data_out="a link, or no folder"; fi
  [ -z "$data_out" ] || { log "'$1' stays as it is: $data_out"; return 1; }
  # Mounted where the image has its volume, else Docker makes one. The cores of the runs, never those of staging.
  if data_out=$({ docker run --rm --network none --cpuset-cpus "${DATA_CPUS:-16-23}" --user 0 --entrypoint find \
      --mount "type=bind,source=$1,target=/var/lib/clickhouse" "$(compose config --images clickhouse)" \
      /var/lib/clickhouse -ignore_readdir_race -mindepth 1 -delete && rmdir "$1"; } 2>&1); then
    log "removed $1"
  else
    log "$1 is not removed: $data_out"; return 1
  fi
}

# Each case is a run of its own, a subshell that makes the folder and starts one container that writes, as another user,
# into a folder that only it can enter. The source of truth: what is on the disk and what docker ps names.
self_test() {
  project=bb-engine-data-$(date +%s)-$(od -An -N4 -tu4 /dev/urandom | tr -d ' ')
  scratch=${BB_SCRATCH:-/work/scratch}; [ -d "$scratch" ] || scratch=${TMPDIR:-/tmp}   # a hosted runner
  base=$(realpath -e "$(mktemp -d "$scratch/engine-data-self-test.XXXXXX")")
  DATA_CPUS=0   # a core that each host has
  log() { echo "$*" >> "$base/log"; }
  compose() {  # the file cut makes one "down" fail
    if [ "$1" = down ] && [ -e "$base/cut" ]; then rm "$base/cut"; return 1; fi
    docker compose -p "$project" -f - "$@" <<'EOF_COMPOSE'
services:
  clickhouse:
    image: clickhouse/clickhouse-server:26.8
    user: "999"
    init: true
    network_mode: none
    entrypoint: [sh, -c, "cd /var/lib/clickhouse && mkdir -m 700 own && ln -s / own/link && : > own/file && exec sleep infinity"]
    healthcheck: {test: [CMD, test, -e, /var/lib/clickhouse/own/file], interval: 1s, retries: 60}
    volumes: [{type: bind, source: "${ENGINE_DATA:?}/clickhouse", target: /var/lib/clickhouse, bind: {create_host_path: false}}]
EOF_COMPOSE
  }
  fail() { echo "engine-data self-test: $1" >&2; cat "$base/log" >&2; exit 1; }
  said() { grep -q "$1" "$base/log" || fail "no line says: $1"; : > "$base/log"; }
  engines() { docker ps -q --filter "label=com.docker.compose.project=$project" | wc -l; }
  folders() { find "$base/runs" -maxdepth 1 -name 'engines-*' -type d | wc -l; }
  start() { data_prepare "$base/runs" 1 && data_make clickhouse && compose up -d --wait > /dev/null 2>&1; }
  clean() {  # also what a red case left: its engine, its folder, then the files of this test by name
    DATA_BASE=$base/runs ENGINE_DATA=none
    export ENGINE_DATA
    data_stop
    for left in "$DATA_BASE"/engines-*Z-*; do [ ! -d "$left" ] || data_remove "$left" || true; done
    rm -f "$DATA_BASE/run.lock" "$DATA_BASE/engines-2026-01-01T000000Z-1" "$base/other/run.lock" "$base/kept/file"
    rm -f "$base/log" "$base/link" "$base/cut"
    rmdir "$DATA_BASE/engines-other" "$DATA_BASE" "$base/other" "$base/kept" "$base" 2> /dev/null
  }
  trap 'set +e; clean' EXIT
  trap 'exit 143' TERM INT HUP
  mkdir "$base/runs" "$base/kept"; : > "$base/kept/file"

  # 1. Too little free space, a df that fails, an empty path, a path with a link: no folder and no engine.
  (DATA_FREE_GB=999999999; start) && fail "a run started with too little free space"
  said "GB free and this run wants 999999999 GB: nothing was started"
  (df() { return 1; }; start) && fail "a run started with an unknown free space"
  said "has 0 GB free and this run wants 1 GB: nothing was started"
  (data_prepare "" 1) && fail "a run took an empty path"
  said "is no place for the data"
  ln -s "$base/kept" "$base/link"
  (data_prepare "$base/link/runs" 1) && fail "a run took a path with a link in it"
  said "is no place for the data"
  [ ! -e "$base/kept/runs" ] || fail "a refused run made a folder behind the link"
  [ "$(folders) $(engines)" = "0 0" ] || fail "a refused run left a folder or an engine"

  # 2. A run beside another one, in its place or in another one, is refused and harms nothing. TERM ends the first one and
  # removes its folder, also when docker gives up the first "down", as at a second Ctrl-C.
  rc=0
  (trap 'trap "" TERM; data_end' EXIT; trap 'exit 143' TERM
   start || exit 1
   (data_prepare "$base/runs" 1) && exit 2
   (data_prepare "$base/other" 1) && exit 4
   [ "$(folders) $(engines)" = "1 1" ] || exit 3
   : > "$base/cut"
   sh -c 'kill -TERM $PPID'; :) || rc=$?   # with a command after it, else the shell runs sh in its own place
  [ "$rc" = 143 ] || fail "the run ended with $rc, not by TERM"
  grep -q "the engines of a run in another place have their data in $base/runs/" "$base/log" || fail "no line on another place"
  said "another run is active"
  [ "$(folders) $(engines)" = "0 0" ] || fail "TERM left a folder or an engine"

  # 3. KILL leaves the folder and the engine; the next run names and removes them, and nothing that only looks like it.
  (start && sh -c 'kill -KILL $PPID'; :) 2> /dev/null && fail "the run was not killed"
  [ "$(folders) $(engines)" = "1 1" ] || fail "the killed run had no folder or no engine"
  ln -s "$base/kept" "$base/runs/engines-2026-01-01T000000Z-1"; mkdir "$base/runs/engines-other"
  (data_prepare "$base/runs" 1) || fail "no run after a killed one"
  grep -q "engines-2026-01-01T000000Z-1' stays as it is: a link" "$base/log" || fail "a link was taken for a folder"
  grep -q "engines-other' stays as it is: not the name" "$base/log" || fail "another folder was taken for one of a run"
  said "removed $base/runs/engines-"
  [ "$(folders) $(engines)" = "1 0" ] || fail "the next run left the folder or the engine of the killed one"
  [ -e "$base/kept/file" ] || fail "a file behind a link is gone"
  echo "self-test ok: too little space, an unknown one, an empty path, a link, a run beside another one, TERM with a"
  echo "  \"down\" that fails once, KILL and the run after it"
}

case ${0##*/}:${1:-} in
  engine-data.sh:self-test) set -eu; self_test ;;
  engine-data.sh:*) sed -n '2,14p' "$0" >&2; exit 2 ;;
esac
