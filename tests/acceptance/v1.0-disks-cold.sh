#!/bin/sh
# Disk probe of docs/EXIT.md#v1.0 row 8: event by id, truly cold, on the owner's host with the target disks (2 mirrored
# SATA SSDs). Two modes:
#   sh tests/acceptance/v1.0-disks-cold.sh probe INSTALL [OUT]   on the target-disk host, INSTALL the install folder of
#        the stack whose data is on the mirror, serve on http://127.0.0.1:7070 (docs/spec/api.md): picks 1,000 random
#        ids of the record with its own SQL; before each 100 ids it stops ClickHouse, drops the page cache (sudo) and
#        starts ClickHouse again, then waits at most 120 s until serve is ready (`bigbrotr health serve` in the serve
#        container, the check of /readyz, docs/spec/deploy.md#monitoring; it reads no record data, so the cache stays
#        cold), so a dead pooled connection of serve is not timed; then an independent client (curl) asks GET /v1/events/{id} for each id with the `ops`
#        token of INSTALL/secrets/serve_tokens (lines "<name> <token> <quota>", docs/spec/api.md) and writes to
#        OUT/cold.tsv (OUT default ./disks) a first line "#commit <sha>" (the label org.opencontainers.image.revision of
#        the image that serve runs, docs/spec/code.md#artefacts), then "<id> <ms> <http status>" per id. Never run it on
#        this VM.
#   sh tests/acceptance/v1.0-disks-cold.sh                       here, after the owner copied the run into
#        /data/staging/disks: cold.tsv names its commit and holds at least 1,000 timed ids. v1.0-disks.sh judges the
#        commit and computes and judges the p95 (at most 200 ms).
# Tools: docker compose, curl, awk, sudo on the target-disk host.
set -eu
ACC_NAME=v1.0-disks-cold
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need awk

if [ "${1:-}" = probe ]; then
  install=${2:?usage: v1.0-disks-cold.sh probe INSTALL [OUT]}
  need "docker compose" curl sudo
  out=$(mkdir -p "${3:-./disks}" && cd "${3:-./disks}" && pwd)
  install=$(cd "$install" && pwd)
  token=$(awk '$1 == "ops" { print $2; exit }' "$install/secrets/serve_tokens")
  [ -n "$token" ] || acc_fail "no ops token in $install/secrets/serve_tokens"
  sc=$(cd "$install" && docker compose ps -q serve | head -n 1)
  [ -n "$sc" ] || acc_fail "serve does not run in $install"
  ep=$(docker inspect -f '{{if .Config.Entrypoint}}{{index .Config.Entrypoint 0}}{{end}}' "$sc")
  [ -n "$ep" ] || acc_fail "the serve container has no entrypoint: cannot run its health check"
  rev=$(docker inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$sc")
  echo "$rev" | grep -qxE '[0-9a-f]{40}' || acc_fail "the image of serve in $install has no label org.opencontainers.image.revision"
  ch "$install" "SELECT lower(hex(id)) FROM bigbrotr.events ORDER BY rand() LIMIT 1000 FORMAT TSV" > "$out/ids.txt"
  [ "$(grep -c . "$out/ids.txt")" -eq 1000 ] || acc_fail "the record holds fewer than 1,000 events"
  echo "#commit $rev" > "$out/cold.tsv"
  n=0
  while read -r id; do
    if [ $((n % 100)) -eq 0 ]; then
      (cd "$install" && docker compose stop clickhouse) > /dev/null 2>&1
      sync && echo 3 | sudo tee /proc/sys/vm/drop_caches > /dev/null
      (cd "$install" && docker compose up -d --wait clickhouse) > /dev/null 2>&1 || acc_fail "ClickHouse does not start again"
      w=0   # serve ready again (its /readyz check), at most 120 s
      until docker exec "$sc" "$ep" health serve > /dev/null 2>&1; do
        w=$((w + 1)); [ $w -le 120 ] || acc_fail "serve is not ready 120 s after ClickHouse started again"
        sleep 1
      done
    fi
    curl -s -o /dev/null -H "authorization: Bearer $token" -w "$id %{time_total} %{http_code}\n" \
      "http://127.0.0.1:7070/v1/events/$id" < /dev/null | awk '{ printf "%s %.1f %s\n", $1, $2 * 1000, $3 }' >> "$out/cold.tsv"
    n=$((n + 1))
  done < "$out/ids.txt"
  echo "$ACC_NAME: $n ids timed into $out/cold.tsv; copy it into /data/staging/disks on the development VM"
  exit 0
fi

f=/data/staging/disks/cold.tsv
test -s "$f" || acc_fail "no $f: run 'sh tests/acceptance/v1.0-disks-cold.sh probe <install folder>' on the target-disk host and copy cold.tsv here"
c=$(sed -n '1s/^#commit \([0-9a-f]*\)$/\1/p' "$f")
echo "$c" | grep -qxE '[0-9a-f]{40}' || acc_fail "the first line of $f is not '#commit <sha>': run the probe of this version of the script"
n=$(awk 'NF >= 3 && $1 !~ /^#/' "$f" | wc -l | tr -d ' ')
check "$n" ">=" 1000 "timed cold ids"
echo "$ACC_NAME: $n cold ids in $f, commit $c; v1.0-disks.sh judges the commit and their p95"
