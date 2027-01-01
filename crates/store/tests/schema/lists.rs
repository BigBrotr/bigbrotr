//! Which lists an event stands in: the column `lists` of `events`, and the view that writes the table.

use bigbrotr_store::testkit::TempDb;

/// The name and the value of a list.
type Pair = (&'static str, &'static str);

/// An event as (kind, tags in SQL), and its lists beside the one of its pubkey and the one of its kind.
const EVENTS: [(u16, &str, &[Pair]); 10] = [
    (1, "[]", &[]),
    // an e, a p, twice the same t, and what is no list: a long name, no value, no letter, no name
    (
        1,
        "[['e', 'aa', 'wss://r', 'root'], ['p', 'bb'], ['t', 'x'], ['t', 'x', 'more'], ['title', 'x'], ['t'], ['1', 'x'], ['é', 'x'], []]",
        &[("e", "aa"), ("p", "bb"), ("t", "x")],
    ),
    // a letter in each case is a name of its own, an empty value is a value, and quotes are text
    (
        1,
        r#"[['E', 'aa'], ['e', ''], ['t', 'it\'s \\ "  "'], ['t', ' ']]"#,
        &[("E", "aa"), ("e", ""), ("t", "it's \\ \"  \""), ("t", " ")],
    ),
    // the address of an addressable event is its first d, and the empty text when it has none
    (30_023, "[]", &[("d", "")]),
    (30_000, "[['d']]", &[("d", "")]),
    (
        39_999,
        "[['d', 'one'], ['d', 'two']]",
        &[("d", "one"), ("d", "two")],
    ),
    (30_023, "[['d'], ['d', 'two']]", &[("d", ""), ("d", "two")]),
    // of no other kind
    (29_999, "[]", &[]),
    (40_000, "[['d']]", &[]),
    (0, "[['d', 'one']]", &[("d", "one")]),
];

// Property: each event is in the list of its pubkey, in that of its kind, and in one of each (letter, value) of its tags,
// once, with its key beside it; a pubkey whose first bytes are zeros too. The same insert sent again changes nothing.
// Source of truth: the lists written beside each event, by NIP-01.
#[tokio::test]
async fn an_event_stands_in_these_lists() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let pubkey = format!("ab000000cdef0000{}", "11".repeat(24));
    let id = |n: usize| format!("{n:02x}00aa00{}", "22".repeat(28));
    for _ in 0..2 {
        for (n, (kind, tags, _)) in EVENTS.iter().enumerate() {
            let sql = format!(
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                 SELECT {kind}, unhex('{pubkey}'), {n}, unhex('{}'), '', {tags}, '', 0, 'full', 1",
                id(n)
            );
            ch.query(&sql.replace('?', "??")).execute().await.unwrap();
        }
    }
    let mut want: Vec<(String, String, u64, u16, String, String)> = Vec::new();
    for (n, (kind, _, pairs)) in EVENTS.iter().enumerate() {
        let mut add = |name: &str, value: Vec<u8>| {
            want.push((
                name.to_owned(),
                hex::encode_upper(value),
                u64::try_from(n).unwrap(),
                *kind,
                "AB000000".to_owned(),
                id(n)[..8].to_uppercase(),
            ));
        };
        add(".", hex::decode(&pubkey[..16]).unwrap());
        add(":", kind.to_string().into_bytes());
        for (name, value) in *pairs {
            add(name, value.as_bytes().to_vec());
        }
    }
    want.sort();
    let mut got = ch
        .query("SELECT toString(name), hex(value), created_at, kind, hex(pk4), hex(id4) FROM lists FINAL")
        .fetch_all::<(String, String, u64, u16, String, String)>()
        .await
        .unwrap();
    got.sort();
    assert_eq!(got, want);
}
