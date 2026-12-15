#!/bin/sh
# Lists every relay URL of the test corpus, as stored, one per line: a candidate list of the first seed list
# (docs/spec/census.md#seeds-first; gates/seeds/candidates --list). Run it from the repository root on the development
# host; it only reads the corpus. The output holds URLs with a secret path (URL rule R11): never commit it and never
# print it in a report.
#   gates/corpus/relays.sh [CORPUS_DIR] > FILE
set -eu
corpus=${1:-/work/archive/bigbrotr-python-2026}
command -v duckdb > /dev/null || { echo "relays.sh: duckdb is not installed" >&2; exit 2; }
[ -f "$corpus/relay.parquet" ] || { echo "relays.sh: no relay.parquet in $corpus" >&2; exit 2; }
AI_AGENT='' duckdb -noheader -list -c "SELECT DISTINCT trim(url) FROM '$corpus/relay.parquet' ORDER BY 1"
