#!/bin/sh
# v0.3 exit, row 3 of docs/EXIT.md#v0.3: upgrade and rollback on a data set of minutes.
#   1. this build (CI artefact `candidate`, docs/spec/code.md#artefacts) installed with `init --yes` and a file://
#      backup target, 10 minutes of collect, a backup (`backup run`);
#   2. the documented upgrade (docs/spec/deploy.md#upgrade): `upgrade --from <dir>` to this build with one added
#      `online` test migration (CI artefact `candidate-next`), config env, migrate --plan, docker compose up -d, doctor;
#   3. the documented rollback (docs/spec/deploy.md#restore): docker compose down, the kept compose.yaml.<old>, a new
#      data folder (BIGBROTR_DATA=./data-rollback), config env, the engines, `restore` of the backup tagged pre-<new>,
#      docker compose up -d, doctor.
# Pass: each step took effect: after the upgrade the first line of compose.yaml names the version of candidate-next,
# every running BigBrotr service runs its image, `bigbrotr --version` prints that version and the ClickHouse ledger
# holds tests/upgrade/probe.sql of the commit under test (by its sha256); after the rollback the first line names the
# version of candidate, every running BigBrotr service runs its image, `--version` prints it and the ledger of each
# engine equals the migration files of the commit under test again (no probe row). And `doctor` exits 0 after the
# upgrade and after the rollback, and the count of each scan view of bb of the rows
# inserted before the backup (`ins` at or before `epoch.ins` of its BACKUP.json; a view with no `ins` column counts
# every row), by the script's own SQL, equals its count at the backup, after the upgrade and after the rollback.
# collect and census stop before the backup and stay stopped (the operator's own compose.override.yaml puts them in a
# profile that is never turned on), so the insert day of the backup holds no row written after it.
# ACC_BACKUP: the backup folder, on another file system than ACC_WORK (docs/spec/deploy.md#backup).
# Tools: docker, docker compose, jq, gh, git, sha256sum.
set -eu
ACC_NAME=v0.3-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq git sha256sum
ACC_BACKUP=${ACC_BACKUP:-/var/tmp/bigbrotr-acceptance/upgrade}
nx=$(artefact candidate-next)
candidate "$nx"; next=$CANDIDATE; new=$VERSION; new_image=$IMAGE
candidate ""; old=$VERSION; old_image=$IMAGE
s=$(sha)
git cat-file -e "$s:tests/upgrade/probe.sql" 2> /dev/null || acc_fail "the commit under test has no tests/upgrade/probe.sql (docs/spec/code.md#artefacts)"
probe=$(git show "$s:tests/upgrade/probe.sql" | sha256sum | cut -c1-64)
[ "$new" != "$old" ] || acc_fail "the candidate-next build has the version of the candidate ($old)"
trap down_all EXIT

install upgrade; a=$DIR
rm -rf "$ACC_BACKUP"; mkdir -p "$ACC_BACKUP"
sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$ACC_BACKUP|" "$a/.env"
up "$a"
sleep 600
(cd "$a" && docker compose stop collect census > /dev/null 2>&1)
hold "$a" collect census
bb "$a" backup run > "$a/backup.out" || acc_fail "backup run exited $?"
bid=$(bb "$a" backup list --json | jq -r '.items | sort_by(.id) | last | .id // empty')
cut=$(jq -r 'select(.format == "bigbrotr.backup/1") | .epoch.ins // empty' "$ACC_BACKUP/backups/$bid/BACKUP.json" 2> /dev/null || true)
echo "$cut" | grep -qxE '[0-9]+' || acc_fail "no epoch.ins in BACKUP.json of the backup $bid"
counts() {  # counts DIR: "<view> <rows>" of each scan view of bb, rows with ins <= cut where the view has ins
  for v in $(ch "$1" "SELECT name FROM system.tables WHERE database = 'bb' AND engine = 'View'
                       AND position(create_table_query, '{') = 0 ORDER BY name"); do
    if [ "$(ch "$1" "SELECT count() FROM system.columns WHERE database = 'bb' AND table = '$v' AND name = 'ins'")" = 1 ]; then
      echo "$v $(ch "$1" "SELECT count() FROM bb.\`$v\` WHERE ins <= $cut")"
    else
      echo "$v $(ch "$1" "SELECT count() FROM bb.\`$v\`")"
    fi
  done
}
counts "$a" > "$a/counts.backup"
test -s "$a/counts.backup" || acc_fail "the database bb has no scan view"
grep -qv ' 0$' "$a/counts.backup" || acc_fail "every bb view is empty after 10 minutes of collect"

same() {  # same FILE: every view of counts.backup has the same count in FILE
  while read -r v n; do
    m=$(awk -v v="$v" '$1 == v { print $2 }' "$2")
    [ "$m" = "$n" ] || { echo "$ACC_NAME: $1: bb.$v has ${m:-no} rows, ${n} at the backup" >&2; return 1; }
  done < "$a/counts.backup"
}

# runs VERSION IMAGE WHEN: the installation runs that build: the first line of compose.yaml, the image of every
# running BigBrotr service, and the version that `bigbrotr --version` prints.
runs() {
  v=$(sed -n '1s/.*[Bb]ig[Bb]rotr \([0-9][0-9a-z.-]*\).*/\1/p' "$a/compose.yaml")
  [ "$v" = "$1" ] || acc_fail "$3: the first line of compose.yaml names '${v:-no version}', not $1"
  k=0
  for c in $(cd "$a" && docker compose ps -q); do
    i=$(docker inspect -f '{{.Config.Image}}' "$c")
    case $i in *clickhouse*|*postgres*|*caddy*|*prometheus*) continue ;; esac
    [ "$i" = "$2" ] || acc_fail "$3: a service runs $i, not $2"
    k=$((k + 1))
  done
  [ "$k" -gt 0 ] || acc_fail "$3: no BigBrotr service runs"
  bb "$a" --version | grep -qF "$1" || acc_fail "$3: bigbrotr --version does not print $1"
}

mkdir -p "$a/next" && cp "$next/compose.yaml" "$next/SHA256SUMS" "$a/next/"
bb "$a" upgrade --from next > "$a/upgrade.out" || acc_fail "upgrade --from exited $?"
test -s "$a/compose.yaml.$old" || acc_fail "upgrade kept no compose.yaml.$old"
bb "$a" config env > /dev/null || acc_fail "config env after the upgrade failed"
bb "$a" migrate --plan > "$a/migrate-plan.out" || acc_fail "migrate --plan failed"
{ (cd "$a" && docker compose up -d --wait > /dev/null 2>&1); } || acc_fail "docker compose up -d after the upgrade failed"
bb "$a" doctor > "$a/doctor-upgrade.out" || acc_fail "doctor after the upgrade exited $? (want 0)"
runs "$new" "$new_image" "after the upgrade"
[ "$(ch "$a" "SELECT count() FROM bigbrotr.schema_migrations WHERE sha256 = '$probe'")" = 1 ] \
  || acc_fail "after the upgrade the ClickHouse ledger has no row of tests/upgrade/probe.sql"
counts "$a" > "$a/counts.upgrade"
same "after the upgrade" "$a/counts.upgrade" || exit 1
echo "$ACC_NAME: upgrade $old -> $new: doctor 0, bb counts equal"

id=$(bb "$a" backup list --json | jq -r --arg t "pre-$new" '[.items[] | select(.tag == $t)][0].id // empty')
test -n "$id" || acc_fail "no backup tagged pre-$new"
(cd "$a" && docker compose down > /dev/null 2>&1)
mv "$a/compose.yaml.$old" "$a/compose.yaml"
sed -i 's|^BIGBROTR_DATA=.*|BIGBROTR_DATA=./data-rollback|' "$a/.env"
bb "$a" config env > /dev/null || acc_fail "config env for the rollback failed"
{ (cd "$a" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1); } || acc_fail "the engines of the rollback did not start"
bb "$a" restore "pre-$new" --confirm="$id" > "$a/restore.out" || acc_fail "restore pre-$new exited $?"
{ (cd "$a" && docker compose up -d --wait > /dev/null 2>&1); } || acc_fail "docker compose up -d after the rollback failed"
bb "$a" doctor > "$a/doctor-rollback.out" || acc_fail "doctor after the rollback exited $? (want 0)"
runs "$old" "$old_image" "after the rollback"
ledger_equal "$a"
counts "$a" > "$a/counts.rollback"
same "after the rollback" "$a/counts.rollback" || exit 1
echo "$ACC_NAME: rollback to $old from backup $id (pre-$new): doctor 0, bb counts equal"
