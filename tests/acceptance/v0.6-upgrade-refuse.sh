#!/bin/sh
# v0.6 exit, row 2 of docs/EXIT.md#v0.6: U2 of docs/EXIT.md#upgrades. The release of the tag before (v0.5.0), 10 min of
# collect (start value), then `migrate` of this build on that database: exit 2, nothing written, and the message names
# the rebuild with the words BIGBROTR_DATA and delete (docs/spec/deploy.md#upgrade).
# Nothing written (docs/EXIT.md#upgrades): `snapshot` of lib.sh before and after is equal: every ClickHouse table with
# its row count and the newest modification_time of its active parts, every PostgreSQL table with its exact row count
# and n_tup_ins + n_tup_upd + n_tup_del.
# Install A: `release_build v0.5.0`, `init --yes --relays seeds:20 --since none`, `docker compose up -d`, 600 s of
# collect, at least one sighting written since the start (the script's own SQL), then `docker compose down`.
# Install B: the CI artefact `candidate`, `init --yes`, with the data folder (BIGBROTR_DATA) and the engine secrets of A,
# as an operator moves an installation; only its two engines start. Each install is its own Compose project with no
# host port and its own edge subnet, so it meets nothing of this host.
# Tools: docker, docker compose, gh, git, sha256sum.
set -eu
ACC_NAME=v0.6-upgrade-refuse
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git sha256sum
PREV_TAG=v0.5.0
COLLECT_S=600
EDGE_SUBNET=172.31.253.0/28

# isolate DIR: no host port for clickhouse, serve, proxy; the edge network on its own subnet (the operator's file).
isolate() {
  {
    echo "services:"
    for s in clickhouse serve proxy; do
      grep -q "^  $s:" "$1/compose.yaml" || continue
      if [ $s = serve ]; then echo "  serve: {ports: !reset [], environment: {BIGBROTR_EDGE_SUBNET: \"$EDGE_SUBNET\"}}"
      else echo "  $s: {ports: !reset []}"; fi
    done
    if grep -q '^  edge:' "$1/compose.yaml"; then
      echo "networks:"; echo "  edge: {ipam: {config: !override [{subnet: \"$EDGE_SUBNET\"}]}}"
    fi
  } > "$1/compose.override.yaml"
}

new=$(artefact candidate)
candidate "$(release_build "$PREV_TAG")"
trap down_all EXIT
install v06-u2-old --relays seeds:20 --since none; a=$DIR
isolate "$a"
(cd "$a" && ./bigbrotr config env > config-env.log 2>&1 && docker compose up -d > up.log 2>&1) \
  || acc_fail "the stack of $PREV_TAG did not start (config env, docker compose up -d)"
start=$(($(date +%s) * 1000))
sleep "$COLLECT_S"
n=$(ch "$a" "SELECT count() FROM bigbrotr.sightings WHERE first_seen >= fromUnixTimestamp64Milli(toInt64($start))") \
  || acc_fail "cannot read bigbrotr.sightings of the $PREV_TAG install"
[ "$n" -gt 0 ] || acc_fail "the $PREV_TAG install wrote no sighting in $COLLECT_S s of collect: no database to refuse"
data=$(sed -n 's/^BIGBROTR_DATA=//p' "$a/.env" | tail -n 1)
data=$(cd "$a" && cd "$data" && pwd) || acc_fail "the data folder of the $PREV_TAG install is not found"
(cd "$a" && docker compose down > /dev/null 2>&1) || acc_fail "docker compose down of the $PREV_TAG install failed"

candidate "$new"
install v06-u2-new; b=$DIR
isolate "$b"
sed -i "s|^BIGBROTR_DATA=.*|BIGBROTR_DATA=$data|" "$b/.env"
cp -p "$a/secrets/"* "$b/secrets/"
(cd "$b" && ./bigbrotr config env > config-env.log 2>&1 && docker compose up -d --wait clickhouse postgres > up.log 2>&1) \
  || acc_fail "the engines of this build did not start on the data folder of $PREV_TAG"
snapshot "$b" > "$b/before.tsv"
code=0; (cd "$b" && docker compose run --rm migrate > migrate.log 2>&1) || code=$?
sleep 2  # PostgreSQL publishes the counters of a session when it ends
snapshot "$b" > "$b/after.tsv"
[ "$code" = 2 ] || { tail -n 20 "$b/migrate.log" >&2; acc_fail "migrate of this build on the $PREV_TAG database exited $code, want 2"; }
cmp -s "$b/before.tsv" "$b/after.tsv" || { diff "$b/before.tsv" "$b/after.tsv" | head -n 10 >&2; acc_fail "migrate wrote to the database it refused"; }
{ grep -q -F BIGBROTR_DATA "$b/migrate.log" && grep -q -w delete "$b/migrate.log"; } \
  || { tail -n 20 "$b/migrate.log" >&2; acc_fail "the message of migrate does not name the rebuild with the words BIGBROTR_DATA and delete"; }
echo "$ACC_NAME: exit 2, nothing written, the message names BIGBROTR_DATA and delete"
