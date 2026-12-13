#!/bin/sh
# Lists the relay URLs of every endpoint (scheme, host, port) of the test corpus that has two or more URLs
# (docs/spec/README.md#vocabulary; docs/spec/census.md#relay-identity). The alias study reads it (gates/alias/run).
# Run it from the repository root on the development host; it only reads the corpus.
# One line per URL: endpoint<TAB>URL<TAB>discovered_at<TAB>network<TAB>haven. haven is 1 when the newest NIP-11
# `software` of any URL of the endpoint names haven, whose paths /inbox, /chat and /private are separate relays.
# The output can hold URLs with a secret path (URL rule R11): never commit it and never print it in a report.
#   gates/corpus/endpoints.sh [CORPUS_DIR]
set -eu
corpus=${1:-/work/archive/bigbrotr-python-2026}
command -v duckdb > /dev/null || { echo "endpoints.sh: duckdb is not installed" >&2; exit 2; }
[ -f "$corpus/relay.parquet" ] || { echo "endpoints.sh: no relay.parquet in $corpus" >&2; exit 2; }
AI_AGENT='' duckdb -noheader -list -separator '	' -c "
WITH u AS (
  SELECT trim(url) AS url, discovered_at, network, lower(regexp_extract(trim(url), '^[a-zA-Z]+://[^/?#]+')) AS ep
  FROM '$corpus/relay.parquet'),
d AS (
  SELECT lower(regexp_extract(trim(r.relay_url), '^[a-zA-Z]+://[^/?#]+')) AS ep,
         arg_max(json_extract_string(m.data, '\$.data.software'), r.generated_at) AS sw
  FROM '$corpus/relay_metadata.parquet' r JOIN '$corpus/metadata.parquet' m ON m.id = r.metadata_id
  WHERE r.metadata_type = 'nip11_info' AND m.type = 'nip11_info'
    AND json_extract_string(m.data, '\$.data.software') IS NOT NULL
  GROUP BY r.relay_url),
h AS (SELECT DISTINCT ep FROM d WHERE regexp_matches(lower(rtrim(trim(sw), '/')), '(^|/)haven(\\.git)?\$'))
SELECT u.ep, u.url, u.discovered_at, u.network, CASE WHEN h.ep IS NULL THEN 0 ELSE 1 END
FROM u LEFT JOIN h ON h.ep = u.ep
WHERE u.ep IN (SELECT ep FROM u GROUP BY ep HAVING count(*) >= 2)
ORDER BY u.ep, u.url"
