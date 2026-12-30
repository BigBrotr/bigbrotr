#!/bin/sh
# v0.3 exit, row 3 of docs/EXIT.md#v0.3: upgrade and rollback on a data set of minutes.
#   1. this build (CI artefact `candidate`, docs/spec/code.md#artefacts) installed with `init --yes` and a file://
#      backup target, 10 minutes of collect, a backup (`backup run`);
#   2. the documented upgrade (docs/spec/deploy.md#upgrade): `upgrade --from <dir>` to this build with one added
#      `online` test migration (CI artefact `candidate-next`), config env, migrate --dry-run (it lists that one ClickHouse
#      migration as pending and `online`, docs/spec/cli.md#migrate), docker compose up -d, doctor;
#   3. the documented rollback (docs/spec/deploy.md#restore): docker compose down, the kept compose.yaml.<old>, a new
#      data folder (BIGBROTR_DATA=./data-rollback), config env, the engines, `restore` of the backup tagged pre-<new>,
#      docker compose up -d, doctor. For a candidate build the tag drops the suffix (docs/spec/cli.md#upgrade):
#      `0.4.0-next` takes the backup `pre-0.4.0`.
# Pass: each step took effect: after the upgrade the first line of compose.yaml names the version of candidate-next,
# every running BigBrotr service runs its image, `bigbrotr --version` prints that version and the ClickHouse ledger
# holds tests/upgrade/probe.sql of the commit under test (by its sha256); after the rollback the first line names the
# version of candidate, every running BigBrotr service runs its image, `--version` prints it and the ledger of each
# engine equals the migration files of the commit under test again (no probe row). And `doctor` exits 0 after the
# upgrade and after the rollback, and the count of every row of each scan view of bb (lib.sh bb_counts), by the
# script's own SQL, equals its count at the backup, after the upgrade and after the rollback, except
# bb.relay_check_latest, bb.relay_health_day and bb.derived_state: they read derived tables that no backup holds and
# that census and maintain write again (the row; docs/spec/deploy.md#backup). No `ins` cut: collect
# and census stop before the backup and stay stopped (the operator's own compose.override.yaml puts them in a profile
# that is never turned on), so the record does not change (the row's words: `ins` is a day and cannot cut inside it).
# ACC_BACKUP: the backup folder, on another file system than ACC_WORK (docs/spec/deploy.md#backup).
# Tools: docker, docker compose, jq, gh, git, python3, sha256sum.
set -eu
ACC_NAME=v0.3-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" jq git python3 sha256sum
ACC_BACKUP=${ACC_BACKUP:-/var/tmp/bigbrotr-acceptance/upgrade}
nx=$(artefact candidate-next)
candidate "$nx"; next=$CANDIDATE; new=$VERSION; new_image=$IMAGE
candidate ""; old=$VERSION; prev_image=$IMAGE
s=$(sha)
git cat-file -e "$s:tests/upgrade/probe.sql" 2> /dev/null || acc_fail "the commit under test has no tests/upgrade/probe.sql (docs/spec/code.md#artefacts)"
probe=$(git show "$s:tests/upgrade/probe.sql" | fingerprint)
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
counts() {  # counts DIR: bb_counts without the views over derived tables that no backup holds (the row)
  bb_counts "$1" | grep -Ev '^(relay_check_latest|relay_health_day|derived_state) '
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
bb "$a" migrate --dry-run > "$a/migrate-plan.out" || acc_fail "migrate --dry-run failed"
# The pending migrations of the plan (docs/spec/cli.md#migrate: one line per migration, engine, name, what, type): one,
# the ClickHouse probe of candidate-next, of type online.
grep -E '^ +(ch|pg) +[0-9]+_[A-Za-z0-9_]+ ' "$a/migrate-plan.out" > "$a/migrate-plan.pending" || true
{ [ "$(grep -c . "$a/migrate-plan.pending")" = 1 ] && grep -qE '^ +ch .* online( |$)' "$a/migrate-plan.pending"; } \
  || { cat "$a/migrate-plan.out" >&2; acc_fail "migrate --dry-run does not list one pending migration, the ClickHouse probe of type online"; }
{ (cd "$a" && docker compose up -d --wait > /dev/null 2>&1); } || acc_fail "docker compose up -d after the upgrade failed"
bb "$a" doctor > "$a/doctor-upgrade.out" || acc_fail "doctor after the upgrade exited $? (want 0)"
runs "$new" "$new_image" "after the upgrade"
[ "$(ch "$a" "SELECT count() FROM bigbrotr.schema_migrations WHERE sha256 = '$probe'")" = 1 ] \
  || acc_fail "after the upgrade the ClickHouse ledger has no row of tests/upgrade/probe.sql"
counts "$a" > "$a/counts.upgrade"
same "after the upgrade" "$a/counts.upgrade" || exit 1
echo "$ACC_NAME: upgrade $old -> $new: doctor 0, bb counts equal"

pre=pre-${new%-next}
id=$(bb "$a" backup list --json | jq -r --arg t "$pre" '[.items[] | select(.tag == $t)][0].id // empty')
test -n "$id" || acc_fail "no backup tagged $pre"
(cd "$a" && docker compose down > /dev/null 2>&1)
mv "$a/compose.yaml.$old" "$a/compose.yaml"
sed -i 's|^BIGBROTR_DATA=.*|BIGBROTR_DATA=./data-rollback|' "$a/.env"
bb "$a" config env > /dev/null || acc_fail "config env for the rollback failed"
{ (cd "$a" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1); } || acc_fail "the engines of the rollback did not start"
# Outside a terminal the confirmation is the id of the backup, also when restore names it by its tag (docs/spec/cli.md#backup).
bb "$a" restore "$pre" --confirm="$id" > "$a/restore.out" || acc_fail "restore $pre exited $?"
{ (cd "$a" && docker compose up -d --wait > /dev/null 2>&1); } || acc_fail "docker compose up -d after the rollback failed"
bb "$a" doctor > "$a/doctor-rollback.out" || acc_fail "doctor after the rollback exited $? (want 0)"
runs "$old" "$prev_image" "after the rollback"
ledger_equal "$a"
counts "$a" > "$a/counts.rollback"
same "after the rollback" "$a/counts.rollback" || exit 1
echo "$ACC_NAME: rollback to $old from backup $id ($pre): doctor 0, bb counts equal"
