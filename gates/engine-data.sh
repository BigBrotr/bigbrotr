#!/bin/sh
# The folder of the engine data of a long measurement, sourced by the runs that write many gigabytes: gates/density/run,
# gates/multimonth/run and gates/write-path/run. Their compose.yaml bind mounts ENGINE_DATA, never a Docker volume: the
# volumes of Docker are on /data, the disk of staging.
#   data_prepare BASE GB   before anything starts: takes the lock BASE/run.lock, ends what a killed run left, and fails
#                          with one line when another run holds the lock or the disk of BASE has less than GB free
#                          (DATA_FREE_GB sets another number). Sets ENGINE_DATA, the name of the folder of this run
#   data_make SERVICE...   makes ENGINE_DATA with one folder for each service
#   data_end               in the EXIT trap: stops the engines and removes ENGINE_DATA
#   sh gates/engine-data.sh self-test   on containers of the image postgres:18 with no server
# The caller defines compose (docker compose on its own project, whose service clickhouse exists) and log TEXT.
#
# The lock is an open file, so a run that was killed holds none. Then its engines are stopped, and nothing uses its
# folder: only so is a folder of another run removed. The files belong to the users of the engines, so a container
# removes them. It sees that one folder and nothing else of the host, and rmdir removes what is left, an empty folder:
# no command here removes a tree of the host by a path.
# shellcheck shell=dash

data_prepare() {
  # A link would put the data on another disk than the one that is measured below.
  if [ -z "$1" ] || ! mkdir -p "$1" || [ "$(realpath -e "$1")" != "$1" ]; then
    log "'$1' is no place for the data of the engines: a full path with no link in it"; return 1
  fi
  DATA_BASE=$1
  # The name before the folder: compose.yaml asks for it in every command, also in "down".
  ENGINE_DATA=$DATA_BASE/engines-$(date -u +%Y-%m-%dT%H%M%SZ)-$$
  export ENGINE_DATA
  exec 9> "$DATA_BASE/run.lock"
  flock -n 9 || { log "another run is active, it holds $DATA_BASE/run.lock"; return 1; }
  data_stop || return 1
  for data_old in "$DATA_BASE"/engines-*; do
    if [ -e "$data_old" ] || [ -L "$data_old" ]; then
      log "a run that was killed left $data_old"
      data_remove "$data_old" || true   # it is named, and the free space decides
    fi
  done
  data_want=${DATA_FREE_GB:-$2}
  data_free=$(($(df --output=avail -B 1 "$DATA_BASE" | tail -n 1) / 1000000000))
  if ! [ "$data_free" -ge "$data_want" ]; then
    log "$DATA_BASE has $data_free GB free and this run wants $data_want GB: nothing was started"; return 1
  fi
}

data_make() {
  mkdir "$ENGINE_DATA" && chmod 700 "$ENGINE_DATA" || return 1
  # Each engine has a user of its own, so its folder is open; the folder above is closed to the other users of the host.
  for data_service in "$@"; do mkdir -m 777 "$ENGINE_DATA/$data_service" || return 1; done
}

data_end() {
  trap '' TERM INT HUP   # a second signal does not stop the removal
  if data_stop && [ -e "$ENGINE_DATA" ]; then data_remove "$ENGINE_DATA"; fi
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
  if data_out=$({ docker run --rm --network none --cpuset-cpus 16-23 --user 0 --entrypoint find \
      --mount "type=bind,source=$1,target=/var/lib/clickhouse" "$(compose config --images clickhouse)" \
      /var/lib/clickhouse -ignore_readdir_race -mindepth 1 -delete && rmdir "$1"; } 2>&1); then
    log "removed $1"
  else
    log "$1 is not removed: $data_out"; return 1
  fi
}
