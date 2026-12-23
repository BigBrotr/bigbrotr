#!/bin/sh
# v0.1 exit: hosted CI on dev finishes in under 10 minutes, and the artefact of the newest green push run
# prints the version of the workspace, "+" and the first 7 digits of the commit of that run.
set -eu
gh run list --workflow ci.yml --branch dev --event push --status success --limit 5 \
  --json startedAt,updatedAt | jq -e 'length >= 1 and all(.[];
    ((.updatedAt | fromdateiso8601) - (.startedAt | fromdateiso8601)) < 600)' > /dev/null
id=$(gh run list --workflow ci.yml --branch dev --event push --status success --limit 1 --json databaseId --jq '.[0].databaseId')
sha=$(gh run view "$id" --json headSha --jq .headSha)
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
gh run download "$id" -n bigbrotr-linux-amd64 -D "$dir"
chmod +x "$dir/bigbrotr"
test "$("$dir/bigbrotr" --version | cut -d' ' -f1,2)" = "bigbrotr $(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)+$(printf %.7s "$sha")"
