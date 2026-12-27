//! The facets of an event and `day_tags` (docs/spec/statistics.md#day-tags), as the pass writes them.

use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::Session;

use crate::rig::{D, DAY, Ev, ONE, Rig, T, WORKING, after, hex32};
use crate::run::{Sent, sent, slice};

/// A string of the form of a private key: `nsec1` and 58 characters of the bech32 alphabet.
fn nsec() -> String {
    format!("nsec1{}", "q".repeat(58))
}

/// Runs the pass for the insert day `D` in slices of at most `k` rows.
async fn pass(rig: &Rig, k: u64) {
    let session = Session::open(rig.job()).await.unwrap();
    let day = u16::try_from(D).unwrap();
    let pass = day::pass(rig.job(), &session, &WORKING, (day, day), k);
    pass.await.unwrap();
}

/// Each event of these tests has the author of `ME`, and `OTHER` is another key.
fn me() -> String {
    hex32(1, 1)
}

fn other() -> String {
    hex32(2, 2)
}

/// Events with the facets that they have, as `facet=value` with a key in hex, in the order of the text.
fn events() -> Vec<(Ev, Vec<String>)> {
    let (me, other, third) = (me(), other(), hex32(3, 3));
    let id = hex32(4, 4);
    let ev = |kind: u16| Ev::new(kind, &me, T + 60, "", D);
    let with = |kind: u16, tags: &[&[&str]]| tags.iter().fold(ev(kind), |ev, tag| ev.tag(tag));
    let long = "\u{e9}".repeat(200);
    let cut = |n: usize| "\u{e9}".repeat(n);
    let nine = "\u{65e5}".repeat(9);
    let nsec = nsec();
    let many: Vec<String> = (0..5_000).map(|n| format!("word{n}")).collect();
    let own = |text: &str| text.to_owned();
    let cases: Vec<(Ev, Vec<String>)> = vec![
        // a note, a reply and a quote, by NIP-10
        (ev(1), vec![own("note=note")]),
        (
            with(1, &[&["e", &id, "", "mention"]]),
            vec![own("note=note"), own("tag=e")],
        ),
        (
            with(1, &[&["e", &id]]),
            vec![format!("cited=r{id}"), own("note=reply"), own("tag=e")],
        ),
        (
            with(1, &[&["e", &id, "", "mention"], &["e", &id, "", "root"]]),
            vec![format!("cited=r{id}"), own("note=reply"), own("tag=e")],
        ),
        (
            with(1, &[&["q", &id], &["e", &id, "", "mention"]]),
            vec![
                format!("cited=q{id}"),
                own("note=quote"),
                own("tag=e"),
                own("tag=q"),
            ],
        ),
        // the event that an event refers to: the parent by its marker, each quote of an event, the last e tag of a
        // reaction, the first one of a repost and of a zap receipt; a text that is no id names none, and other kinds none
        (
            with(
                1,
                &[
                    &["e", &third, "", "reply"],
                    &["e", &other, "", "root"],
                    &["q", &id],
                    &["q", &other],
                    &["q", "30023:x:y"],
                ],
            ),
            vec![
                format!("cited=q{id}"),
                format!("cited=q{other}"),
                format!("cited=r{third}"),
                own("note=reply"),
                own("tag=e"),
                own("tag=q"),
            ],
        ),
        (
            with(1111, &[&["E", &other], &["e", &id], &["q", &third]]),
            vec![
                format!("cited=q{third}"),
                format!("cited=r{id}"),
                own("tag=E"),
                own("tag=e"),
                own("tag=q"),
            ],
        ),
        (
            with(7, &[&["e", &other], &["e", &id], &["e", "note1x"], &["e"]]).text("+"),
            vec![format!("cited=+{id}"), own("reaction=+"), own("tag=e")],
        ),
        (
            with(6, &[&["e", &id], &["e", &other], &["q", &third]]),
            vec![format!("cited=x{id}"), own("tag=e"), own("tag=q")],
        ),
        (
            with(16, &[&["e", &id]]),
            vec![format!("cited=x{id}"), own("tag=e")],
        ),
        (
            with(9735, &[&["e", &id], &["e", &other]]),
            vec![format!("cited=z{id}"), own("tag=e")],
        ),
        (
            with(1111, &[&["e", &id.to_uppercase().replace('0', "A")]]),
            vec![own("tag=e")],
        ),
        (with(30_023, &[&["e", &id]]), vec![own("tag=e")]),
        (with(9735, &[&["e", &id]]).level("meta"), vec![]),
        // hashtags: in lower case, each once, cut at 64 characters, and only of a note; none of a tag with no value
        (
            with(
                1,
                &[
                    &["t", "NoStr"],
                    &["t", "nostr"],
                    &["t"],
                    &["t", ""],
                    &["t", &nine],
                    &["t", &long],
                ],
            ),
            vec![
                own("hashtag=nostr"),
                format!("hashtag={}", cut(64)),
                format!("hashtag={nine}"),
                own("note=note"),
                own("tag=t"),
            ],
        ),
        (with(30_402, &[&["t", "nostr"]]), vec![own("tag=t")]),
        // a tag name is cut at 32 characters; a tag with no element gives nothing
        (
            with(3, &[&[&long, "x"], &[], &["a\tb'c\\"]]),
            vec![own("tag=a\tb'c\\"), format!("tag={}", cut(32))],
        ),
        // the first client with a name, and the first proxy with a protocol
        (
            with(
                9,
                &[
                    &["client"],
                    &["client", "One's\tApp"],
                    &["client", "Two"],
                    &["proxy", "https://a.example/1"],
                    &["proxy", "https://a.example/1", "ActivityPub"],
                    &["proxy", "https://a.example/1", "web"],
                ],
            ),
            vec![
                own("bridge=activitypub"),
                own("client=One's\tApp"),
                own("tag=client"),
                own("tag=proxy"),
            ],
        ),
        (
            with(9, &[&["client", &long]]),
            vec![format!("client={}", cut(64)), own("tag=client")],
        ),
        // the host of each url of an imeta tag, once
        (
            with(
                20,
                &[
                    &[
                        "imeta",
                        "url https://Media.Example/a.jpg",
                        "m image/jpeg",
                        "url https://media.example/b.jpg",
                        "url nothing",
                    ],
                    &["imeta"],
                    &["imeta", "url https://b.example:8443/c"],
                    &["url", "url https://c.example/d"],
                ],
            ),
            vec![
                own("media_host=b.example"),
                own("media_host=media.example"),
                own("tag=imeta"),
                own("tag=url"),
            ],
        ),
        // reports: the types of the p and the e tags, and each reported key but the author's own
        (
            with(
                1984,
                &[
                    &["p", &other, "Spam"],
                    &["p", &other],
                    &["p", &me, "spam"],
                    &["p", "npub", "malware"],
                    &["e", &id, "nudity"],
                    &["x", &id, "illegal"],
                    &["p", &third, ""],
                ],
            ),
            vec![
                own("report_type=malware"),
                own("report_type=nudity"),
                own("report_type=spam"),
                format!("reported={other}"),
                format!("reported={third}"),
                own("tag=e"),
                own("tag=p"),
                own("tag=x"),
            ],
        ),
        // reactions: the key of the last p tag that is one, unless it is the author
        (
            with(7, &[&["p", &third], &["p", &other], &["p", "npub"], &["p"]]).text("+"),
            vec![format!("reacted={other}"), own("reaction=+"), own("tag=p")],
        ),
        (
            with(7, &[&["p", &other], &["p", &me]]).text("-"),
            vec![own("reaction=-"), own("tag=p")],
        ),
        (
            with(7, &[&["p", &hex32(0xab, 0xcd).to_uppercase()]]).text(""),
            vec![own("reaction=+"), own("tag=p")],
        ),
        (ev(7).text(":soapbox:"), vec![own("reaction=custom")]),
        (
            ev(7).text(&"\u{65e5}".repeat(8)),
            vec![own("reaction=short")],
        ),
        (
            ev(7).text(&"\u{65e5}".repeat(9)),
            vec![own("reaction=other")],
        ),
        // the form of a private key, in each kind whose content is read, and in no other
        (
            ev(1).text(&format!("my key: {nsec}, oh no")),
            vec![own("note=note"), own("nsec=form")],
        ),
        (ev(0).text(&nsec), vec![own("nsec=form")]),
        (ev(42).text(&nsec), vec![own("nsec=form")]),
        (ev(1111).text(&nsec), vec![own("nsec=form")]),
        (ev(30_023).text(&nsec), vec![own("nsec=form")]),
        (ev(7).text(&nsec), vec![own("reaction=other")]),
        (ev(30_078).text(&nsec), vec![]),
        (ev(65_535).text(&nsec), vec![]),
        (ev(0).text(&nsec[..62]), vec![]),
        (ev(0).text(&nsec.replace("1q", "1b")), vec![]),
        // below full an event has no facet of its content, and at meta none at all; a gift wrap has none
        (
            with(1, &[&["t", "x"]]).text(&nsec).level("lean"),
            vec![own("hashtag=x"), own("note=note"), own("tag=t")],
        ),
        (ev(7).text("+").level("lean"), vec![]),
        (with(1, &[&["t", "x"]]).text(&nsec).level("meta"), vec![]),
        (with(1059, &[&["p", &other], &["client", "x"]]), vec![]),
        (with(445, &[&["h", "x"], &["client", "x"]]), vec![]),
        // 5,000 tags
        (
            many.iter().fold(ev(1), |ev, word| ev.tag(&["t", word])),
            [own("note=note"), own("tag=t")]
                .into_iter()
                .chain(many.iter().map(|word| format!("hashtag={word}")))
                .collect(),
        ),
    ];
    (1..)
        .zip(cases)
        .map(|(n, (ev, facets))| {
            let ev = Ev {
                id: hex32(0xf0, n),
                ..ev
            };
            (ev, facets)
        })
        .collect()
}

/// The facets that `day_new` holds: the id, then each value in the order of the text, a key and an id in hex and a tab as
/// `<tab>`.
async fn facets(rig: &Rig) -> Vec<String> {
    let sql = "SELECT lower(hex(id)), arrayStringConcat(arraySort(arrayMap(f -> concat(f.1, '=', multiIf( \
                 f.1 IN ('reacted', 'reported'), lower(hex(f.2)), \
                 f.1 = 'cited', concat(substring(f.2, 1, 1), lower(hex(substring(f.2, 2)))), \
                 replaceAll(f.2, '\\t', '<tab>'))), facets)), '|') \
               FROM day_new ORDER BY id";
    rig.read(sql).await
}

// Property: the pass gives each new event the facets that the table of docs/spec/statistics.md#day-tags names, in the day
// job as in a rebuild of a table that reads them, from its richest row: a hostile name is cut and kept whole in its characters, a value
// counts once per event, a gift wrap and an event at `meta` have none, and an event below `full` none of its content.
// Source of truth: the values written here beside each event.
#[tokio::test]
async fn facets_of_each_event() {
    let rig = Rig::new().await;
    let cases = events();
    // One more event is stored twice: at meta first, then whole, with other tags. No merge folds the two rows.
    rig.ch("SYSTEM STOP MERGES events").await;
    let twice = Ev::new(1, &me(), T + 61, &hex32(0xf1, 1), D);
    rig.write(&[Ev {
        seen: Vec::new(),
        ..twice.clone().tag(&["poor", "x"]).level("meta")
    }])
    .await;
    rig.write(&[twice.tag(&["rich", "x"]).text(&nsec())]).await;
    let events: Vec<Ev> = cases.iter().map(|(ev, _)| ev.clone()).collect();
    rig.write(&events).await;

    let mut expected: Vec<String> = cases
        .iter()
        .map(|(ev, facets)| {
            let mut facets = facets.clone();
            facets.sort();
            format!("{} {}", ev.id, facets.join("|")).replace('\t', "<tab>")
        })
        .collect();
    expected.push(format!("{} note=note|nsec=form|tag=rich", hex32(0xf1, 1)));
    let equal = async |of: &str| {
        let got = facets(&rig).await;
        assert_eq!(got.len(), expected.len(), "{of}");
        for (got, expected) in got.iter().zip(&expected) {
            assert_eq!(got, expected, "{of}");
        }
    };
    pass(&rig, ONE).await;
    equal("the day job").await;
    // The working tables of a rebuild hold its last month, and here there is one.
    let ran = rebuild::run(rig.job(), &["facet_month"], Removed::Keep, after(D), ONE).await;
    assert!(ran.unwrap().unwrap().failed.is_empty());
    equal("a rebuild").await;
    // A table that reads no facet costs no read of the content: its rebuild leaves them out.
    let ran = rebuild::run(rig.job(), &["kind_day"], Removed::Keep, after(D), ONE).await;
    assert!(ran.unwrap().unwrap().failed.is_empty());
    let left =
        "SELECT count(), countIf(notEmpty(facets)), (SELECT count() FROM day_tags) FROM day_new";
    assert_eq!(rig.read(left).await, [format!("{} 0 0", expected.len())]);
}

// stats::day_new_reads_winner. Property: an event with a `full` row and a lowered `meta` row, which no merge has
// joined, has in `day_new` the level and the tags of the lowered row and no facet, in the day job as in a rebuild; an
// event with a
// `meta` row that is not lowered has those of its `full` row. Source of truth: docs/spec/data.md#events (the version
// rule), the rows written here.
#[tokio::test]
async fn day_new_reads_winner() {
    let rig = Rig::new().await;
    rig.ch("SYSTEM STOP MERGES events").await;
    let of = |n: u64| Ev::new(30_023, &me(), T + n, &hex32(0xf0, n), D).tag(&["d", "a"]);
    let full: Vec<Ev> = (1..=2)
        .map(|n| of(n).tag(&["t", "x"]).text("text"))
        .collect();
    rig.write(&full).await;
    for (e, lowered) in full.iter().zip([1, 0]) {
        rig.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins, lowered) \
             SELECT kind, pubkey, created_at, id, [['d', 'a']], content_len, 'meta', ins, {lowered} \
             FROM events WHERE id = unhex('{}')",
            e.id
        ))
        .await;
    }
    let rows = "SELECT toString(level), length(tags), notEmpty(facets) FROM day_new ORDER BY id";
    pass(&rig, ONE).await;
    assert_eq!(
        rig.read(rows).await,
        ["meta 1 0", "full 2 1"],
        "the day job"
    );
    let ran = rebuild::run(rig.job(), &["facet_month"], Removed::Keep, after(D), ONE).await;
    assert!(ran.unwrap().unwrap().failed.is_empty());
    assert_eq!(rig.read(rows).await, ["meta 1 0", "full 2 1"], "a rebuild");
}

// Property: the copy of the bodies takes two sends, and only the one for the content kinds reads the column `content`, so
// the string of a private key in a kind 30078 is no facet, and neither is that of a note stored at `lean`. The statement
// after them, for the rows of earlier days, reads neither the content nor a tag. Source of truth: the columns that
// `system.query_log` names, and the kinds written here.
#[tokio::test]
async fn content_only_for_content_kinds() {
    let rig = Rig::new().await;
    let kinds = [0, 1, 7, 42, 1111, 30_023, 3, 1984, 30_078];
    let events: Vec<Ev> = (1..)
        .zip(kinds)
        .map(|(n, kind)| Ev::new(kind, &me(), T + n, &hex32(0xf0, n), D).text(&nsec()))
        .collect();
    let lean = Ev::new(1, &me(), T, &hex32(0xf1, 1), D)
        .text(&nsec())
        .level("lean");
    rig.write(&[&events[..], &[lean]].concat()).await;
    pass(&rig, ONE).await;

    let sends = "SELECT has(columns, concat(current_database, '.events.content')), \
                        has(columns, concat(current_database, '.events.tags')), written_rows FROM system.query_log \
                 WHERE type = 'QueryFinish' AND query_kind = 'Insert' AND current_database = ? \
                   AND match(query_id, '^bulk:[^:]+:day_bodies[.]') \
                 ORDER BY query_start_time_microseconds";
    let sends: Vec<(u8, u8, u64)> = rig.db.query_log(sends, 3).await;
    assert_eq!(sends, [(1, 1, 7), (0, 1, 3), (0, 0, 0)]);
    let of_a_key = "SELECT kind FROM day_new WHERE has(facets, ('nsec', 'form')) ORDER BY kind";
    assert_eq!(rig.read(of_a_key).await, ["0", "1", "42", "1111", "30023"]);
}

/// The rows of `day_tags` added up by the key.
const ADDED: &str = "SELECT facet, value, lower(hex(pk8)), day, kind, fi, sum(n) FROM day_tags \
                     GROUP BY facet, value, pk8, day, kind, fi ORDER BY facet, value, pk8, day, kind, fi";

// Property: `day_tags` has one row per facet value, key, day of created_at, kind and insert day, with the events in it;
// an event with a tag twice counts once, one of another key, day or kind in its own row, a time after 2106 on the last
// day; the keys that a reaction and a report name have no row, and an event of a removed month that came again counts in
// none. Source of truth: the rows written here.
#[tokio::test]
async fn day_tags_per_key_and_day() {
    let rig = Rig::new().await;
    let day = i32::try_from(T / DAY).unwrap();
    assert_eq!(day, D);
    let note = |n: u64, at: u64| {
        Ev::new(1, &me(), at, &hex32(0xf0, n), D)
            .tag(&["t", "nostr"])
            .tag(&["t", "Nostr"])
    };
    let mut events = vec![note(1, T), note(2, T + 5), note(3, T + DAY - 1)];
    events.push(note(4, T - 1));
    events.push(Ev {
        author: other(),
        ..note(5, T)
    });
    events.push(note(6, u64::MAX));
    events.push(Ev::new(7, &me(), T, &hex32(0xf0, 7), D).tag(&["p", &other()]));
    events.push(Ev::new(1984, &me(), T, &hex32(0xf0, 8), D).tag(&["p", &other()]));
    // 2026-05-24 is in a month that a prune removed
    events.push(note(9, T - 200 * DAY));
    rig.write(&events).await;
    rig.ch(
        "INSERT INTO prune_log VALUES (1, now64(3), 'keep', '[202605]', ['events'], 'done', 1, 1, now64(3))",
    )
    .await;
    pass(&rig, ONE).await;
    let (me, other) = (&me()[..16], &other()[..16]);
    let expected = [
        format!("hashtag nostr {me} 2026-12-08 1 {D} 1"),
        format!("hashtag nostr {me} 2026-12-09 1 {D} 3"),
        format!("hashtag nostr {me} 2106-02-07 1 {D} 1"),
        format!("hashtag nostr {other} 2026-12-09 1 {D} 1"),
        format!("note note {me} 2026-12-08 1 {D} 1"),
        format!("note note {me} 2026-12-09 1 {D} 3"),
        format!("note note {me} 2106-02-07 1 {D} 1"),
        format!("note note {other} 2026-12-09 1 {D} 1"),
        format!("reaction + {me} 2026-12-09 7 {D} 1"),
        format!("tag p {me} 2026-12-09 7 {D} 1"),
        format!("tag p {me} 2026-12-09 1984 {D} 1"),
        format!("tag t {me} 2026-12-08 1 {D} 1"),
        format!("tag t {me} 2026-12-09 1 {D} 3"),
        format!("tag t {me} 2106-02-07 1 {D} 1"),
        format!("tag t {other} 2026-12-09 1 {D} 1"),
    ];
    assert_eq!(rig.read(ADDED).await, expected);
    let rows = rig.read("SELECT count() FROM day_tags").await;
    assert_eq!(rows, [expected.len().to_string()]);
}

// Property: a day in two slices that cut one day of created_at gives, added up by the key, the rows of the day in one
// slice, and the note at the last second of the first slice counts once. Source of truth: the pass in one slice, and the
// bounds that `system.query_log` names.
#[tokio::test]
async fn day_tags_slices_add_up() {
    let rig = Rig::new().await;
    let note = |n: u64, at: u64| Ev::new(1, &me(), at, &hex32(0xf0, n), D).tag(&["t", "nostr"]);
    let events = [
        note(1, T + 60),
        note(2, T + 3_599),
        note(3, T + 3_600),
        note(4, T + 7_000),
    ];
    rig.write(&events).await;
    pass(&rig, ONE).await;
    let one = rig.read(ADDED).await;
    let me = &me()[..16];
    assert_eq!(one[0], format!("hashtag nostr {me} 2026-12-09 1 {D} 4"));
    // Two events and their two sightings are a slice.
    pass(&rig, 4).await;
    assert_eq!(rig.read(ADDED).await, one);
    let parts = "SELECT n FROM day_tags WHERE facet = 'hashtag' ORDER BY n";
    assert_eq!(rig.read(parts).await, ["2", "2"]);
    let sent: Vec<Sent> = sent(&rig, "day_tags", 3).await;
    let ends: Vec<u64> = sent[1..].iter().map(|s| slice(&s.query).b).collect();
    assert_eq!(ends[0], T + 3_599, "{sent:?}");
    assert_eq!(ends.len(), 2);
}
