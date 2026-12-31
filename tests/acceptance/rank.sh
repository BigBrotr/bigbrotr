#!/bin/sh
# Is the rank of a real graph right and in time, and how much does NIP-85 sign in a day?
#   sh tests/acceptance/rank.sh corpus           the rank job on the graph of the test corpus, 6,728,225 nodes and
#                                                50,676,898 edges, with the 10 seeds of data/rank-seeds.tsv: it ends
#                                                in 2 min; the estimate from the source of that file gives at least 97%
#                                                of the exact top 1,000, and the scaled rank of each of those keys is
#                                                within 2 of the exact one (docs/spec/statistics.md#rank)
#   sh tests/acceptance/rank.sh change [FOLDER]  on a stack with [rank] seeds and [rank.publish], in tmux, about 4
#                                                days and at most 6: the assertions, the deletions and their bytes of 3 runs in a row
#                                                (docs/spec/nip85.md#signing); reported, no pass value
# Tools: docker compose, git, jq, awk.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need git jq awk

corpus() {
  F=$(harness rank gates/corpus/rank) || exit 1
  while read -r name op limit; do
    v=$(measure "$F" rank "$name") || exit 1
    check "$v" "$op" "$limit" "rank on the corpus graph: $name"
  done <<'END'
nodes == 6728225
edges == 50676898
run_s <= 120
one_key_overlap >= 0.97
one_key_scaled_rank_diff <= 2
END
  echo "$ACC_NAME: the rank of the corpus graph passes ($F)"
}

# The converged runs: "run as_of key floor first previous". `first`: the converged run before it, over all views, has
# another service key, so this run signs its whole set of keys again. `previous`: the as_of of the run before it in its view.
runs() {
  ch "$DIR" "SELECT run, as_of, key, floor, before != key, previous
    FROM (SELECT run, as_of, lower(hex(service_key)) AS key, floor,
                 lagInFrame(lower(hex(service_key)), 1, '') OVER (ORDER BY run ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS before,
                 lagInFrame(toInt32(as_of), 1, -1) OVER (PARTITION BY service_key ORDER BY run ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS previous
          FROM bigbrotr.rank_runs FINAL WHERE converged = 1) ORDER BY run FORMAT TSV" || acc_fail "bigbrotr.rank_runs cannot be read"
}

# own_events keeps one event for each key and address, so a run is counted when it ends, before the next one replaces
# its events. It has ended when the kind 0 of its key names its cut. A run at the cut of the run before it signs nothing
# new and has no such mark: it stays in the row and is not counted. A run that the next one overtook, or a new view,
# starts the row again.
change() {
  need "docker compose"
  staging "${1:-}"; same_build "$DIR" collect maintain
  old=$(runs) || exit 1; last=$(echo "$old" | awk 'END { print $1 + 0 }'); n=0; view=""
  stop=$(($(date +%s) + 6 * 86400))
  pause() { [ "$(date +%s)" -lt "$stop" ] || acc_fail "no 3 runs in a row in 6 days"; sleep 60; }
  while [ "$n" -lt 3 ]; do
    next=$(runs | awk -v l="$last" '$1 > l' | head -n 1)
    [ -n "$next" ] || { pause; continue; }
    read -r last as_of key floor first previous <<EOF
$next
EOF
    [ "$(echo "$key" | tr -d 0)" ] || acc_fail "run $last has no service key: [rank.publish] is off in $DIR"
    if [ "$first" = 1 ]; then n=0; echo "run $last is the first of its view: not counted"; continue; fi
    [ "$key" = "$view" ] || { n=0; view=$key; }
    if [ "$as_of" = "$previous" ]; then echo "run $last has the cut of the run before it: not counted"; continue; fi
    t=$(((as_of + 1) * 86400)); cut=$(date -u -d "@$t" +%FT%TZ)
    while :; do   # one statement is one snapshot
      line=$(pg "$DIR" "SELECT coalesce(bool_or(position('$cut' IN convert_from(event, 'UTF8')::jsonb ->> 'content') > 0) FILTER (WHERE kind = 0), false),
          count(*) FILTER (WHERE kind = 30382 AND created_at = $t), coalesce(sum(octet_length(event)) FILTER (WHERE kind = 30382 AND created_at = $t), 0),
          count(*) FILTER (WHERE kind = 5 AND created_at = $t), coalesce(sum(octet_length(event)) FILTER (WHERE kind = 5 AND created_at = $t), 0),
          count(*) FILTER (WHERE kind = 30382) FROM own_events WHERE pubkey = decode('$key', 'hex')") || acc_fail "own_events cannot be read"
      case $line in t\ *) break ;; esac
      if [ -n "$(runs | awk -v k="$key" -v r="$last" -v c="$as_of" '$3 == k && $1 > r && $2 > c')" ]; then line=""; break; fi
      pause
    done
    if [ -z "$line" ]; then n=0; echo "run $last was overtaken before it ended: the row starts again"; continue; fi
    n=$((n + 1))
    echo "$line" | awk -v r="$last" -v c="$cut" -v f="$floor" '{
      printf "run %s, cut %s, floor %s: %d assertions (%d bytes) and %d deletions (%d bytes) signed, %d assertions stored\n", r, c, f, $2, $3, $4, $5, $6 }'
  done
  same_build "$DIR" collect maintain
  echo "$ACC_NAME: 3 runs in a row of the view of $view, by $(sha) (reported)"
}

case ${1:-} in
  corpus) corpus ;;
  change) change "${2:-}" ;;
  *) acc_fail "usage: rank.sh corpus | change [FOLDER]" ;;
esac
