//! `[rank]` and `[rank.publish]` (docs/spec/config.md#rank, docs/spec/nip85.md#enable): the seeds, the memory bound of
//! the ranking, the NIP-85 secret with its service key, and where the events go.

use super::outward::{findings, key_beside, value};
use super::*;
use crate::config::role::for_role;
use crate::config::{Layout, Service, Split};

/// The first row of the vectors of docs/spec/nip85.md#service-key: the secret, its seed, the hash, the secret of the
/// service key and its npub.
const SECRET: &str = "0000000000000000000000000000000000000000000000000000000000000001";
const SEED: &str = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
const SEED_NPUB: &str = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6";
const SERVICE_SECRET: &str = "03eb542ca5a319804dc753463d1f81f8c7e6f2735237eb606b065f6c263e55e1";
const SERVICE: &str = "npub1yp8md5mpm0nx3vsq6ca9pql567u8l9fzr5x8skjmvwtdv6wtqmwq8zh6vq";
/// Another seed, and the service key of both seeds.
const OTHER: &str = "82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2";
const SERVICE_OF_BOTH: &str = "e9b568f65de3a3e34f688b6d5b349afd51b55dd69f29ef59fe7bc9f232a4ee6e";

/// The file with `tables` below its `[resources]`, and its folder of secrets with `keys`.
pub(super) fn installation(case: &str, tables: &str, keys: &[(&str, &str)]) -> (PathBuf, PathBuf) {
    let path = named(
        &format!("rank-{case}"),
        &format!(
            "[collect]\nrelays = [\"wss://relay.example.com\"]\n[resources]\nmemory = \"6GB\"\n{tables}"
        ),
    );
    let folder = path.with_file_name(format!("rank-{case}-secrets"));
    std::fs::create_dir_all(&folder).unwrap();
    for (name, key) in keys {
        key_beside(&folder.join("x"), name, key);
    }
    (path, folder)
}

/// `[rank]` with `seeds` and `[rank.publish]` turned on with `relays`.
fn publishing(seeds: &[&str], relays: &str) -> String {
    let seeds: Vec<String> = seeds.iter().map(|s| format!("\"{s}\"")).collect();
    format!(
        "[rank]\nseeds = [{}]\n[rank.publish]\nenabled = true\nrelays = [{relays}]\n",
        seeds.join(", ")
    )
}

/// The document of `config check` with the secrets of `folder` and, when `db` is there, its engines, and its text on a
/// terminal.
pub(super) fn checked(
    path: &Path,
    folder: &Path,
    db: Option<&bigbrotr_store::testkit::TempDb>,
) -> (ConfigCheckDoc, String) {
    let env = |name: &str| match name {
        "BIGBROTR_SECRETS_DIR" => Some(folder.display().to_string()),
        "BIGBROTR_POSTGRES_URL" => db.map(|db| db.postgres_url()),
        "BIGBROTR_CLICKHOUSE_URL" => {
            let server = std::env::var("BB_TEST_CLICKHOUSE")
                .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
            db.map(|db| format!("{}/{}", server.trim_end_matches('/'), db.name()))
        }
        _ => None,
    };
    let seeds = Some(Ok(fixture(3_000_000)));
    let doc = crate::config_check(path, seeds, env, &large_machine(), false, &[]);
    let text = text(&doc, true);
    for line in text.lines() {
        assert!(line.chars().count() <= 80, "{line}");
    }
    (doc, text)
}

/// The lines of the block `of`, the heading left out.
pub(super) fn block(text: &str, of: &str) -> Vec<String> {
    let lines = text.lines().skip_while(|l| *l != of).skip(1);
    lines
        .take_while(|l| l.starts_with(' '))
        .map(|l| l.trim_end().to_owned())
        .collect()
}

/// Property: `enabled = true` with no secret file, with no seeds or with no relay, and a seed that is no key, exit 2 with
/// one error each that names what to write, at the line of its value; a secret key among the seeds is refused and never
/// shown; the same seed twice, in both forms, is one. `relays` with `enabled = false` is a warning: a restored file
/// holds exactly that. With no seeds the values say that there is no ranking. Each role refuses what it reads: the census
/// neither the seeds nor the secret. Source of truth: the rows of docs/spec/config.md#errors, and the two forms of one key
/// in NIP-19 (`npub180cvv07…`, the key of fiatjaf in its text).
#[test]
fn rank_publish_errors() {
    let relays = "\"wss://out.example.com\"";
    let on = "[rank.publish]\nenabled = true\nrelays = [\"wss://out.example.com\"]\n";
    let secret = [("nip85_key", SECRET)];
    let cases = [
        (
            "no-secret",
            publishing(&[SEED], relays),
            &[][..],
            "key-file",
            8,
            "bigbrotr key new nip85",
        ),
        (
            "no-seeds",
            on.to_owned(),
            &secret[..],
            "rank-seeds",
            6,
            "write seeds = [\"npub1…\"] in [rank]",
        ),
        (
            "no-relay",
            format!("{}[serve]\nsurfaces = [\"api\"]\n", publishing(&[SEED], "")),
            &secret[..],
            "publish-relays",
            8,
            "write relays = [\"wss://…\"] in [rank.publish], add \"relay\" to surfaces, or enabled = false",
        ),
        (
            "npub1x",
            publishing(&["npub1x"], relays),
            &secret[..],
            "rank-seeds",
            6,
            "seeds[0] = \"npub1x\" is not a public key",
        ),
        (
            "short",
            publishing(&[&SEED[..63]], relays),
            &secret[..],
            "rank-seeds",
            6,
            "64 hex characters",
        ),
        // Above the prime of the field: no point has this x.
        (
            "no-point",
            publishing(&[&"f".repeat(64)], relays),
            &secret[..],
            "rank-seeds",
            6,
            "is not a public key",
        ),
        (
            "event",
            publishing(
                &["note1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqn2l0z3"],
                relays,
            ),
            &secret[..],
            "rank-seeds",
            6,
            "is not a public key",
        ),
        (
            "text",
            "[rank]\nseeds = \"npub1x\"\n".to_owned(),
            &[][..],
            "type",
            6,
            "write a list of keys",
        ),
    ];
    for (case, tables, keys, rule, line, says) in cases {
        let (path, folder) = installation(case, &tables, keys);
        let (doc, text) = checked(&path, &folder, None);
        assert_eq!(doc.exit(), 2, "{case}: {text}");
        let [error] = &doc.errors[..] else {
            panic!("{case}: {:?}", doc.errors);
        };
        assert_eq!(
            (error.rule.as_str(), error.line),
            (rule, Some(line)),
            "{case}: {error:?}"
        );
        assert!(error.message.contains(says), "{case}: {}", error.message);
    }

    let nsec = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
    let (path, folder) = installation("nsec", &publishing(&[nsec], relays), &secret);
    let (doc, text) = checked(&path, &folder, None);
    assert_eq!((doc.exit(), doc.errors[0].rule.as_str()), (2, "secret-key"));
    assert!(!text.contains(&nsec[5..]), "{text}");

    let both = format!("[rank]\nseeds = [\"{SEED_NPUB}\", \"{SEED}\"]\n");
    let (path, folder) = installation("twice", &both, &[]);
    let (doc, text) = checked(&path, &folder, None);
    assert_eq!(doc.exit(), 0, "{text}");
    assert_eq!(doc.rank.unwrap().seeds, 1);

    let off = "[rank.publish]\nenabled = false\nrelays = [\"wss://out.example.com\"]\n";
    let (path, folder) = installation("off", off, &[]);
    let (doc, text) = checked(&path, &folder, None);
    assert_eq!((doc.exit(), doc.warnings.len()), (0, 1), "{text}");
    assert_eq!(doc.warnings[0].rule, "publish-relays");
    assert!(text.contains("  seeds         none: no ranking"), "{text}");
    assert!(!text.contains("\nranking\n"), "{text}");
    let doc = serde_json::to_value(&doc).unwrap();
    assert_eq!(value(&doc, "rank.seeds").unwrap()["origin"], "default");

    let (path, _) = installation("roles", on, &[]);
    let refused =
        |service| for_role(&path, service, today(), Some(Ok(fixture(3_000_000)))).is_err();
    assert!(refused(Service::Maintain));
    assert!(!refused(Service::Census) && !refused(Service::Collect) && !refused(Service::Migrate));
    let (path, _) = installation("roles-need", &publishing(&[SEED], relays), &[]);
    let start = |service| for_role(&path, service, today(), Some(Ok(fixture(3_000_000)))).unwrap();
    let none = |_: &str| Some("/nonexistent".to_owned());
    assert!(start(Service::Maintain).needs.of_role(none).is_err());
    assert!(start(Service::Census).needs.of_role(none).is_ok());

    // Serve reads the whole file and signs with no key: no value of it asks serve for one, though the role that signs
    // with it does not start without it.
    let all = format!(
        "[collect]\nrelays = [\"wss://relay.example.com\"]\nauth = \"on\"\n[census]\nwrite_probe = true\n\
         [resources]\nmemory = \"6GB\"\n{}",
        publishing(&[SEED], relays)
    );
    let path = named("rank-roles-serve", &all);
    let start = |service| for_role(&path, service, today(), Some(Ok(fixture(3_000_000)))).unwrap();
    for signs in [Service::Collect, Service::Census, Service::Maintain] {
        assert!(start(signs).needs.of_role(none).is_err(), "{signs:?}");
    }
    assert!(start(Service::Serve).needs.of_role(none).is_ok());
}

/// Property: with publication on, `config check` prints who signs, with which secret file and service key, the seeds, and
/// where the events go; for a relay that is not the operator's own it warns with the floor set of the last run, and for
/// one whose NIP-11 `pubkey` is the identity key or the contact it does not. The run of a ranking that did not converge
/// gives no floor, and the service key of the last published run is no new key. A record that is not read is said.
/// Source of truth: the block of docs/spec/nip85.md#enable, its first vector (seed, hash, service key), the rows that
/// this test writes, and by hand 81,855 × 604 B = 49 MB.
#[test]
fn rank_publish_check_block() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let identity = SECRET.replace('1', "7");
    let of_identity = crate::key::parse_key(identity.as_bytes())
        .unwrap()
        .0
        .public_key();
    let db = runtime.block_on(async {
        let db = bigbrotr_store::testkit::TempDb::new().await;
        for (host, owner) in [
            ("mine", hex::encode(of_identity.0)),
            ("contact", SEED.to_owned()),
            ("theirs", OTHER.to_owned()),
        ] {
            let facts = format!("{{\"pubkey\":\"{owner}\"}}");
            super::publish::stated(&db, &format!("wss://{host}.example.org"), &facts).await;
        }
        db
    });
    let run = |run: u32, seeds: &str, key: &str, converged: u8, floor: u32| {
        let sql = format!(
            "INSERT INTO rank_runs (run, seeds_hash, algorithm, converged, floor, service_key, ended) \
             VALUES ({run}, unhex('{seeds}'), 1, {converged}, {floor}, unhex('{key}'), now64(3))"
        );
        runtime
            .block_on(db.clickhouse().query(&sql).execute())
            .unwrap();
    };
    let contact = format!("[identity]\ncontact = \"nostr:{SEED_NPUB}\"\n");
    let keys = [("nip85_key", SECRET), ("identity_key", identity.as_str())];
    let own = format!(
        "{contact}{}",
        publishing(
            &[SEED_NPUB],
            "\"wss://mine.example.org\", \"wss://contact.example.org\""
        )
    );
    let (path, folder) = installation("own", &own, &keys);

    let (doc, text) = checked(&path, &folder, Some(&db));
    assert_eq!((doc.exit(), doc.warnings.len()), (0, 0), "{text}");
    // maintain ranks and signs, and the census sends: the build applies each key of the two tables
    for key in ["rank.seeds", "rank.publish.enabled", "rank.publish.relays"] {
        let row = doc.values.iter().find(|v| v.key == key).unwrap();
        assert_eq!((row.set, row.not_applied.as_deref()), (true, None), "{key}");
    }
    let service = format!("  service   {SERVICE}");
    let lines = |new: &str, pushed: &[&str], floor: &str| {
        let mut lines = vec![
            "  effect    maintain signs NIP-85 assertions of the floor set after each run:",
            "            yes",
            "  secret    nip85_key (BIGBROTR_NIP85_KEY_FILE) · mode 0600",
            "  seeds     1 key · sha256 1093…6d96 · algorithm 1",
            &service,
        ];
        lines.extend([new].into_iter().filter(|l| !l.is_empty()));
        lines.extend([
            "  served    the relay interface answers REQ by the service key (access private:",
            "            a token, or NIP-42 with a key of the tokens file and [serve] url)",
        ]);
        lines.extend(pushed);
        lines.push(floor);
        lines.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    let two = ["  pushed    2 relays: wss://mine.example.org, wss://contact.example.org"];
    let unknown = "  floor     not known: no run has converged, or the runs were not read";
    assert_eq!(
        block(&text, "ranking"),
        lines("            (new: no run has one yet)", &two, unknown)
    );

    // Served only: no relay is listed, and nothing is wrong. Without the relay interface the block says so.
    let (path, folder) = installation("served", &publishing(&[SEED_NPUB], ""), &keys);
    let (doc, text) = checked(&path, &folder, Some(&db));
    assert_eq!((doc.exit(), doc.warnings.len()), (0, 0), "{text}");
    let none = ["  pushed    none ([rank.publish] relays is empty)"];
    assert_eq!(
        block(&text, "ranking"),
        lines("            (new: no run has one yet)", &none, unknown)
    );
    let publish = doc.rank.unwrap().publish.unwrap();
    assert_eq!(publish.served.as_deref(), Some("private"));
    let pushed = format!("{own}[serve]\nsurfaces = [\"web\"]\n");
    let (path, folder) = installation("pushed", &pushed, &keys);
    let (doc, text) = checked(&path, &folder, Some(&db));
    assert_eq!(doc.rank.unwrap().publish.unwrap().served, None);
    let no = "  served    no ([serve] surfaces has no \"relay\")";
    assert!(block(&text, "ranking").iter().any(|l| l == no), "{text}");

    // A run with other seeds that was published, then one that stopped at its limit of passes.
    let other_hash = "11".repeat(32);
    run(412, &other_hash, OTHER, 1, 81_855);
    run(413, &other_hash, &"00".repeat(32), 0, 7);
    let theirs = publishing(&[SEED_NPUB], "\"wss://theirs.example.org\"");
    let (path, folder) = installation("theirs", &theirs, &keys);
    let (doc, text) = checked(&path, &folder, Some(&db));
    let pushed = [
        "  pushed    1 relay: wss://theirs.example.org",
        "            first push 81,855 events, about 49 MB (estimate)",
        "            then the daily change set",
    ];
    let floor = "  floor     81,855 keys above the uniform score in run 412";
    let new = "            (new: the seeds differ from run 412)";
    assert_eq!(block(&text, "ranking"), lines(new, &pushed, floor));
    let mut rules: Vec<(&str, Option<u32>)> = doc
        .warnings
        .iter()
        .map(|w| (w.rule.as_str(), w.line))
        .collect();
    rules.sort_unstable();
    assert_eq!(
        rules,
        [("not-own-relay", Some(9)), ("service-key", Some(6))]
    );
    let of = |rule: &str| {
        doc.warnings
            .iter()
            .find(|w| w.rule == rule)
            .unwrap()
            .message
            .clone()
    };
    assert_eq!(
        of("not-own-relay"),
        "[rank.publish] relays[0] = \"wss://theirs.example.org\" is not your own relay (its NIP-11 pubkey is not \
         the identity key or [identity] contact): the floor set of run 412 is 81,855 events; ask its operator first"
    );
    assert!(of("service-key").contains(SERVICE), "{}", of("service-key"));
    assert_eq!(doc.exit(), 0);

    // The same view published: the key is no news, and a relay that no census has read is not known as one's own.
    let hash = "1093b285866046e42dc0893228ccffb4ab8f5162148ca3c20f34eff99bdb6d96";
    run(
        414,
        hash,
        "204fb6d361dbe668b200d63a5083f4d7b87f95221d0c785a5b6396d669cb06dc",
        1,
        90_000,
    );
    let unread = publishing(&[SEED_NPUB], "\"wss://new.example.org\"");
    let (path, folder) = installation("unread", &unread, &keys);
    let (doc, text) = checked(&path, &folder, Some(&db));
    assert!(!text.contains("(new: "), "{text}");
    assert!(
        text.contains("90,000 keys above the uniform score in run 414"),
        "{text}"
    );
    let [warning] = &doc.warnings[..] else {
        panic!("{:?}", doc.warnings);
    };
    assert!(
        warning.message.contains("is not known as your own relay"),
        "{warning:?}"
    );

    // With no engine named, nothing is said to be new; both texts keep every secret.
    let (doc, text) = checked(&path, &folder, None);
    let publish = doc.rank.as_ref().unwrap().publish.as_ref().unwrap();
    assert_eq!(
        (
            publish.service_key.as_str(),
            publish.service_key_new.as_deref()
        ),
        (SERVICE, None)
    );
    let json = serde_json::to_string(&doc).unwrap();
    for secret in [SECRET, SERVICE_SECRET, identity.as_str()] {
        assert!(!text.contains(secret) && !json.contains(secret), "{text}");
    }
    let pipe = super::text(&doc, false);
    assert!(
        pipe.contains(&format!("\nranking service\t{SERVICE}\n")),
        "{pipe}"
    );
}

/// Property: with a seed the bound of the ranking, 1/16 of `memory`, is a part of maintain and once more of serve, beside
/// what the two need, and is in the memory that a fix names; with none each part is as before. All parts together are
/// `memory`, and every service that takes a number from the split takes the same. Source of truth:
/// docs/spec/config.md#shares by hand: 6 GB / 16 = 375 MB; of the 2,383,510,912 B that the needs and twice the bound
/// leave, collect takes what its most for one relay is above its need, and ClickHouse the rest.
#[test]
fn shares_with_rank_bound() {
    let seeded = format!("[rank]\nseeds = [\"{SEED}\"]\n");
    let (path, folder) = installation("bound", &seeded, &[]);
    let (doc, text) = checked(&path, &folder, None);
    let m = doc.memory.as_ref().unwrap();
    assert_eq!(m.rank_bytes, 375_000_000);
    let parts: Vec<(&str, u64)> = m
        .parts
        .iter()
        .map(|p| (p.service.as_str(), p.bytes))
        .collect();
    assert_eq!(
        parts,
        [
            ("clickhouse", 1_342_177_280 + 2_383_510_912 - 281_944_832),
            ("collect", 786_114_304 + 281_944_832),
            ("postgres", 268_435_456),
            ("serve", 268_435_456 + 375_000_000),
            ("census", 134_217_728),
            ("maintain", 67_108_864 + 375_000_000),
        ]
    );
    let lost = 6_000_000_000 - parts.iter().map(|(_, bytes)| bytes).sum::<u64>();
    assert!(lost < 4, "{lost}");
    assert_eq!(doc.rank.as_ref().unwrap().bound_bytes, 375_000_000);
    assert!(
        text.contains("0.44 GB  its jobs, and 0.38 GB for the ranking"),
        "{text}"
    );
    let split = |service| {
        let start = for_role(&path, service, today(), Some(Ok(fixture(3_000_000)))).unwrap();
        start.keys.unwrap().split
    };
    assert_eq!(split(Service::Maintain).maintain, m.bytes("maintain"));
    assert_eq!(split(Service::Serve).serve, m.bytes("serve"));
    assert_eq!(split(Service::Maintain), split(Service::Collect));
    assert_eq!(split(Service::Maintain), split(Service::Migrate));

    let (path, folder) = installation("no-bound", "", &[]);
    let (plain, _) = checked(&path, &folder, None);
    let p = plain.memory.as_ref().unwrap();
    assert_eq!((p.rank_bytes, p.bytes("maintain")), (0, 67_108_864));
    // One relay: collect has its most in both, so ClickHouse gives the bound of the two services.
    assert_eq!(p.bytes("collect"), m.bytes("collect"));
    assert_eq!(
        p.bytes("clickhouse"),
        m.bytes("clickhouse") + 2 * 375_000_000
    );
    // What a fix names holds the bound beside the need of each service, to the last bytes: 8/7 of the need without it.
    let need = |doc: ConfigCheckDoc| doc.collect.unwrap().need_bytes;
    let (with, without) = (need(doc), need(plain));
    assert_eq!(without, 2_866_489_088);
    assert!(with.abs_diff(without * 8 / 7) < 20, "{with} {without}");
}

/// Property (#2774): with a place database the census has room for two editions of a city file beside its checks, in the
/// file of each role that takes a number from the split too, and the smallest memory holds it. Source of truth: the size
/// of the city file DB-IP City Lite of December 2026, 125,263,009 B, and docs/spec/config.md#shares.
#[test]
fn place_databases_have_their_memory() {
    let need = |doc: &ConfigCheckDoc| doc.collect.as_ref().unwrap().need_bytes;
    let (path, folder) = installation("no-places", "", &[]);
    let (plain, _) = checked(&path, &folder, None);
    for key in ["geo_database", "asn_database"] {
        let table = format!("[census]\n{key} = \"geo/file.mmdb\"\n");
        let (path, folder) = installation(key, &table, &[]);
        let (doc, _) = checked(&path, &folder, None);
        let census = doc.memory.as_ref().unwrap().bytes("census");
        assert!(census >= 2 * 125_263_009 + (64 << 20), "{key}: {census}");
        assert_eq!(need(&doc) - need(&plain), census - (128 << 20), "{key}");
        for service in [Service::Collect, Service::Maintain, Service::Migrate] {
            let start = for_role(&path, service, today(), Some(Ok(fixture(3_000_000)))).unwrap();
            assert_eq!(start.keys.unwrap().split.census, census, "{key}");
        }
    }
}

/// Property: at the largest `memory` and need nothing overflows, and a need that no memory holds is none.
#[test]
fn bound_at_the_largest_values() {
    let layout = Layout {
        rank: true,
        tor: true,
        ..Layout::default()
    };
    let split = Split::of(u64::MAX, &layout);
    assert!(split.maintain > u64::MAX / 16 && split.clickhouse > split.collect);
    assert_eq!(layout.holding(0, u64::MAX), None);
}

mod nip85 {
    use super::*;

    /// Property: a `nip85_key` equal to the identity key, the probe key or the key of `key_file`, and a derived service key
    /// equal to one of them, exit 2 with the npub of the key and never a byte of it; four other keys pass. Also a secret
    /// whose number is the negative of another one is the same key: both have one npub. The rule holds with publication
    /// off. Source of truth: the separation rule of docs/spec/security.md#secrets, the secret of the service key in the
    /// vectors (computed apart from the Rust code), and BIP-340: d and n - d have one x-only public key.
    #[test]
    fn key_separation() {
        let on = publishing(&[SEED], "\"wss://out.example.com\"");
        let monitor = "[census.publish]\nenabled = true\nrelays = [\"wss://out.example.com\"]\nvantage = \"\"\n\
                       key_file = \"/run/secrets/monitor_key\"\n";
        let probe = "[census]\nwrite_probe = true\n";
        let all = format!("{on}{probe}{monitor}");
        let [three, five, seven] = ["3", "5", "7"].map(|n| format!("{}{n}", "0".repeat(63)));
        // n - 1, for the secret 1.
        let negative = "fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364140";
        for (case, tables, [identity, monitor, probe, nip85], says) in [
            (
                "identity",
                on.as_str(),
                [SECRET, &three, &five, SECRET],
                Some("the identity key and the NIP-85 secret are"),
            ),
            (
                "off",
                "",
                [SECRET, &three, &five, SECRET],
                Some("the identity key and the NIP-85 secret are"),
            ),
            (
                "negative",
                &on,
                [negative, &three, &five, SECRET],
                Some("the identity key and the NIP-85 secret are"),
            ),
            (
                "probe",
                &all,
                [&three, &five, SECRET, SECRET],
                Some("the probe key and the NIP-85 secret are"),
            ),
            (
                "key-file",
                &all,
                [&three, SECRET, &five, SECRET],
                Some("the key of [census.publish] key_file and the NIP-85"),
            ),
            (
                "derived-identity",
                &on,
                [SERVICE_SECRET, &three, &five, SECRET],
                Some("the identity key and the service key of"),
            ),
            (
                "derived-probe",
                &all,
                [&three, &five, SERVICE_SECRET, SECRET],
                Some("the probe key and the service key of"),
            ),
            (
                "derived-key-file",
                &all,
                [&three, SERVICE_SECRET, &five, SECRET],
                Some("key_file and the service key of"),
            ),
            ("apart", &all, [&three, &five, &seven, SECRET], None),
        ] {
            let keys = [
                ("identity_key", identity),
                ("monitor_key", monitor),
                ("probe_key", probe),
                ("nip85_key", nip85),
            ];
            let (path, folder) = installation(&format!("separate-{case}"), tables, &keys);
            let (doc, text) = checked(&path, &folder, None);
            let json = serde_json::to_value(&doc).unwrap();
            let errors = findings(&json, "errors");
            let Some(says) = says else {
                assert_eq!((doc.exit(), errors.len()), (0, 0), "{case}: {text}");
                continue;
            };
            assert_eq!((doc.exit(), errors.len()), (2, 1), "{case}: {text}");
            assert_eq!(errors[0]["rule"], "key-separation", "{case}");
            let message = errors[0]["message"].as_str().unwrap();
            assert!(
                message.contains(says) && message.contains("npub1"),
                "{case}: {message}"
            );
            assert!(
                message.ends_with("bigbrotr key new nip85"),
                "{case}: {message}"
            );
            for secret in [identity, monitor, probe, nip85] {
                assert!(!json.to_string().contains(secret), "{case}");
            }
        }
    }

    /// Property: other seeds give another service key with the same secret, whatever their order, and the line of the key
    /// says that it is new and why; another secret says so too. Source of truth: the first and the third row of the
    /// vectors of docs/spec/nip85.md#service-key.
    #[test]
    fn seed_change_new_key() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let db = runtime.block_on(bigbrotr_store::testkit::TempDb::new());
        let hash = "1093b285866046e42dc0893228ccffb4ab8f5162148ca3c20f34eff99bdb6d96";
        let key = "204fb6d361dbe668b200d63a5083f4d7b87f95221d0c785a5b6396d669cb06dc";
        let sql = format!(
            "INSERT INTO rank_runs (run, seeds_hash, algorithm, converged, floor, service_key) \
             VALUES (5, unhex('{hash}'), 1, 1, 10, unhex('{key}'))"
        );
        runtime
            .block_on(db.clickhouse().query(&sql).execute())
            .unwrap();
        let of = |case: &str, seeds: &[&str], secret: &str| {
            let tables = publishing(seeds, "\"wss://out.example.com\"");
            let (path, folder) = installation(case, &tables, &[("nip85_key", secret)]);
            let (doc, _) = checked(&path, &folder, Some(&db));
            let publish = doc.rank.unwrap().publish.unwrap();
            (publish.service_key, publish.service_key_new)
        };
        assert_eq!(of("seed-same", &[SEED], SECRET), (SERVICE.to_owned(), None));
        let both = crate::key::npub_text(bigbrotr_core::PubKey(
            hex::decode(SERVICE_OF_BOTH).unwrap().try_into().unwrap(),
        ));
        let new = Some("the seeds differ from run 5".to_owned());
        assert_eq!(
            of("seed-both", &[SEED, OTHER], SECRET),
            (both.clone(), new.clone())
        );
        assert_eq!(of("seed-turned", &[OTHER, SEED], SECRET), (both, new));
        let (_, why) = of("seed-secret", &[SEED], &SECRET.replace('1', "2"));
        assert_eq!(why.as_deref(), Some("nip85_key differs from run 5"));
    }
}

/// Property: a kind 1, 7 or 1984 at `meta` is a note, because the counts of an author read their tags; at `lean`, at
/// `skip` and with the defaults there is none. Source of truth: docs/spec/statistics.md#author-counts.
#[test]
fn kinds_without_tags_do_not_count() {
    let notes = |case: &str, collect: &str| {
        let path = named(
            &format!("rank-meta-{case}"),
            &format!(
                "[collect]\nrelays = [\"wss://relay.example.com\"]\n{collect}[resources]\nmemory = \"6GB\"\n"
            ),
        );
        let (doc, _) = checked(&path, Path::new("/nonexistent"), None);
        assert_eq!(doc.exit(), 0, "{case}");
        let notes = doc.notes.into_iter().filter(|n| n.contains("without tags"));
        notes.collect::<Vec<_>>()
    };
    assert_eq!(notes("default", ""), [""; 0]);
    assert_eq!(
        notes(
            "lean",
            "[collect.kinds]\n\"1\" = \"lean\"\n\"7\" = \"skip\"\n"
        ),
        [""; 0]
    );
    let one = notes("one", "[collect.kinds]\n\"7\" = \"meta\"\n");
    assert!(
        one[0].starts_with("kind 7 is stored without tags"),
        "{one:?}"
    );
    let all = notes("all", "default = \"meta\"\n");
    assert!(
        all[0].starts_with("kinds 1, 7, 1984 are stored without tags"),
        "{all:?}"
    );
}
