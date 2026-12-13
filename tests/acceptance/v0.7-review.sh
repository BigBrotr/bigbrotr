#!/bin/sh
# v0.7 exit, row 4 of docs/EXIT.md#v0.7: independent review of the critical mechanisms outside the record path
# (docs/spec/code.md#critical, docs/spec/code.md#review-rule), accepted by the rule of docs/EXIT.md#early-proofs.
# Independence is by procedure (docs/LOOP.md); every agent posts as one login, so the script checks what a comment shows.
# The mechanisms are the backticked names of the row (less the mode `record`); the stage of each is the column Stage of
# the table `| Mechanism | Stage | Lane |` under docs/spec/code.md#review-rule, both read from the files of the tag
# v0.7.0 when it exists, else of the commit under test. For each mechanism the script reads, with gh, the comments of
# the Close issues ("Close vX.Y", milestone vX.Y; every such issue of the milestone) from its stage up to v0.7 (a
# comment on the Close issue of an earlier stage is not accepted). Only comments of the project's own accounts count
# (author_association OWNER, MEMBER or COLLABORATOR). It takes the newest such comment with a line that starts
# "Record review: <mechanism>:" (leading spaces, blank lines and code fences do not matter). The review of the
# mechanism is that line and the lines after it, up to the next line that starts "Record review:" or the end of the
# comment; Head and Paths come only from these lines. It checks:
# - the comment has only one line that starts "Record review: <mechanism>:", and that line is
#   "Record review: <mechanism>: no must-fix";
# - the review has exactly one line "Head: <commit>" and exactly one line "Paths: <path> ..." (else it is ambiguous);
# - Head is a hex object name (7 to 40 digits, no ref name such as HEAD or a tag) that resolves to a commit of this
#   repository; the full sha is used below;
# - each path of Paths exists at that commit; paths are literal (no glob, no pathspec magic);
# - `git diff --stat <Head>..<tag> -- <Paths>` is empty. The tag is v0.7.0, after `git fetch --tags origin` (the script
#   fails when the fetch fails); before the tag exists, the commit under test.
# Tools: gh, jq, git.
set -eu
ACC_NAME=v0.7-review
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need gh jq git
LAST=7  # the stage of this row: v0.7
# The fetch comes first, so that origin/dev (the default commit under test) and the tag are both current.
git fetch -q --tags origin > /dev/null 2>&1 || acc_fail "git fetch --tags origin failed: the tag v0.7.0 cannot be checked"
s=$(sha)
work=$(mktemp -d "${TMPDIR:-/tmp}/acc-v07-review.XXXXXX")
trap 'rm -rf "$work"' EXIT

if ref=$(git rev-parse -q --verify "refs/tags/v0.7.0^{commit}"); then :; else ref=$s; echo "$ACC_NAME: no tag v0.7.0 yet: checking against $s"; fi

# The mechanisms of the row and the table of the review rule, from the tag (before the tag, the commit under test).
# shellcheck disable=SC2016 # the backticks are text
mechs=$(git show "$ref:docs/EXIT.md" | awk -F '|' '/^<a id="v0.7"><\/a>/ { v = 1 } v && $2 ~ /^ *4 *$/ { print $3; exit }' \
  | grep -o '`[a-z0-9-]*`' | tr -d '`' | grep -vx record | tr '\n' ' ')
[ -n "$mechs" ] || acc_fail "docs/EXIT.md has no v0.7 row 4 with backticked mechanism names"
git show "$ref:docs/spec/code.md" | awk '/<a id="review-rule"><\/a>/ { r = 1; next }
  r && /^[|]/ { if (!h) { if ($0 != "| Mechanism | Stage | Lane |") exit 3; h = 1; next } if ($0 !~ /^[|]-/) print; next }
  r && h { exit }' > "$work/table" || acc_fail "the table under code.md#review-rule does not start with '| Mechanism | Stage | Lane |'"
stage_of() { awk -F '|' -v m="\`$1\`" '{ gsub(/^ +| +$/, "", $2); gsub(/^ +| +$/, "", $3) } $2 == m { print $3; exit }' "$work/table"; }

# The comments of the Close issues of v0.1 to v0.7, one file per stage (every issue of that title in the milestone).
i=1
while [ $i -le $LAST ]; do
  ns=$(gh issue list --milestone "v0.$i" --state all --search "\"Close v0.$i\" in:title" --limit 20 \
    --json number,title --jq ".[] | select(.title == \"Close v0.$i\") | .number" 2> /dev/null) || ns=""
  [ -n "$ns" ] || acc_fail "no Close issue of v0.$i: the reviews cannot be read"
  : > "$work/v0.$i.json"
  for n in $ns; do
    gh api --paginate "repos/{owner}/{repo}/issues/$n/comments" >> "$work/v0.$i.json" 2> /dev/null || acc_fail "cannot read the comments of issue #$n"
  done
  i=$((i + 1))
done

bad=""
for m in $mechs; do
  st=$(stage_of "$m")
  case $st in v0.[0-9]|v0.[0-9][0-9]) ;; *) echo "$m: no stage in the table of code.md#review-rule"; bad="$bad $m"; continue ;; esac
  from=${st#v0.}
  [ "$from" -le $LAST ] || { echo "$m: its stage $st is after v0.7"; bad="$bad $m"; continue; }
  files=""; i=$from; while [ "$i" -le $LAST ]; do files="$files $work/v0.$i.json"; i=$((i + 1)); done
  # shellcheck disable=SC2086 # files is a list of paths
  # Each comment as its lines, CR and leading or trailing spaces removed; only the project's own accounts.
  r=$(jq -s -c --arg m "$m" 'map(.[])
        | map(select(.author_association == "OWNER" or .author_association == "MEMBER" or .author_association == "COLLABORATOR")
              | . + { l: ((.body // "") | gsub("\r"; "") | split("\n") | map(sub("^ +"; "") | sub(" +$"; ""))) }
              | select(any(.l[]; startswith("Record review: " + $m + ":"))))
        | sort_by(.created_at) | last // empty
        | if . == null then empty else .l as $l
          | [range(0; $l | length) | select($l[.] | startswith("Record review:"))] as $rs
          | [$rs[] | select($l[.] | startswith("Record review: " + $m + ":"))] as $mine
          | $mine[0] as $i | ([$rs[] | select(. > $i)][0] // ($l | length)) as $j | $l[$i + 1:$j] as $b
          | { url: .html_url, n: ($mine | length), first: $l[$i],
              heads: [$b[] | select(startswith("Head:")) | sub("^Head: *"; "")],
              paths: [$b[] | select(startswith("Paths:")) | sub("^Paths: *"; "")] } end' $files)
  if [ -z "$r" ]; then echo "$m: no Record review comment by an OWNER, MEMBER or COLLABORATOR on the Close issues of $st to v0.7"; bad="$bad $m"; continue; fi
  url=$(echo "$r" | jq -r .url)
  if [ "$(echo "$r" | jq .n)" != 1 ]; then echo "$m: the newest comment has more than one 'Record review: $m:' line, so it is ambiguous ($url)"; bad="$bad $m"; continue; fi
  if [ "$(echo "$r" | jq '.heads | length')" != 1 ] || [ "$(echo "$r" | jq '.paths | length')" != 1 ]; then
    echo "$m: its review in the newest comment has not exactly one Head line and one Paths line before the next Record review line ($url)"
    bad="$bad $m"; continue
  fi
  first=$(echo "$r" | jq -r .first); head=$(echo "$r" | jq -r '.heads[0]'); paths=$(echo "$r" | jq -r '.paths[0]')
  if [ "$first" != "Record review: $m: no must-fix" ]; then echo "$m: the newest review is '$first' ($url)"; bad="$bad $m"; continue; fi
  if ! echo "$head" | grep -qxE '[0-9a-f]{7,40}' || ! head=$(git rev-parse -q --verify "$head^{commit}"); then
    echo "$m: no Head line with the hex name of a commit of this repository ($url)"; bad="$bad $m"; continue
  fi
  if [ -z "$paths" ]; then echo "$m: no Paths line ($url)"; bad="$bad $m"; continue; fi
  gone=""
  set -f  # the paths are literal words: no glob of the shell
  for p in $paths; do git cat-file -e "$head:$p" 2> /dev/null || gone="$gone $p"; done
  if [ -n "$gone" ]; then set +f; echo "$m: Paths that do not exist at $head:$gone ($url)"; bad="$bad $m"; continue; fi
  # shellcheck disable=SC2086 # the paths are separate arguments
  changed=$(git --literal-pathspecs diff --stat "$head..$ref" -- $paths)
  set +f
  if [ -n "$changed" ]; then echo "$m: files of its Paths changed between $head and $ref, so the review runs again ($url)"; bad="$bad $m"; continue; fi
  echo "$m: no must-fix at $(git rev-parse --short "$head"), no file of its Paths changed since ($url)"
done
[ -z "$bad" ] || acc_fail "mechanisms without an accepted record review:$bad"
echo "$ACC_NAME: every mechanism of the row has an accepted record review"
