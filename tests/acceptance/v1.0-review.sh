#!/bin/sh
# v1.0 exit, row 13 of docs/EXIT.md#v1.0: independent review of the record path. Reviewer mode `record` for `chain`,
# `verification`, `dedupe`, `url-identity`, `backup`, `restore` (docs/spec/code.md#critical, #review-rule).
# The stage of each mechanism is read from the table at docs/spec/code.md#review-rule (rows "| `<mechanism>` | vX.Y |
# <lane> |"). Pass, per mechanism, as docs/spec/code.md#review-rule says the exit script checks:
# - the newest comment (by its creation time) that starts with "Record review: <mechanism>:" on the Close issues
#   (title "Close vX.Y", milestone vX.Y) from the stage of the table up to v1.0;
# - its first line is "Record review: <mechanism>: no must-fix";
# - its line "Head: <commit>" names a commit of this repository, and it has a line "Paths: <path> ...";
# - each path of its Paths: exists at its Head:;
# - `git diff --stat <Head>..<tag> -- <Paths>` is empty (the rule of docs/EXIT.md#early-proofs); else the review runs
#   again on the tag's code.
# The tag is v1.0.0; while it does not exist, the commit under test (COMMIT, default origin/dev) is judged in its place,
# and the script says so.
# Tools: gh, jq, git.
set -eu
ACC_NAME=v1.0-review
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need gh jq git
MECHANISMS="chain verification dedupe url-identity backup restore"
TAG=v1.0.0
spec=docs/spec/code.md

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
# The table of the review rule: from its anchor to the first line after the table.
# shellcheck disable=SC2016  # the backquotes are text of the table
awk '/<a id="review-rule"><\/a>/ { on = 1; next } on && /^\|/ { t = 1; print; next } on && t { exit }' "$spec" \
  | sed -n 's/^| *`\([a-z0-9-]*\)` *| *\(v[0-9][0-9.]*\) *| *\([a-z0-9-]*\) *|$/\1 \2 \3/p' > "$dir/table"
[ -s "$dir/table" ] || acc_fail "no table of mechanisms at $spec#review-rule"

# The Close issues of v0.1 to v1.0, with their stage.
gh issue list --state all --search 'Close in:title' --limit 300 --json number,title,milestone \
  --jq '.[] | select(.milestone != null and .title == "Close " + .milestone.title) | "\(.milestone.title) \(.number)"' \
  > "$dir/closes" || acc_fail "cannot list the Close issues"
while read -r stage n; do
  # gh to a file first: in a pipe its exit code is lost, and a failed read would look like "no comment"
  gh issue view "$n" --json comments > "$dir/issue.json" < /dev/null || acc_fail "cannot read the comments of #$n"
  jq -c --argjson n "$n" --arg s "$stage" '.comments[] | {issue: $n, stage: $s, at: .createdAt, body}' "$dir/issue.json" \
    >> "$dir/comments.jsonl" || acc_fail "cannot read the comments of #$n"
done < "$dir/closes"
touch "$dir/comments.jsonl"

if git rev-parse -q --verify "refs/tags/$TAG^{commit}" > /dev/null; then ref=$(git rev-parse "$TAG^{commit}")
else ref=$(sha) || exit 1; echo "$ACC_NAME: the tag $TAG does not exist yet: the reviews are judged against the commit under test"; fi
echo "$ACC_NAME: judged commit $ref"
# stages_from S: the stages from S up to v1.0, one per line.
stages_from() { printf '%s\n' v0.1 v0.2 v0.3 v0.4 v0.5 v0.6 v0.7 v0.8 v0.9 v0.10 v1.0 | sed -n "/^$1\$/,\$p"; }
bad=0
for m in $MECHANISMS; do
  st=$(awk -v m="$m" '$1 == m { print $2 }' "$dir/table")
  if [ -z "$st" ]; then echo "$ACC_NAME: $m: no row in the table at $spec#review-rule" >&2; bad=1; continue; fi
  c=$(jq -cs --arg m "$m" --argjson ok "$(stages_from "$st" | jq -R . | jq -s .)" \
    '[.[] | select((.stage as $s | $ok | index($s)) != null and (.body | startswith("Record review: " + $m + ":")))]
     | sort_by(.at) | last // empty' "$dir/comments.jsonl")
  if [ -z "$c" ]; then
    echo "$ACC_NAME: $m: no \"Record review: $m:\" comment on the Close issues from $st to v1.0" >&2; bad=1; continue
  fi
  issue=$(echo "$c" | jq -r '.issue')
  line1=$(echo "$c" | jq -r '.body | split("\n")[0] | rtrimstr("\r")')
  head=$(echo "$c" | jq -r '[.body | split("\n")[] | rtrimstr("\r") | capture("^Head: *`?(?<h>[0-9a-f]{7,40})`? *$").h] | first // empty')
  paths=$(echo "$c" | jq -r '[.body | split("\n")[] | rtrimstr("\r") | capture("^Paths: *(?<p>.*)$").p] | first // empty' | tr -d '`,')
  if [ "$line1" != "Record review: $m: no must-fix" ]; then
    echo "$ACC_NAME: $m: the newest review (#$issue) says \"$line1\", not no must-fix" >&2; bad=1; continue
  fi
  if [ -z "$head" ] || [ -z "$paths" ]; then
    echo "$ACC_NAME: $m: the review on #$issue has no Head: line or no Paths: line" >&2; bad=1; continue
  fi
  git cat-file -e "$head^{commit}" 2> /dev/null || { echo "$ACC_NAME: $m: Head $head (#$issue) is not a commit of this repository" >&2; bad=1; continue; }
  missing=""
  for p in $paths; do git cat-file -e "$head:$p" 2> /dev/null || missing="$missing $p"; done
  if [ -n "$missing" ]; then echo "$ACC_NAME: $m: paths of the review on #$issue do not exist at $head:$missing" >&2; bad=1; continue; fi
  # shellcheck disable=SC2086  # Paths is a list of paths separated by spaces
  stat=$(git diff --stat "$head" "$ref" -- $paths)
  if [ -n "$stat" ]; then
    echo "$ACC_NAME: $m: files of its Paths changed between $head and $ref; the review runs again:" >&2; echo "$stat" >&2; bad=1; continue
  fi
  echo "$ACC_NAME: $m: accepted (#$issue, stage of the table $st, Head $head, no file of its Paths changed)"
done
[ "$bad" = 0 ] || acc_fail "a record-path mechanism has no accepted review"
