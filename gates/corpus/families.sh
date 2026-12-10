#!/bin/sh
# Builds tests/acceptance/data/families.tsv, the software family of each relay URL, from the test corpus
# (docs/spec/README.md#vocabulary). Run it once from the repository root on the development host; it only reads
# the corpus. Family: the last path part of the newest NIP-11 `software` of the relay, lower case, without .git
# (the rule of family() in tests/acceptance/oracle/oracle.py). The file leaves out every URL that can hold a
# secret (a path segment of 32 or more characters, a query, a fragment, userinfo) and every family that is not a
# plain name.
#   gates/corpus/families.sh [CORPUS_DIR] > tests/acceptance/data/families.tsv
set -eu
corpus=${1:-/work/archive/bigbrotr-python-2026}
command -v duckdb > /dev/null || { echo "families.sh: duckdb is not installed" >&2; exit 2; }
[ -f "$corpus/relay_metadata.parquet" ] || { echo "families.sh: no relay_metadata.parquet in $corpus" >&2; exit 2; }
echo "# relay URL<TAB>software family, from the newest NIP-11 software of each relay in the test corpus; built by gates/corpus/families.sh"
AI_AGENT='' duckdb -noheader -list -separator '	' -c "
WITH d AS (
  SELECT lower(rtrim(trim(r.relay_url), '/')) AS url, r.generated_at AS t,
         json_extract_string(m.data, '\$.data.software') AS sw
  FROM '$corpus/relay_metadata.parquet' r JOIN '$corpus/metadata.parquet' m ON m.id = r.metadata_id
  WHERE r.metadata_type = 'nip11_info' AND m.type = 'nip11_info'),
f AS (
  SELECT url, regexp_replace(lower(regexp_extract(rtrim(trim(arg_max(sw, t)), '/'), '[^/]*\$')), '\\.git\$', '') AS family
  FROM d WHERE sw IS NOT NULL AND trim(sw) <> '' GROUP BY url)
SELECT url, family FROM f
WHERE regexp_matches(family, '^[a-z0-9][a-z0-9._+-]{0,39}\$')
  AND regexp_matches(url, '^wss?://[^/?#@]+(/[^/?#@]{1,31})*\$')
ORDER BY url"
