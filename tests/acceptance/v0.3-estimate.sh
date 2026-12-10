#!/bin/sh
# v0.3 exit, row 6 of docs/EXIT.md#v0.3: the estimate that init prints (docs/spec/config.md#init-files).
# Pass: `init --yes` prints the bytes per event of each kind group that holds over 1% of the events
# (docs/spec/data.md#kind-groups), and in total, equal to the header of the shipped config/seeds.txt. Reported: the
# bytes per event of the row 1 run (the staging record, the script's own SQL) beside them.
# What this script checks now: config/seeds.txt exists with a header; `init --yes --json` in an empty folder exits 0
# with a bigbrotr.init/1 document; the report of the staging record. The comparison itself cannot run yet: the
# specification fixes neither the line form of the bytes per kind in the header of config/seeds.txt nor a field of
# bigbrotr.init/1 that holds the bytes per kind group, so the script fails with that line until both are defined.
set -eu
ACC_NAME=v0.3-estimate
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
CH=${CH:-docker compose -p bigbrotr-staging exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr}
test -s config/seeds.txt || acc_fail "no config/seeds.txt: the seed list is not shipped yet"
grep -q '^#' config/seeds.txt || acc_fail "config/seeds.txt has no header"
candidate

dir="$ACC_WORK/estimate"
rm -rf "$dir"; mkdir -p "$dir"
cp "$CANDIDATE/compose.yaml" "$dir/compose.yaml"
docker run --rm --user "$(id -u):$(id -g)" -v "$dir:/work" -w /work "$IMAGE" init --yes --json > "$dir/init.json" 2> "$dir/init.err" \
  || acc_fail "init --yes --json exited $?"
jq -e '.format == "bigbrotr.init/1" and .ok == true' "$dir/init.json" > /dev/null || acc_fail "init --yes --json printed no bigbrotr.init/1 document"

echo "$ACC_NAME: reported, the staging record (row 1 run): events and mean content bytes per kind group, bytes per event in total"
$CH --query "SELECT multiIf(kind IN (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234), 'encrypted',
                            kind IN (30078, 1000, 334), 'application data and binary',
                            kind IN (0, 1, 3, 5, 6, 7, 9735, 10002), 'eight social kinds',
                            kind >= 20000 AND kind < 30000, 'ephemeral', 'other') AS grp,
                    count() AS events, round(100 * events / sum(events) OVER (), 2) AS share_pct, round(avg(content_len)) AS content_bytes
             FROM bigbrotr.events FINAL GROUP BY grp ORDER BY events DESC SETTINGS do_not_merge_across_partitions_select_final = 1" \
  < /dev/null || echo "$ACC_NAME: the staging record cannot be read"
$CH --query "SELECT round((SELECT sum(bytes_on_disk) FROM system.parts WHERE database = 'bigbrotr' AND active)
                          / (SELECT uniqExact(id) FROM bigbrotr.events)) AS bytes_per_event" < /dev/null \
  | sed 's/^/bytes per event in total (all ClickHouse data of the record database): /' || true

acc_fail "the specification defines no line form of the bytes per kind in the config/seeds.txt header and no field of bigbrotr.init/1 for the bytes per kind group: the comparison of row 6 cannot run"
