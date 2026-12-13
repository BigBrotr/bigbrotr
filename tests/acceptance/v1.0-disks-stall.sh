#!/bin/sh
# Disk probe of docs/EXIT.md#v1.0 row 8: the disk stall test of the engine probe (docs/spec/flow.md#epoch, "Disk
# stall"), on the owner's host with the target disks (2 mirrored SATA SSDs). Two modes:
#   sh tests/acceptance/v1.0-disks-stall.sh probe DIR [OUT]   on the target-disk host, DIR a folder on the mirror: one
#        fio run with two jobs at once, a buffered 34 GB sequential write (bulk) and a 4 KiB write with an fsync after
#        each write (fsync4k) for 900 s; writes the fio JSON to OUT/stall.json (OUT default ./disks) with the field
#        `commit`, the commit under test (COMMIT, default origin/dev, as lib.sh), and removes the fio files from DIR.
#        The longest fsync of fsync4k is the stall. Never run it on this VM.
#   sh tests/acceptance/v1.0-disks-stall.sh                   here, after the owner copied the run into
#        /work/staging/disks: stall.json is the fio JSON of the job fsync4k with a commit; prints the longest fsync
#        and the commit. The stall is reported, it has no pass value; v1.0-disks.sh judges the row and the commit.
# Tools: jq, git; fio on the target-disk host.
set -eu
ACC_NAME=v1.0-disks-stall
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need jq git

if [ "${1:-}" = probe ]; then
  dir=${2:?usage: v1.0-disks-stall.sh probe DIR [OUT]}
  out=${3:-./disks}
  need fio
  [ -d "$dir" ] || acc_fail "no folder $dir"
  mkdir -p "$out"
  s=$(sha) || exit 1
  fio --output-format=json --output="$out/stall.fio.json" --directory="$dir" --ioengine=psync \
    --name=bulk --rw=write --bs=1M --size=34G --end_fsync=1 \
    --name=fsync4k --rw=write --bs=4k --size=1G --fsync=1 --time_based --runtime=900 \
    || acc_fail "fio failed"
  rm -f "$dir"/bulk.0.0 "$dir"/fsync4k.0.0
  jq --arg c "$s" '. + {commit: $c}' "$out/stall.fio.json" > "$out/stall.json" || acc_fail "the fio output is not JSON"
  rm -f "$out/stall.fio.json"
  jq -r '.jobs[] | select(.jobname == "fsync4k") | "fsync4k: \(.sync.lat_ns.N) fsyncs, longest \(.sync.lat_ns.max / 1e9) s"' "$out/stall.json"
  echo "$ACC_NAME: copy $out/stall.json into /work/staging/disks on the development VM"
  exit 0
fi

f=/work/staging/disks/stall.json
test -s "$f" || acc_fail "no $f: run 'sh tests/acceptance/v1.0-disks-stall.sh probe <dir on the mirror>' on the target-disk host and copy stall.json here"
s=$(jq -e -r '[.jobs[] | select(.jobname == "fsync4k") | .sync.lat_ns.max] | if length == 1 then .[0] / 1e9 else error("no job fsync4k") end' "$f") \
  || acc_fail "$f is not the fio JSON of the job fsync4k"
c=$(jq -r '.commit // ""' "$f")
echo "$c" | grep -qxE '[0-9a-f]{40}' || acc_fail "$f records no commit: run the probe of this version of the script"
echo "$ACC_NAME: the longest 4 KiB fsync while the buffered write ran: $s s (reported, no pass value), commit $c"
