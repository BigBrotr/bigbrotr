#!/bin/sh
# v0.7 exit, row 4 of docs/EXIT.md#v0.7: independent review of the critical mechanisms outside the record path
# (docs/spec/code.md#critical, docs/spec/code.md#review-rule), accepted by the rule of docs/EXIT.md#early-proofs.
# The script reads, with gh, every comment of the Close issues of v0.1 to v0.7 (the issue titled "Close vX.Y" in the
# milestone vX.Y). For each of the 13 mechanisms walk, nip77, permits, alias, views, day-job, delete, parsers,
# dial-guard, access, escaping, keys, release it takes the newest comment whose first line is
# "Record review: <mechanism>: ..." and checks:
# - the first line is "Record review: <mechanism>: no must-fix";
# - the comment has a line "Head: <commit>" that names a commit of this repository, and a line "Paths: <path> ..." whose
#   paths exist at that commit;
# - `git diff --stat <Head>..<tag> -- <Paths>` is empty: no file of its Paths changed between its Head and the tag.
# The tag is TAG (default v0.7.0); before the tag exists the script checks against HEAD, the commit to tag.
# A mechanism with no comment, a must-fix, or a changed path fails the row: its review runs again on the tag's code.
# Tools: gh (logged in), jq, git.
set -eu
REPO=${REPO:-BigBrotr/bigbrotr}
TAG=${TAG:-v0.7.0}
MECHANISMS="walk nip77 permits alias views day-job delete parsers dial-guard access escaping keys release"
name=v0.7-review
fail() { echo "$name: $*" >&2; exit 1; }
work=$(mktemp -d "${TMPDIR:-/tmp}/acc-v07-review.XXXXXX")
trap 'rm -rf "$work"' EXIT

for stage in v0.1 v0.2 v0.3 v0.4 v0.5 v0.6 v0.7; do
  n=$(gh issue list -R "$REPO" --milestone "$stage" --state all --search "\"Close $stage\" in:title" --limit 20 \
    --json number,title --jq ".[] | select(.title == \"Close $stage\") | .number" 2> /dev/null | head -n 1) || true
  [ -n "$n" ] || fail "no Close issue of $stage in $REPO: the reviews cannot be read"
  gh api --paginate "repos/$REPO/issues/$n/comments" > "$work/$stage.json" 2> /dev/null || fail "cannot read the comments of issue #$n"
done
jq -s 'map(.[]) | map(select(.body | test("^Record review: ")) | (.body | gsub("\r"; "") | split("\n")) as $l
  | { at: .created_at, url: .html_url, first: $l[0],
      head: ([$l[] | select(test("^Head: ")) | sub("^Head: *"; "")][0] // ""),
      paths: ([$l[] | select(test("^Paths: ")) | sub("^Paths: *"; "")][0] // "") })' "$work"/v0.*.json > "$work/reviews.json"
[ "$(jq length "$work/reviews.json")" -gt 0 ] || fail "no Record review comment on the Close issues of v0.1 to v0.7 yet: no mechanism reviewed"
git fetch -q origin 2> /dev/null || true
if git rev-parse -q --verify "refs/tags/$TAG" > /dev/null; then ref=$TAG; else ref=HEAD; echo "$name: no tag $TAG yet: checking against HEAD $(git rev-parse --short HEAD)"; fi

bad=""
for m in $MECHANISMS; do
  r=$(jq -c --arg m "$m" '[.[] | select(.first | startswith("Record review: " + $m + ": "))] | sort_by(.at) | last // empty' "$work/reviews.json")
  if [ -z "$r" ]; then echo "$m: no Record review comment"; bad="$bad $m"; continue; fi
  first=$(echo "$r" | jq -r .first | sed 's/ *$//'); head=$(echo "$r" | jq -r .head); paths=$(echo "$r" | jq -r .paths); url=$(echo "$r" | jq -r .url)
  if [ "$first" != "Record review: $m: no must-fix" ]; then echo "$m: the newest review is not 'no must-fix' ($url)"; bad="$bad $m"; continue; fi
  if [ -z "$head" ] || ! git cat-file -e "$head^{commit}" 2> /dev/null; then echo "$m: no Head line with a commit of this repository ($url)"; bad="$bad $m"; continue; fi
  if [ -z "$paths" ]; then echo "$m: no Paths line ($url)"; bad="$bad $m"; continue; fi
  gone=""
  for p in $paths; do git cat-file -e "$head:$p" 2> /dev/null || gone="$gone $p"; done
  if [ -n "$gone" ]; then echo "$m: Paths that do not exist at $head:$gone ($url)"; bad="$bad $m"; continue; fi
  # shellcheck disable=SC2086  # the paths are separate arguments
  changed=$(git diff --stat "$head..$ref" -- $paths)
  if [ -n "$changed" ]; then echo "$m: files of its Paths changed between $head and $ref; the review runs again ($url)"; echo "$changed" | tail -n 5; bad="$bad $m"; continue; fi
  echo "$m: no must-fix at $(git rev-parse --short "$head"), no file of its Paths changed since ($url)"
done
[ -z "$bad" ] || fail "mechanisms without an accepted record review:$bad"
