#!/bin/sh
# v1.0 exit, row 13 of docs/EXIT.md#v1.0: independent review of the record path. Reviewer mode `record` for `chain`,
# `verification`, `dedupe`, `url-identity`, `backup`, `restore` (docs/spec/code.md#critical, #review-rule).
# Pass, per mechanism: the last comment that starts with "Record review: <mechanism>:" on the Close issues of v0.1 to
# v1.0 (the issues titled "Close vX.Y" of milestone vX.Y, read in stage order, oldest comment first, as tools/next
# reads them):
# - its first line is "Record review: <mechanism>: no must-fix";
# - it has a line "Head: <commit>" with a commit of this repository and a line "Paths: <path> ...";
# - `git diff --stat <Head>..<tag> -- <Paths>` is empty (the rule of docs/EXIT.md#early-proofs); else the review runs
#   again on the tag's code;
# - it has the form of a reviewer run in mode record (.claude/agents/reviewer.md): the first three lines are the verdict,
#   Head: and Paths:, and a "Not checked" part follows. Every agent posts as one login, so the form is the one mark of a
#   reviewer run that a script can read; that the reviewer did not build the mechanism is not visible in the comment.
# The tag is TAG (default v1.0.0); while it does not exist, HEAD is judged as the commit to tag, and the script says so.
# Tools: gh, jq, git.
set -eu
MECHANISMS="chain verification dedupe url-identity backup restore"
TAG=${TAG:-v1.0.0}
name=v1.0-review
fail() { echo "$name: $*" >&2; exit 1; }


dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
# The Close issues of v0.1 to v1.0, in stage order.
gh issue list --state all --search 'Close in:title' --limit 200 --json number,title,milestone \
  --jq '.[] | select(.milestone != null and .title == "Close " + .milestone.title) | "\(.milestone.title) \(.number)"' \
  | grep -E '^v(0\.([1-9]|10)|1\.0) ' | sort -V > "$dir/closes" || true
[ -s "$dir/closes" ] || fail "no Close issue of v0.1 to v1.0 found"
while read -r _ n; do
  gh issue view "$n" --json comments | jq -c --argjson n "$n" '.comments[] | {issue: $n, body}' >> "$dir/comments.jsonl"
done < "$dir/closes"
touch "$dir/comments.jsonl"

none=""
for m in $MECHANISMS; do
  jq -e --arg m "$m" 'select(.body | startswith("Record review: " + $m + ":"))' "$dir/comments.jsonl" > /dev/null || none="$none $m"
done
[ "$none" != " $MECHANISMS" ] || fail "no Record review comment yet on the Close issues of v0.1 to v1.0 for:$none (reviewer mode record)"
if git rev-parse -q --verify "refs/tags/$TAG^{commit}" > /dev/null; then ref=$TAG
else ref=$(git rev-parse HEAD); echo "$name: the tag $TAG does not exist yet: the reviews are judged against HEAD $ref"; fi
echo "$name: judged commit $(git rev-parse "$ref^{commit}")"
bad=0
for m in $MECHANISMS; do
  c=$(jq -cs --arg m "$m" '[.[] | select(.body | startswith("Record review: " + $m + ":"))] | last // empty' "$dir/comments.jsonl")
  if [ -z "$c" ]; then echo "$name: $m: no \"Record review: $m:\" comment on the Close issues of v0.1 to v1.0" >&2; bad=1; continue; fi
  issue=$(echo "$c" | jq -r '.issue')
  line1=$(echo "$c" | jq -r '.body | split("\n")[0] | rtrimstr("\r")')
  head=$(echo "$c" | jq -r '.body | split("\n")[1] // "" | rtrimstr("\r") | capture("^Head: *(?<h>[0-9a-f]{7,40})\\s*$").h // empty')
  paths=$(echo "$c" | jq -r '.body | split("\n")[2] // "" | rtrimstr("\r") | capture("^Paths: *(?<p>.*)$").p // empty' | tr -d '`,')
  if [ "$line1" != "Record review: $m: no must-fix" ]; then echo "$name: $m: the last review (#$issue) says \"$line1\", not no must-fix" >&2; bad=1; continue; fi
  if [ -z "$head" ] || [ -z "$paths" ]; then echo "$name: $m: the review on #$issue has no Head: line or no Paths: line as its lines 2 and 3" >&2; bad=1; continue; fi
  if ! echo "$c" | jq -e '.body | test("(?m)^\\W*Not checked")' > /dev/null; then
    echo "$name: $m: the review on #$issue has no \"Not checked\" part: not the form of a reviewer run in mode record" >&2; bad=1; continue
  fi
  git cat-file -e "$head^{commit}" 2> /dev/null || { echo "$name: $m: Head $head (#$issue) is not a commit of this repository" >&2; bad=1; continue; }
  # shellcheck disable=SC2086  # Paths is a list of paths separated by spaces
  stat=$(git diff --stat "$head" "$ref" -- $paths)
  if [ -n "$stat" ]; then echo "$name: $m: files of its Paths changed between $head and $ref; the review runs again:" >&2; echo "$stat" >&2; bad=1; continue; fi
  echo "$name: $m: accepted (#$issue, Head $head, no file of its Paths changed)"
done
[ "$bad" = 0 ] || fail "a record-path mechanism has no accepted review"
