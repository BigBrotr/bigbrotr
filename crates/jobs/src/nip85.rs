//! The NIP-85 assertions of the ranking (docs/spec/nip85.md#signing): what the newest converged run changes in the own
//! events of its view, signed with the service key of the view in one PostgreSQL transaction. The position of the job
//! is written in the same one, so a run that stops leaves all of it to the next. The census sends the events
//! (`census::own`), and holds no key of them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::MissingWord;
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::policy::KindPolicy;
use bigbrotr_core::sign::{BadKey, Nip85Secret, Signer, Template, derive_service_key};
use bigbrotr_core::time::Date;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Event, EventId, Kind, PubKey, parse, unix_ms};
use bigbrotr_store::periods::{Of as Read, Periods};
use bigbrotr_store::pg::rows::job::raises;
use bigbrotr_store::pg::rows::own_events::{self, Held, OwnEvent, Publication};
use clickhouse::Row;
use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::Error;
use crate::graph::{View, standing};
use crate::stats::run::{self, Job, Session, pg_failed};
use crate::stats::sql;

/// The job lock of a signing, and the name of its position (`Position`); `restore` writes to it.
const LOCK: &str = "nip85";

const ASSERTION: Kind = Kind(30382);
const DELETION: Kind = Kind(5);
const PROFILE: Kind = Kind(0);
const VANISH: Kind = Kind(62);
/// The address of the kind 0 of a key.
const PROFILE_AT: &str = "0:";
const VANISH_AT: &str = "62:";
/// The `relay` tag of a request to vanish for all of them (NIP-62).
const EVERY_RELAY: &str = "ALL_RELAYS";

/// The keys that are compared and signed at once: their events take 1 MB.
const PART: usize = 1_000;
/// The last events of a view that ended are sent for this long at most (start value).
const ENDED: Duration = Duration::from_secs(7 * 86_400);
/// The kind 0 names at most this many seeds; a longer list is named by its number and its hash.
const NAMED_SEEDS: usize = 20;
/// Constants of the release (docs/spec/nip85.md#kind-0).
const PICTURE: &str = "https://bigbrotr.com/brand/mark.png";
const WEBSITE: &str = "https://bigbrotr.com/nip85/1";

/// The auxiliary bytes of every signature. BIP-340 signs safely without random ones: they are a further shield against
/// who measures the signing host, and here the signatures are made in one batch a day.
const AUX: [u8; 32] = [0; 32];

/// The counts of an assertion, each with the kind that it needs with its tags and the table that the run read it from.
const COUNTS: [(&str, u16, &str); 6] = [
    ("followers", 3, "list_span"),
    ("post_cnt", 1, "author_counts"),
    ("reply_cnt", 1, "author_counts"),
    ("reactions_cnt", 7, "author_counts"),
    ("reports_cnt_recd", 1984, "author_counts"),
    ("reports_cnt_sent", 1984, "author_counts"),
];

/// The counts that this installation cannot make, each with its kind and why.
type Unknown = Vec<(&'static str, u16, MissingWord)>;

/// Who publishes the ranking, and where.
#[derive(Debug)]
pub struct Publishing {
    pub secret: Nip85Secret,
    /// `[rank.publish] relays`; empty: the events are served only.
    pub relays: Vec<RelayUrl>,
    /// The identity key of the installation, which the kind 0 names; `None`: it is not known.
    pub controller: Option<PubKey>,
    /// `[identity] name`.
    pub name: Option<String>,
    /// What this installation keeps of each kind: a count that it cannot make is not signed
    /// (docs/spec/statistics.md#not-known).
    pub kinds: KindPolicy,
}

impl Publishing {
    /// The signer of the view of the runs of `algorithm` from the seeds of `seeds_hash`.
    pub fn signer(&self, algorithm: u16, seeds_hash: &[u8; 32]) -> Result<Signer, BadKey> {
        derive_service_key(&self.secret, algorithm, seeds_hash)
    }
}

/// What a signing did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signed {
    pub run: u32,
    pub assertions: u64,
    pub deletions: u64,
    /// The views that ended.
    pub ended: u64,
}

/// The position of the job.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Position {
    /// The run whose assertions are signed.
    run: Option<u32>,
    /// The `created_at` of the newest event of each service key that ever signed, in hex.
    dates: BTreeMap<String, i64>,
    /// The time of a restore: the host of the backup can have signed other events up to it.
    after: i64,
}

impl Position {
    /// The `created_at` of the events that `key` signs at a run whose cut ended at `cut_s`: later than each event that
    /// a relay can hold of the key, because of two events of one address it keeps the later one, and because it takes
    /// none from before a kind 62 of the key.
    fn date(&self, key: PubKey, cut_s: i64) -> i64 {
        let last = self.dates.get(&hex::encode(key.0)).copied().unwrap_or(0);
        cut_s.max(last + 1).max(self.after + 1)
    }
}

/// A row of `nip85_run.sql`.
#[derive(Clone, Debug, Row, Deserialize)]
struct Of {
    as_of: u16,
    seeds: Vec<[u8; 32]>,
    seeds_hash: [u8; 32],
    algorithm: u16,
    nodes: u32,
    listed: u32,
    dangling: u32,
    edges: u64,
    floor: u32,
    /// When the run began to read, in Unix milliseconds.
    started_ms: i64,
}

impl Of {
    /// The first second after the cut.
    fn cut_s(&self) -> i64 {
        (i64::from(self.as_of) + 1) * 86_400
    }
}

/// A row of `nip85_floor.sql`.
#[derive(Clone, Debug, Row, Deserialize)]
struct Key {
    pubkey: [u8; 32],
    rank: u8,
    followers: u32,
    /// `u64::MAX`: no stored event.
    first_ca: u64,
    posts: u64,
    replies: u64,
    reactions_recd: u64,
    reports_recd: u64,
    reports_sent: u64,
}

/// A row of `nip85_view.sql`.
#[derive(Clone, Debug, Row, Deserialize)]
struct ViewOf {
    algorithm: u16,
    seeds_hash: [u8; 32],
}

/// The view that `service_key` signed for.
async fn view_of(job: Job<'_>, service_key: PubKey) -> Result<Option<ViewOf>, Error> {
    const FILE: &str = "nip85_view";
    let params = [("service_key", hex::encode(service_key.0).into())];
    let views: Vec<ViewOf> = run::read(job, sql::load(FILE)?, &params, FILE).await?;
    Ok(views.into_iter().next())
}

/// The run whose assertions wait to be signed: the one in force, when it is one of `view` as it publishes now and newer
/// than the last one signed. An older one is in force again while the keys of the newest are gone.
pub async fn due(job: Job<'_>, session: &Session, view: &View) -> Result<Option<u32>, Error> {
    let Some(key) = view.service_key() else {
        return Ok(None);
    };
    let run = standing(job, session).await?.in_force;
    let run = run.filter(|run| run.service_key == key.0);
    let signed = position(session).await?.run;
    Ok(run
        .map(|run| run.run)
        .filter(|run| signed.is_none_or(|signed| *run > signed)))
}

/// Signs what the run that waits changes (`due`). `None`: no run waits, another
/// process signs, or the events would have a date after `now`, by a clock that was set back.
pub async fn sign(
    job: Job<'_>,
    session: &mut Session,
    view: &View,
    now: SystemTime,
) -> Result<Option<Signed>, Error> {
    let Some(to) = &view.publish else {
        return Ok(None);
    };
    if !session.try_lock(LOCK).await? {
        return Ok(None);
    }
    let signed = match due(job, session, view).await? {
        Some(run) => signed(job, session, run, to, now).await?,
        None => None,
    };
    session.unlock(LOCK).await?;
    Ok(signed)
}

async fn signed(
    job: Job<'_>,
    session: &mut Session,
    run: u32,
    to: &Publishing,
    now: SystemTime,
) -> Result<Option<Signed>, Error> {
    const FILE: &str = "nip85_run";
    const FLOOR: &str = "nip85_floor";
    let params = [("run", run.into())];
    let of: Vec<Of> = run::read(job, sql::load(FILE)?, &params, FILE).await?;
    let of = of.into_iter().next().ok_or(Error::GraphChanged)?;
    let signer = to
        .signer(of.algorithm, &of.seeds_hash)
        .map_err(|BadKey| Error::NoServiceKey)?;
    let key = signer.public_key();
    let mut position = position(session).await?;
    let at = position.date(key, of.cut_s());
    if at > unix_ms(now).div_euclid(1_000) {
        return Ok(None);
    }
    let unknown = unknown(job, session, &to.kinds, of.started_ms).await?;
    // The wait for the go-ahead of the governor is in it, so no transaction waits. The signing is one step.
    let (_turn, mut rows) = run::stream::<Key>(job, sql::load(FLOOR)?, &params, FLOOR).await?;
    let began = session.pg.transaction().await;
    let tx = began.map_err(pg_failed("begin the signing of a run"))?;
    let mut out = Signing {
        tx: &tx,
        signer: &signer,
        at,
        after: position.after,
        relays: to.relays.iter().map(|r| r.as_str().to_owned()).collect(),
    };
    let mut signed = Signed {
        run,
        ..Signed::default()
    };
    let mut floor = Vec::new();
    let mut open = true;
    while open {
        let mut part = Vec::with_capacity(PART);
        while part.len() < PART && open {
            let row = rows.next().await.map_err(run::failed(FLOOR))?;
            open = row.is_some();
            part.extend(row);
        }
        floor.extend(part.iter().map(|row| row.pubkey));
        let part = part.iter().map(|row| (row.pubkey, tags(row, &unknown)));
        signed.assertions += out.changed(part.collect()).await?;
    }
    // The rows of a run go when two newer ones converged: a floor set with a gap would delete the keys of the gap.
    if floor.len() != usize::try_from(of.floor).unwrap_or(usize::MAX) {
        return Err(Error::GraphChanged);
    }
    signed.deletions = out.left(&floor).await?;
    let profile = profile(&of, to, &unknown);
    out.put(vec![(PROFILE_AT.to_owned(), PROFILE, profile.0, profile.1)])
        .await?;
    position.dates.insert(hex::encode(key.0), at);
    for old in own_events::signing_keys(&tx, Publication::Nip85).await? {
        if old == key.0 {
            continue;
        }
        let (old, new) = (PubKey(old), key);
        // Another secret gives other keys: the old view has nobody who can say its end.
        let signer = view_of(job, old).await?;
        let signer = signer.and_then(|of| to.signer(of.algorithm, &of.seeds_hash).ok());
        let signer = signer.filter(|signer| signer.public_key() == old);
        let at = position.date(old, of.cut_s());
        let last = end(
            &tx,
            old,
            new,
            Date::from_days(of.as_of.into()),
            signer.as_ref(),
            at,
            to,
            now,
        )
        .await?;
        if let Some(last) = last {
            position.dates.insert(hex::encode(old.0), last);
        }
        signed.ended += 1;
    }
    position.run = Some(run);
    let written = serde_json::to_value(&position).map_err(Error::Json)?;
    run::set_position(&tx, LOCK, &written).await?;
    let ended = tx.commit().await;
    ended.map_err(pg_failed("end the signing of a run"))?;
    Ok(Some(signed))
}

/// The counts that the run that began at `started_ms` could not make with `kinds`.
async fn unknown(
    job: Job<'_>,
    session: &Session,
    kinds: &KindPolicy,
    started_ms: i64,
) -> Result<Unknown, Error> {
    // the statement names the tables for a reader of any database
    let sql = Periods::SQL.replace("bigbrotr.", "");
    let mut periods = Periods::of(run::rows(job, &sql, &[], "nip85.levels").await?);
    if let Some((of, runs)) = periods.undecided(kinds) {
        periods = periods.raised(raises(&session.pg, &of, &runs).await?);
    }
    let counts = COUNTS.into_iter().filter_map(|(name, kind, table)| {
        let known = periods.known(kinds, kind, Read::TableAt(table, started_ms));
        Some((name, kind, known.err()?))
    });
    Ok(counts.collect())
}

async fn position(session: &Session) -> Result<Position, Error> {
    let position = session.position(LOCK).await?;
    let position = position.map(serde_json::from_value).transpose();
    Ok(position.map_err(Error::Json)?.unwrap_or_default())
}

/// The events of one signing.
struct Signing<'a, C> {
    tx: &'a C,
    signer: &'a Signer,
    /// The `created_at` of each of them.
    at: i64,
    /// `Position::after`.
    after: i64,
    relays: Vec<String>,
}

impl<C: GenericClient> Signing<'_, C> {
    /// Signs the assertion of each key of `part` whose stored event does not hold exactly its tags. Returns their
    /// number.
    async fn changed(&mut self, part: Vec<([u8; 32], Vec<Vec<String>>)>) -> Result<u64, Error> {
        let addrs: Vec<String> = part.iter().map(|(key, _)| assertion_at(key)).collect();
        let key = self.signer.public_key();
        let held = own_events::held(self.tx, &key.0, &addrs).await?;
        let new = addrs.into_iter().zip(part).filter_map(|(addr, (_, tags))| {
            let stored = held.get(&addr).filter(|held| held.created_at > self.after);
            let same = stored.is_some_and(|held| is(held, key, ASSERTION, &tags));
            (!same).then(|| (addr, ASSERTION, tags, String::new()))
        });
        self.put(new.collect()).await
    }

    /// Signs the deletion of each stored assertion of a key that is not in `floor`, which is in byte order. Returns their
    /// number.
    async fn left(&mut self, floor: &[[u8; 32]]) -> Result<u64, Error> {
        let key = self.signer.public_key();
        let mut left = Vec::new();
        for kind in [ASSERTION, DELETION] {
            let stored = own_events::times(self.tx, &key.0, i32::from(kind.0)).await?;
            // A deletion stands. After a restore a relay can hold a later assertion than it, and takes it again.
            left.extend(stored.into_iter().filter_map(|(addr, at)| {
                let said = kind == DELETION && at > self.after;
                let subject = subject(&addr).filter(|key| floor.binary_search(key).is_err());
                subject.filter(|_| !said)
            }));
        }
        let service = hex::encode(key.0);
        let mut said = 0;
        for part in left.chunks(PART) {
            let part = part.iter().map(|subject| {
                let addr = assertion_at(subject);
                let a = format!("{}:{service}:{}", ASSERTION.0, hex::encode(subject));
                let tags = vec![tag(["a", &a]), tag(["k", &ASSERTION.0.to_string()])];
                (addr, DELETION, tags, String::new())
            });
            said += self.put(part.collect()).await?;
        }
        Ok(said)
    }

    /// Signs `events`, each an address, a kind, tags and a content, and puts them with their sends.
    async fn put(
        &mut self,
        events: Vec<(String, Kind, Vec<Vec<String>>, String)>,
    ) -> Result<u64, Error> {
        if events.is_empty() {
            return Ok(0);
        }
        let made: Vec<OwnEvent> = events
            .into_iter()
            .map(|(addr, kind, tags, content)| {
                own(self.signer, self.at, (kind, tags, content), addr, None)
            })
            .collect();
        Ok(own_events::put_all(self.tx, &made, &self.relays).await?)
    }
}

/// The last word of the view of `old`, which `new` follows: its events go, and its key asks every relay to drop them too,
/// by a kind 62 at `at`, and says in its kind 0, one second later, who publishes now. Without `signer` the events only go.
/// Returns the date of the kind 0.
#[expect(
    clippy::too_many_arguments,
    reason = "the facts of one end, for one caller"
)]
async fn end(
    tx: &impl GenericClient,
    old: PubKey,
    new: PubKey,
    cut: Date,
    signer: Option<&Signer>,
    at: i64,
    to: &Publishing,
    now: SystemTime,
) -> Result<Option<i64>, Error> {
    let last = own_events::read(tx, &old.0, PROFILE_AT).await?;
    own_events::delete_keys(tx, &[old.0]).await?;
    let Some(signer) = signer else {
        return Ok(None);
    };
    let until = Some(now + ENDED);
    // for every relay, and so with no URL of one: a listed URL can hold a secret path
    let vanish = (VANISH, vec![tag(["relay", EVERY_RELAY])], String::new());
    let vanish = own(signer, at, vanish, VANISH_AT.to_owned(), until);
    let last = last.and_then(|last| parse(&last.event).ok());
    let (tags, content) = last.map_or_else(Default::default, |last| {
        (last.event.tags, last.event.content)
    });
    let event = (PROFILE, tags, ended(&content, cut, new)?);
    let last = own(signer, at + 1, event, PROFILE_AT.to_owned(), until);
    let relays: Vec<String> = to.relays.iter().map(|r| r.as_str().to_owned()).collect();
    // with no relay to ask, the word alone
    let said = match relays.is_empty() {
        true => vec![last],
        false => vec![vanish, last],
    };
    own_events::put_all(tx, &said, &relays).await?;
    Ok(Some(at + 1))
}

fn own(
    signer: &Signer,
    at: i64,
    (kind, tags, content): (Kind, Vec<Vec<String>>, String),
    addr: String,
    send_until: Option<SystemTime>,
) -> OwnEvent {
    let event = Template {
        created_at: at.unsigned_abs(),
        kind,
        tags,
        content,
    };
    let event = signer.sign(event, AUX);
    OwnEvent::of(Publication::Nip85, &event, addr, send_until)
}

/// Whether the stored event `held` of `key` is of `kind`, with exactly `tags` and no content.
fn is(held: &Held, key: PubKey, kind: Kind, tags: &[Vec<String>]) -> bool {
    let event = Event {
        id: EventId(held.id),
        pubkey: key,
        created_at: held.created_at.unsigned_abs(),
        kind,
        tags: tags.to_vec(),
        content: String::new(),
        sig: [0; 64],
    };
    event.computed_id() == event.id
}

/// The address of the assertion of `key`, which its deletion takes over.
fn assertion_at(key: &[u8; 32]) -> String {
    format!("{}:{}", ASSERTION.0, hex::encode(key))
}

/// The key that the address of an assertion names.
fn subject(addr: &str) -> Option<[u8; 32]> {
    let (_, key) = addr.split_once(':')?;
    hex::decode(key).ok()?.try_into().ok()
}

fn tag<const N: usize>(tag: [&str; N]) -> Vec<String> {
    tag.map(str::to_owned).to_vec()
}

/// The tags of the assertion of one key (docs/spec/nip85.md#events), with none for a count of `unknown`.
fn tags(key: &Key, unknown: &Unknown) -> Vec<Vec<String>> {
    let is_known = |name: &str| !unknown.iter().any(|(of, ..)| *of == name);
    let mut tags = vec![
        tag(["d", &hex::encode(key.pubkey)]),
        tag(["rank", &key.rank.to_string()]),
    ];
    if is_known("followers") {
        tags.push(tag(["followers", &key.followers.to_string()]));
    }
    if key.first_ca != u64::MAX {
        tags.push(tag(["first_created_at", &key.first_ca.to_string()]));
    }
    let counts = [
        ("post_cnt", key.posts),
        ("reply_cnt", key.replies),
        ("reactions_cnt", key.reactions_recd),
        ("reports_cnt_recd", key.reports_recd),
        ("reports_cnt_sent", key.reports_sent),
    ];
    let counts = counts.into_iter().filter(|(name, _)| is_known(name));
    tags.extend(counts.map(|(name, count)| tag([name, &count.to_string()])));
    tags
}

/// The content of a kind 0 (docs/spec/nip85.md#kind-0).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Profile {
    name: String,
    about: String,
    picture: String,
    website: String,
}

/// ` Not counted here: reports_cnt_recd and reports_cnt_sent (kind 1984 is not collected).`; empty with none.
fn not_counted(unknown: &Unknown) -> String {
    let of_kind = unknown.chunk_by(|a, b| a.1 == b.1);
    let of_kind = of_kind.filter_map(|counts| {
        let names: Vec<&str> = counts.iter().map(|(name, ..)| *name).collect();
        let why = match counts.first()? {
            (_, kind, MissingWord::NotCollected) => format!("kind {kind} is not collected"),
            (_, kind, _) => format!("events of kind {kind} are stored without their tags"),
        };
        Some(format!("{} ({why})", names.join(" and ")))
    });
    match of_kind.collect::<Vec<_>>().join(", ") {
        list if list.is_empty() => list,
        list => format!(" Not counted here: {list}."),
    }
}

/// The tags and the content of the kind 0 of the view of `run`: every fact that a reader needs to cite an assertion, and
/// the counts that no assertion has.
fn profile(run: &Of, to: &Publishing, unknown: &Unknown) -> (Vec<Vec<String>>, String) {
    let hash = hex::encode(run.seeds_hash);
    let day = Date::from_days(run.as_of.into());
    let until = Date::from_days(i64::from(run.as_of) + 1);
    let named = run.seeds.len() <= NAMED_SEEDS;
    let seeds: Vec<PubKey> = run.seeds.iter().map(|seed| PubKey(*seed)).collect();
    let npub = |key: &PubKey| nip19::encode(&Input::Author(*key));
    let mut about = String::from("NIP-85 assertions published by one BigBrotr installation. ");
    let name = to.name.as_ref();
    let name = name.map_or(String::new(), |name| format!("[identity] name: {name}"));
    about += &match (&to.controller, name.is_empty()) {
        (Some(key), true) => format!(
            "Controlled by {} (the installation's identity key). ",
            npub(key)
        ),
        (Some(key), false) => format!(
            "Controlled by {} (the installation's identity key; {name}). ",
            npub(key)
        ),
        (None, true) => String::new(),
        (None, false) => format!("Controlled by its operator ({name}). "),
    };
    let list = match seeds.iter().map(npub).collect::<Vec<_>>().join(", ") {
        list if named => format!(": {list}"),
        _ => String::new(),
    };
    let keys = if seeds.len() == 1 { "key" } else { "keys" };
    let _ = write!(
        about,
        "Algorithm {}: personalized PageRank, alpha 0.85, over the kind 3 follow lists that this installation stored, \
         from {} seed {keys} (seeds sha256 {hash}{list}). Cut: kind 3 versions with created_at before {until}T00:00:00Z \
         and stored by insert day {day}. Graph: {} nodes, {} with a stored list, {} with no out-edge (their mass returns \
         to the seeds), {} edges. rank: 0 at or below 1/n, 100 at the largest score of the run, floor(100 × ln(n × score) \
         / ln(n × largest score)) between. Floor: the {} keys above 1/n have an assertion; absent means below this floor \
         from these seeds, or not in the stored graph. Tags: rank is an opinion from these seeds; followers = authors \
         whose stored kind 3 at the cut lists the key; first_created_at = smallest created_at of stored events, \
         kinds {} and those of one-time keys left out (self-declared); post_cnt = stored kind 1 with no e tag but those marked mention; reply_cnt = the other stored \
         kind 1; reactions_cnt = stored kind 7 of others received (last p tag); reports_cnt_recd and reports_cnt_sent = \
         stored kind 1984 of others naming the key, and those by it. A count that this installation cannot make has no tag.{} \
         Counts are of this record only, at the cut. Not a measure of trust or reputation.",
        run.algorithm,
        seeds.len(),
        run.nodes,
        run.listed,
        run.dangling,
        run.edges,
        run.floor,
        RESTRICTED.map(|kind| kind.0.to_string()).join(", "),
        not_counted(unknown),
    );
    let mut tags = vec![
        tag(["algorithm", &run.algorithm.to_string()]),
        tag(["seeds_hash", &hash]),
    ];
    if named {
        tags.extend(seeds.iter().map(|seed| tag(["seed", &hex::encode(seed.0)])));
    }
    tags.extend([
        tag(["as_of", &run.cut_s().to_string()]),
        tag(["ins_day", &day.to_string()]),
        tag(["nodes", &run.nodes.to_string()]),
        tag(["edges", &run.edges.to_string()]),
        tag(["floor", &run.floor.to_string()]),
    ]);
    let word = |word: &MissingWord| serde_json::json!(word);
    tags.extend(
        unknown
            .iter()
            .map(|(name, _, why)| tag(["missing", name, word(why).as_str().unwrap_or_default()])),
    );
    tags.extend(
        to.controller
            .map(|key| tag(["controller", &hex::encode(key.0)])),
    );
    let profile = Profile {
        name: format!("BigBrotr rank · seeds {}", &hash[..8]),
        about,
        picture: PICTURE.to_owned(),
        website: WEBSITE.to_owned(),
    };
    (tags, serde_json::json!(profile).to_string())
}

/// The content of the last kind 0 of a view, from the one before it.
fn ended(content: &str, cut: Date, new: PubKey) -> Result<String, Error> {
    let mut profile: Profile = serde_json::from_str(content).unwrap_or_default();
    profile.name = format!("{} (ended)", profile.name).trim_start().to_owned();
    profile.about = format!(
        "This view ended at {cut}. This installation now publishes as {}. {}",
        nip19::encode(&Input::Author(new)),
        profile.about
    );
    serde_json::to_string(&profile).map_err(Error::Json)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use bigbrotr_core::Level;
    use bigbrotr_core::sign::seeds_hash;
    use bigbrotr_core::verify;

    /// docs/spec/nip85.md, whose examples the tests build again.
    const SPEC: &str = include_str!("../../../docs/spec/nip85.md");

    /// The lines of the fence of `SPEC` that starts with `first`.
    fn example(first: &str) -> &'static str {
        let from = SPEC.find(first).unwrap();
        let end = SPEC[from..].find("```").unwrap();
        SPEC[from..from + end].trim_end()
    }

    fn hex32(text: &str) -> [u8; 32] {
        hex::decode(text).unwrap().try_into().unwrap()
    }

    // nip85::event_vector. Property: the assertion of the example of docs/spec/nip85.md#events, signed with the fourth
    // derivation vector, has the bytes of the example but its signature, which verifies. Source of truth: the example.
    #[test]
    fn event_vector() {
        let given = parse(example("{\"id\":\"6bb08f90").as_bytes())
            .unwrap()
            .event;
        let to = Publishing {
            secret: Nip85Secret::from_bytes(hex32(
                "7f4c11e9a0b5d2c3e4f5061728394a5b6c7d8e9fa0b1c2d3e4f5061728394a5b",
            )),
            relays: Vec::new(),
            controller: None,
            name: None,
            kinds: KindPolicy::new(&[], Level::Full).unwrap(),
        };
        let seeds = [
            "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d",
            "82341f882b6eabcd2ba7f1ef90aad961cf074af15b9ef44a09f9d2a8fbfbe6a2",
        ];
        let signer = to.signer(1, &seeds_hash(&seeds.map(|seed| PubKey(hex32(seed)))));
        let key = Key {
            pubkey: hex32(seeds[0]),
            rank: 23,
            followers: 86_415,
            first_ca: 1_600_012_345,
            posts: 2_345,
            replies: 345,
            reactions_recd: 12_345,
            reports_recd: 4,
            reports_sent: 0,
        };
        let own = own(
            &signer.unwrap(),
            1_796_860_800,
            (ASSERTION, tags(&key, &Vec::new()), String::new()),
            assertion_at(&key.pubkey),
            None,
        );
        let event = parse(&own.event).unwrap().event;
        verify::signature(&event.id, &event.pubkey, &event.sig).unwrap();
        assert_eq!(
            Event {
                sig: given.sig,
                ..event
            },
            given
        );
        assert!(hex::encode(own.id).starts_with("6bb08f90"));
    }

    // Property (nip85::kind0_and_new_view, the text): the content of the kind 0 of a run is the example of
    // docs/spec/nip85.md#kind-0, field by field. Source of truth: the example.
    #[test]
    fn profile_equals_the_example() {
        let given: Profile =
            serde_json::from_str(example("{\n  \"name\": \"BigBrotr rank")).unwrap();
        let mut keys = given.about.split(|c: char| !c.is_ascii_alphanumeric());
        let mut keys = keys.by_ref().filter(|word| word.starts_with("npub1"));
        let mut key = || match nip19::decode(keys.next()?).unwrap() {
            Input::Author(key) => Some(key),
            other => panic!("{other:?}"),
        };
        let controller = key();
        let seeds: Vec<PubKey> = std::iter::from_fn(key).collect();
        let run = Of {
            as_of: 20_796,
            seeds_hash: seeds_hash(&seeds),
            seeds: seeds.iter().map(|seed| seed.0).collect(),
            algorithm: 1,
            nodes: 6_728_225,
            listed: 6_420_574,
            dangling: 527_115,
            edges: 50_676_898,
            floor: 81_855,
            started_ms: 0,
        };
        let to = Publishing {
            secret: Nip85Secret::from_bytes([1; 32]),
            relays: Vec::new(),
            controller,
            name: Some("Example Observatory".to_owned()),
            kinds: KindPolicy::new(&[], Level::Full).unwrap(),
        };
        let made: Profile = serde_json::from_str(&profile(&run, &to, &Vec::new()).1).unwrap();
        assert_eq!(made.about, given.about);
        assert_eq!(
            (made.name, made.picture, made.website),
            (given.name, given.picture, given.website)
        );
    }

    // Property (nip85::a_count_that_cannot_be_made): a count of a kind that is stored without its tags, or not collected,
    // has no tag, also where its number is 0 or another one; every other tag stays, and the kind 0 names each count that
    // is not there and why, in its text and in a tag. Source of truth: docs/spec/statistics.md#not-known.
    #[test]
    fn a_count_that_cannot_be_made() {
        let key = Key {
            pubkey: [7; 32],
            rank: 23,
            followers: 5,
            first_ca: u64::MAX,
            posts: 2,
            replies: 1,
            reactions_recd: 0,
            reports_recd: 4,
            reports_sent: 0,
        };
        let names = |unknown: &Unknown| -> Vec<String> {
            let tags = tags(&key, unknown).into_iter();
            tags.map(|tag| tag[0].clone()).collect()
        };
        let unknown = vec![
            ("reactions_cnt", 7, MissingWord::NotMeasured),
            ("reports_cnt_recd", 1984, MissingWord::NotCollected),
            ("reports_cnt_sent", 1984, MissingWord::NotCollected),
        ];
        let of_all = ["d", "rank", "followers", "post_cnt", "reply_cnt"];
        assert_eq!(names(&unknown), of_all);
        let counts = ["reactions_cnt", "reports_cnt_recd", "reports_cnt_sent"];
        assert_eq!(names(&Vec::new()), [&of_all[..], &counts[..]].concat());
        assert_eq!(
            names(&vec![("followers", 3, MissingWord::NotMeasured)])[..3],
            ["d", "rank", "post_cnt"]
        );
        assert_eq!(not_counted(&Vec::new()), "");
        assert_eq!(
            not_counted(&unknown),
            " Not counted here: reactions_cnt (events of kind 7 are stored without their tags), reports_cnt_recd and \
             reports_cnt_sent (kind 1984 is not collected)."
        );
    }
}
