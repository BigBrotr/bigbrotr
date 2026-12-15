# The month generator of the full-density month (#523), sourced by gates/density/run and gates/multimonth/run: the
# profile of one bucket of the test corpus and the INSERT ... SELECT that copies it into the record tables.
# The caller sets DB (the database of the record tables), PROF (the database of the profile), BUCKET, RATIO and SEED,
# and defines q SQL [SETTINGS], qt SQL [SETTINGS] (bound by the time left), log TEXT and cut TEXT.
# shellcheck shell=bash

# profile_build FILES: the profile of the files bucket-BUCKET-<i>.parquet, i in FILES (a list such as 0,1,2,3): the
# relay rank by sightings, and per event (in the order of a hash of its id) its kind, created_at, body and relay set.
# The sets are thinned to RATIO relays per event (the mean after the alias merge, which the corpus does not record):
# each relay stays when a hash of (id, relay) is under p, an event keeps at least its relay of the lowest hash, and p
# solves the mean on the bucket's histogram of set sizes. A corpus row whose id, pubkey or sig has another length, or
# whose kind is outside 0 to 65535, is no Nostr event: it is skipped and counted in PROFILE_SKIPPED. Sets PROFILE=ok.
profile_build() {
  local files=$1 t=max_threads=8 i off tb ok
  ok="length(id) = 32 AND length(pubkey) = 32 AND length(sig) = 64 AND kind BETWEEN 0 AND 65535"
  log "profile of bucket $BUCKET, files $files"
  q "CREATE DATABASE $PROF" > /dev/null
  q "CREATE TABLE $PROF.rank (url String, rid UInt32, c UInt64) ENGINE = MergeTree ORDER BY rid" > /dev/null
  # rank 1 is the relay with the most sightings, so rid <= k are the k busiest relays of the bucket
  qt "INSERT INTO $PROF.rank SELECT url, toUInt32(row_number() OVER (ORDER BY c DESC, url)), c
     FROM (SELECT s.relay AS url, count() AS c
           FROM file('bucket-$BUCKET-{$files}.parquet', Parquet, 'seen_on Array(Tuple(relay String, seen_at Int64))')
           ARRAY JOIN seen_on AS s GROUP BY url)" "$t" > /dev/null || { cut "profile: the time ran out"; return 0; }
  q "CREATE TABLE $PROF.load (n UInt32, kind UInt16, pubkey FixedString(32), created_at UInt64, id FixedString(32),
       sig FixedString(64), tags Array(Array(String)), content String, urls Array(String))
     ENGINE = MergeTree ORDER BY n SETTINGS index_granularity = 1024" > /dev/null
  q "CREATE TABLE $PROF.raw AS $PROF.load" > /dev/null
  for tb in load raw; do q "SYSTEM STOP MERGES $PROF.$tb" > /dev/null; done  # read only: no merge takes the disk
  PROFILE_SKIPPED=0
  for i in ${files//,/ }; do
    off=$(q "SELECT count() FROM $PROF.load")
    # n unique from 0: rowNumberInAllBlocks counts the rows of one INSERT after the WHERE
    qt "INSERT INTO $PROF.load SELECT $off + rowNumberInAllBlocks(), toUInt16(kind), toFixedString(pubkey, 32),
         toUInt64(greatest(created_at, 0)), toFixedString(id, 32), toFixedString(sig, 64),
         JSONExtract(ifNull(tags, '[]'), 'Array(Array(String))'), ifNull(content, ''),
         arrayDistinct(arrayMap(s -> s.relay, seen_on))
       FROM file('bucket-$BUCKET-$i.parquet') WHERE notEmpty(seen_on) AND $ok" "$t" > /dev/null \
      || { cut "profile: the time ran out"; return 0; }
    PROFILE_SKIPPED=$((PROFILE_SKIPPED + $(q "SELECT count() FROM file('bucket-$BUCKET-$i.parquet',
      Parquet, 'id String, pubkey String, sig String, kind Int64') WHERE NOT ifNull($ok, 0)" "$t")))
    log "profile file $i: $(q "SELECT count() FROM $PROF.load") events, $PROFILE_SKIPPED skipped"
  done
  # n of raw: the rank of cityHash64(id). The file order clusters the events of one crawl (an epoch of 231 rows in
  # file order had 1.3 to 28 relays per event), so a range of n must be a random sample of the bucket; and two runs
  # give each event the same n, so the same month.
  qt "INSERT INTO $PROF.raw SELECT p.rk, l.* EXCEPT (n) FROM $PROF.load AS l
      INNER JOIN (SELECT n AS n0, toUInt32(row_number() OVER (ORDER BY cityHash64(id), id) - 1) AS rk FROM $PROF.load) AS p
      ON p.n0 = l.n" "$t" > /dev/null || { cut "profile: the time ran out"; return 0; }
  q "DROP TABLE $PROF.load" > /dev/null
  # p: E[kept] = c p + (1 - p)^c for a set of c relays; bisection on the histogram of c
  local p
  p=$(q "SELECT length(urls) AS c, count() FROM $PROF.raw GROUP BY c FORMAT TSV" | awk -v r="$RATIO" '
    { c[NR] = $1; w[NR] = $2; n += $2 }
    END { lo = 0; hi = 1
          for (i = 0; i < 50; i++) { m = (lo + hi) / 2; s = 0
            for (j = 1; j <= NR; j++) s += w[j] * (c[j] * m + (1 - m) ^ c[j])
            if (s / n < r) lo = m; else hi = m }
          printf "%d", (lo + hi) / 2 * 1000000 }')
  log "relay keep share p = $p / 1000000"
  q "CREATE TABLE $PROF.sets (n UInt32, id FixedString(32), kind UInt16, created_at UInt64, relays Array(UInt32))
     ENGINE = MergeTree ORDER BY n" > /dev/null
  q "SYSTEM STOP MERGES $PROF.sets" > /dev/null
  qt "INSERT INTO $PROF.sets
     SELECT n, any(id), any(kind), any(created_at),
            if(countIf(keep) > 0, arraySort(groupArrayIf(rid, keep)), [argMin(rid, h)])
     FROM (SELECT n, id, kind, created_at, r.rid AS rid, cityHash64(id, r.rid) AS h, h % 1000000 < $p AS keep
           FROM (SELECT n, id, kind, created_at, arrayJoin(urls) AS url FROM $PROF.raw) AS x
           INNER JOIN $PROF.rank AS r ON r.url = x.url)
     GROUP BY n" "$t" > /dev/null || { cut "profile: the time ran out"; return 0; }
  log "profile: $(q "SELECT count(), round(sum(length(relays)) / count(), 4) FROM $PROF.sets FORMAT TSV")"
  PROFILE=ok
}

# month_ca K START LEN: the created_at of copy K, the corpus created_at moved into [START, START + LEN).
month_ca() { echo "toUInt64($2 + (created_at + $1 * 1000003) % $3)"; }

# The INSERT ... SELECT of copy K for the profile rows [LO, HI): ids and pubkeys SHA256 of the corpus value and K
# (seeded), so each K is new events; CA is the created_at, an SQL expression of the profile columns created_at and id
# (month_ca). WHERE: a further condition on the profile row. LAST: the row whose relay set is cut to TRIM.
insert_events() {  # K LO HI CA [WHERE]
  echo "INSERT INTO $DB.events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins)
    SELECT kind, SHA256(concat(pubkey, '$1')), $4,
           SHA256(concat(id, '$SEED', '$1')), sig, tags, content, toUInt32(length(content)), 'full', toUInt16(today())
    FROM $PROF.raw WHERE n >= $2 AND n < $3${5:+ AND ($5)}"
}
insert_sightings() {  # K LO HI CA [LAST TRIM]
  echo "INSERT INTO $DB.sightings (created_at, id, relay, method, src, first_seen, ins, kind)
    SELECT ca, nid, rid, multiIf(cityHash64(nid, rid) % 10 < 7, 'live', cityHash64(nid, rid) % 10 < 9, 'req', 'neg'),
           0, fromUnixTimestamp64Milli(toInt64(ca * 1000 + cityHash64(nid, rid) % 60000)), toUInt16(today()), kind
    FROM (SELECT $4 AS ca, SHA256(concat(id, '$SEED', '$1')) AS nid,
                 kind, arrayJoin(arraySlice(relays, 1, if(n = ${5:--1}, ${6:-0}, length(relays)))) AS rid
          FROM $PROF.sets WHERE n >= $2 AND n < $3)"
}
