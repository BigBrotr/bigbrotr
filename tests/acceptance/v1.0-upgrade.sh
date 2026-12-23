#!/bin/sh
# v1.0 exit, row 11 of docs/EXIT.md#v1.0: upgrade and rollback with data kept, from the tag 0.1.0
# (docs/spec/deploy.md#upgrade, the rollback steps of docs/spec/deploy.md#restore). Two modes:
#   sh tests/acceptance/v1.0-upgrade.sh start   installs the build of the tag 0.1.0 (`release_build v0.1.0`: the
#                                               compose.yaml and SHA256SUMS of the GitHub release, checked) with
#                                               `init --yes` in $ACC_WORK/upgrade-v1.0, its own Compose project, a
#                                               file:// backup target on another file system than /work, starts it and
#                                               writes RUN_START (Unix ms) into that folder
#   sh tests/acceptance/v1.0-upgrade.sh         the check, at least 24 h (86,400 s) after RUN_START
# The check:
# 0. 24 h of collect: the sightings of this installation (src 0) first seen since RUN_START span at least 86,400 s less
#    300 s of slack, by the script's own SQL;
# 1. collect and census stop and stay stopped (a compose.override.yaml puts them in a profile that is never turned on);
#    a backup (`backup run`); the cut is `epoch.insert_day` of its BACKUP.json;
# 2. the documented upgrade to the candidate build (CI artefact `candidate` of the commit under test,
#    docs/spec/code.md#artefacts), its image pinned by digest (`@sha256:` on its image line), with `upgrade --from`
#    the files of its push run: `upgrade --from`, `config env`, `migrate --dry-run`, `docker compose up -d --wait`; then
#    the upgrade happened: maintain runs the build of the commit under test (same_build) and the migration ledger of
#    each engine equals the migrations of that commit (ledger_equal); `doctor` exit 0 and equal bb.* counts;
# 3. the documented rollback from the `pre-<version>` backup: `docker compose down`, the kept compose.yaml.<old>,
#    BIGBROTR_DATA=./data-rollback, `config env`, the engines, `restore pre-<version>`, `docker compose up -d --wait`:
#    0.1.0 runs again: the image of maintain is the BigBrotr image of the 0.1.0 compose.yaml (the same image id), and
#    the migration ledger equals the migrations of the tag 0.1.0; `doctor` exit 0 and equal bb.* counts;
# 4. the upgrade again, as in 2, on the rolled-back install: the same build and ledger checks, `doctor` exit 0 and
#    equal bb.* counts.
# Equal bb.* counts: for each scan view of the database bb, the count of the rows inserted at or before the cut
# (`insert_day` at or before `epoch.insert_day`; a view with no such column counts every row), by the script's own SQL, equals its count
# at the backup (as v0.3 row 3), except bb.relay_check_latest, bb.relay_health_day and bb.derived_state: they read
# derived tables that no backup holds and that census and maintain write again (v0.3 row 3). Limit: maintain still runs, and its day job (after 00:15 UTC) can add rows to a view
# with no `insert_day` column after the backup; then the counts differ while the row holds. Start the check so that it ends
# before 00:15 UTC, or run it again.
# Tools: docker, docker compose, gh, git, jq, sha256sum, python3.
set -eu
ACC_NAME=v1.0-upgrade
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" gh git jq sha256sum python3
PREV_TAG=v0.1.0
COLLECT_S=86400
BACKUP_DIR=/var/tmp/bigbrotr-acceptance/upgrade-v1.0
a=$ACC_WORK/upgrade-v1.0

if [ "${1:-}" = start ]; then
  rb=$(release_build "$PREV_TAG") || exit 1
  candidate "$rb"
  mkdir -p "$BACKUP_DIR" "$ACC_WORK"
  [ "$(stat -c %d "$BACKUP_DIR")" != "$(stat -c %d "$ACC_WORK")" ] \
    || acc_fail "$BACKUP_DIR is on the file system of $ACC_WORK: the backup target must be on another one"
  rm -rf "${BACKUP_DIR:?}"/*
  install upgrade-v1.0
  sed -i "s|^BIGBROTR_BACKUP_URL=.*|BIGBROTR_BACKUP_URL=file://$BACKUP_DIR|" "$a/.env"
  up "$a"
  python3 -c 'import time; print(int(time.time() * 1000))' > "$a/RUN_START"
  echo "$ACC_NAME: $PREV_TAG ($VERSION) installed in $a; RUN_START $(cat "$a/RUN_START"); run the check after 24 h"
  exit 0
fi

test -s "$a/RUN_START" || acc_fail "no $a/RUN_START: run 'sh tests/acceptance/v1.0-upgrade.sh start' first"
age=$(($(date +%s) - $(cat "$a/RUN_START") / 1000))
[ "$age" -ge "$COLLECT_S" ] || acc_fail "$PREV_TAG collected for $age s, under the 86,400 s (24 h) of the row"
rb=$(release_build "$PREV_TAG") || exit 1
candidate "$rb"; old=$VERSION; prev_image=$IMAGE
candidate ""; new=$VERSION
echo "$IMAGE" | grep -q '@sha256:[0-9a-f]\{64\}$' || acc_fail "the candidate image $IMAGE is not pinned by digest"
[ "$new" != "$old" ] || acc_fail "the candidate has the version of $PREV_TAG ($old)"
echo "$ACC_NAME: $PREV_TAG ($old) -> candidate $new, $IMAGE (commit $(sha))"
ACC_DIRS=$a
trap down_all EXIT

# 0. 24 h of collect, from the record: the time since RUN_START alone does not show that collect ran.
span=$(ch "$a" "SELECT intDiv(toUnixTimestamp64Milli(max(first_seen)) - toUnixTimestamp64Milli(min(first_seen)), 1000)
                FROM bigbrotr.sightings WHERE src = 0 AND first_seen >= fromUnixTimestamp64Milli(toInt64($(cat "$a/RUN_START")))") \
  || acc_fail "the sightings since RUN_START cannot be read"
check "$span" ">=" $((COLLECT_S - 300)) "span of the sightings (src 0) since RUN_START, s: 24 h of collect less 300 s"

# 1. collect and census held; a backup; the cut.
(cd "$a" && docker compose stop collect census > /dev/null 2>&1) || acc_fail "cannot stop collect and census"
hold "$a" collect census
bb "$a" backup run > "$a/backup.out" || acc_fail "backup run exited $?"
bid=$(bb "$a" backup list --json | jq -r '.items | sort_by(.id) | last | .id // empty')
cut=$(jq -r 'select(.format == "bigbrotr.backup/1") | .epoch.insert_day // empty' "$BACKUP_DIR/backups/$bid/BACKUP.json" 2> /dev/null || true)
echo "$cut" | grep -qxE '[0-9]{4}-[0-9]{2}-[0-9]{2}' || acc_fail "no epoch.insert_day in BACKUP.json of the backup $bid"
counts() {  # counts DIR: "<view> <rows>" of each scan view of bb, rows with insert_day <= cut where the view has it
  for v in $(ch "$1" "SELECT name FROM system.tables WHERE database = 'bb' AND engine = 'View'
                       AND position(create_table_query, '{') = 0
                       AND name NOT IN ('relay_check_latest', 'relay_health_day', 'derived_state') ORDER BY name"); do
    if [ "$(ch "$1" "SELECT count() FROM system.columns WHERE database = 'bb' AND table = '$v' AND name = 'insert_day'")" = 1 ]; then
      echo "$v $(ch "$1" "SELECT count() FROM bb.\`$v\` WHERE insert_day <= '$cut'")"
    else
      echo "$v $(ch "$1" "SELECT count() FROM bb.\`$v\`")"
    fi
  done
}
counts "$a" > "$a/counts.backup"
test -s "$a/counts.backup" || acc_fail "the database bb has no scan view"
grep -q ' [1-9][0-9]*$' "$a/counts.backup" || acc_fail "every bb view is empty after 24 h of collect"
judge() {  # judge STEP: doctor exit 0 and the counts of the backup
  bb "$a" doctor > "$a/doctor-$1.out" || acc_fail "$1: doctor exited $? (want 0)"
  counts "$a" > "$a/counts.$1"
  while read -r v n; do
    m=$(awk -v v="$v" '$1 == v { print $2 }' "$a/counts.$1")
    [ "$m" = "$n" ] || acc_fail "$1: bb.$v has ${m:-no} rows, $n at the backup"
  done < "$a/counts.backup"
  echo "$ACC_NAME: $1: doctor exit 0, bb counts equal ($(grep -c . "$a/counts.backup") views)"
}
upgrade() {  # upgrade STEP: the documented upgrade to the candidate
  rm -rf "$a/next" && mkdir -p "$a/next" && cp "$CANDIDATE/compose.yaml" "$CANDIDATE/SHA256SUMS" "$a/next/"
  bb "$a" upgrade --from next > "$a/upgrade-$1.out" || acc_fail "$1: upgrade --from exited $?"
  test -s "$a/compose.yaml.$old" || acc_fail "$1: upgrade kept no compose.yaml.$old"
  bb "$a" config env > /dev/null || acc_fail "$1: config env after the upgrade failed"
  bb "$a" migrate --dry-run > "$a/migrate-plan-$1.out" || acc_fail "$1: migrate --dry-run failed"
  (cd "$a" && docker compose up -d --wait > /dev/null 2>&1) || acc_fail "$1: docker compose up -d after the upgrade failed"
  same_build "$a" maintain
  ledger_equal "$a"
  echo "$ACC_NAME: $1: maintain runs the build of $(sha), the migration ledger equals its migrations"
}

# 2. The upgrade.
upgrade upgrade
judge upgrade

# 3. The rollback from the pre- backup (docs/spec/deploy.md#restore, "Rollback on the same host").
id=$(bb "$a" backup list --json | jq -r --arg t "pre-$new" '[.items[] | select(.tag == $t)][0].id // empty')
test -n "$id" || acc_fail "no backup tagged pre-$new: upgrade took no pre-upgrade backup"
(cd "$a" && docker compose down > /dev/null 2>&1)
mv "$a/compose.yaml.$old" "$a/compose.yaml"
sed -i 's|^BIGBROTR_DATA=.*|BIGBROTR_DATA=./data-rollback|' "$a/.env"
bb "$a" config env > /dev/null || acc_fail "config env for the rollback failed"
(cd "$a" && docker compose up -d --wait clickhouse postgres > /dev/null 2>&1) || acc_fail "the engines of the rollback did not start"
bb "$a" restore "pre-$new" --confirm="$id" > "$a/restore.out" || acc_fail "restore pre-$new exited $?"
(cd "$a" && docker compose up -d --wait > /dev/null 2>&1) || acc_fail "docker compose up -d after the rollback failed"
mc=$(cd "$a" && docker compose ps -q maintain | head -n 1)
[ -n "$mc" ] || acc_fail "rollback: maintain does not run"
want=$(docker image inspect -f '{{.Id}}' "$prev_image" 2> /dev/null) || acc_fail "rollback: the image $prev_image of $PREV_TAG is not on this host"
got=$(docker inspect -f '{{.Image}}' "$mc")
[ "$got" = "$want" ] || acc_fail "rollback: maintain runs the image $got, not $prev_image of $PREV_TAG ($want)"
(COMMIT=$PREV_TAG; ledger_equal "$a")
echo "$ACC_NAME: rollback: maintain runs the image of $PREV_TAG, the migration ledger equals the migrations of $PREV_TAG"
judge rollback

# 4. The upgrade again.
upgrade again
judge again
echo "$ACC_NAME: upgrade, rollback and upgrade again: doctor exit 0 and equal bb counts each time"
