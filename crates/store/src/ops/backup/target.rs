//! The backup target: a `file://` folder that ClickHouse sees as the disk `backups`, or an `s3://` bucket that it reaches
//! through the named collection `bb_backup` (docs/spec/deploy.md#backup). ClickHouse writes the pieces; this process
//! writes the PostgreSQL copies, the config files and the manifest, lists and deletes. Paths are relative to the target
//! and use `/`.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::header::RANGE;
use hyper::{Method, Request, StatusCode};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use rusty_s3::actions::{ListObjectsV2, ListObjectsV2Response};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use tokio::io::AsyncReadExt as _;

use crate::Error;

/// Where `config env` mounts the folder of a `file://` target in `clickhouse`, `maintain` and `cli`, and where the disk
/// `backups` of ClickHouse points.
pub const FILE_MOUNT: &str = "/backups";

/// The named collection that holds the S3 credentials; every `BACKUP` and `RESTORE` names it.
pub const COLLECTION: &str = "bb_backup";

/// The three keys of the collection; the write deletes every other key.
const KEYS: [&str; 3] = ["url", "access_key_id", "secret_access_key"];

/// A signed request is valid this long; the request goes at once.
const SIGNED_FOR: Duration = Duration::from_secs(3_600);

/// One request to the target, its body included, ends within this time.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// A file that is read as it comes has no bytes for this long (start value): the connection is gone, and the read goes
/// on over a new one.
const STALL: Duration = Duration::from_secs(15);
/// The wait after the first request that failed (start value), twice as long after each one up to `PAUSE_MAX`: 12 tries
/// ask for half a minute and 120 for ten, as ClickHouse does.
const PAUSE: Duration = Duration::from_millis(100);
const PAUSE_MAX: Duration = Duration::from_secs(5);

/// How many files are read at once: a bucket answers each request late and many together, and a disk that turns reads
/// one file at a time best.
const BUCKET_READS: usize = 8;

/// How often a `BACKUP`, and a `RESTORE` of `restore`, asks an S3 target that does not answer (start value), in place of
/// the 1,000 times of ClickHouse: ten minutes at a refused connection, not 83. A run that ends starts again from zero, and
/// the first copy of a large record takes days, so a short break of the network does not end it.
pub const BACKUP_TRIES: u32 = 120;
/// The same of a `RESTORE` of `backup verify` (start value): half a minute (measured on 26.8.73.10). A verify that ends
/// loses no proof, and the next one goes on. A `restore` starts again at zero, so it asks as often as a `BACKUP`.
pub(super) const VERIFY_TRIES: u32 = 12;

/// Whether `e`, of a `BACKUP` or a `RESTORE`, is what the target answered, or that it did not (499, `S3_ERROR`). Any other
/// error is of ClickHouse.
pub(in crate::ops) fn of_target(e: &clickhouse::error::Error) -> bool {
    matches!(e, clickhouse::error::Error::BadResponse(text) if text.starts_with("Code: 499."))
}

const FIX_TARGET: &str = "check BIGBROTR_BACKUP_URL in .env and secrets/backup_credentials";

/// What `BIGBROTR_BACKUP_URL` names, read by the rules of the target and with no credential: those rules give a user,
/// a password and any other query key no place, so its text can be shown and hashed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// `file://<folder>`, an absolute folder of the host.
    File { folder: String },
    /// `s3://<bucket>[/<prefix>][?endpoint=<http(s)://host[:port]>&region=<region>]`; with no endpoint it is AWS S3 at
    /// `https://s3.<region>.amazonaws.com`, region `us-east-1` by default.
    S3 {
        bucket: String,
        /// Without a `/` at its ends; empty for the whole bucket.
        prefix: String,
        endpoint: ::url::Url,
        region: String,
    },
}

impl Address {
    /// The kind of the target in `status` and `doctor`.
    pub fn kind(&self) -> &'static str {
        match self {
            Address::File { .. } => "file",
            Address::S3 { .. } => "s3",
        }
    }

    /// `url`: the value of `BIGBROTR_BACKUP_URL`. Every error is a refusal that names the rule, never the value.
    pub fn parse(url: &str) -> Result<Address, Error> {
        if let Some(folder) = url.strip_prefix("file://") {
            if !folder.starts_with('/') || folder.len() < 2 {
                return Err(refused(
                    "BIGBROTR_BACKUP_URL: a file:// target names an absolute folder, file:///mnt/usb/backups",
                ));
            }
            return Ok(Address::File {
                folder: folder.to_owned(),
            });
        }
        let Some(rest) = url.strip_prefix("s3://") else {
            return Err(refused(
                "BIGBROTR_BACKUP_URL is neither file:///<folder> nor s3://<bucket>/<prefix>",
            ));
        };
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let (bucket, prefix) = path.split_once('/').unwrap_or((path, ""));
        let prefix = prefix.trim_matches('/');
        let bucket_ok = (3..=63).contains(&bucket.len())
            && bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.');
        if !bucket_ok {
            return Err(refused(
                "BIGBROTR_BACKUP_URL: the bucket name is 3 to 63 of a-z, 0-9, '-' and '.'",
            ));
        }
        if !prefix.is_empty() && !prefix.split('/').all(safe_segment) {
            return Err(refused(
                "BIGBROTR_BACKUP_URL: each folder of the prefix is A-Z, a-z, 0-9, '-', '_' and '.'",
            ));
        }
        let mut endpoint = None;
        let mut region = "us-east-1".to_owned();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            match pair.split_once('=') {
                Some(("endpoint", v)) => endpoint = Some(v.to_owned()),
                Some(("region", v)) if !v.is_empty() => v.clone_into(&mut region),
                _ => {
                    return Err(refused(
                        "BIGBROTR_BACKUP_URL: the query of an s3:// target holds only endpoint= and region=",
                    ));
                }
            }
        }
        let endpoint = endpoint.unwrap_or_else(|| format!("https://s3.{region}.amazonaws.com"));
        let endpoint = ::url::Url::parse(&endpoint).ok().filter(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.path() == "/"
        });
        let Some(endpoint) = endpoint else {
            return Err(refused(
                "BIGBROTR_BACKUP_URL: endpoint= is http(s)://<host>[:<port>], with no user, path or query",
            ));
        };
        Ok(Address::S3 {
            bucket: bucket.to_owned(),
            prefix: prefix.to_owned(),
            endpoint,
            region,
        })
    }

    /// `s3://bucket/prefix` or `file:///folder`: the form that a document prints.
    fn shown(&self) -> String {
        match self {
            Address::File { folder } => format!("file://{folder}"),
            Address::S3 { bucket, prefix, .. } if prefix.is_empty() => format!("s3://{bucket}"),
            Address::S3 { bucket, prefix, .. } => format!("s3://{bucket}/{prefix}"),
        }
    }
}

/// The whole target in one form, so two lines that name one place have one text.
impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.shown())?;
        match self {
            Address::File { .. } => Ok(()),
            Address::S3 {
                endpoint, region, ..
            } => write!(f, "?endpoint={endpoint}&region={region}"),
        }
    }
}

#[derive(Clone)]
pub enum Target {
    File { root: PathBuf, url: String },
    S3(Box<S3>),
}

/// What a read of one whole file gave.
pub(super) enum Found<W> {
    /// Every byte went into it.
    Read(W),
    Gone,
    /// The disk does not give its bytes.
    Unreadable(String),
}

#[derive(Clone)]
pub struct S3 {
    bucket: Bucket,
    credentials: Credentials,
    /// The folder of this target in the bucket: empty, or ending in `/`.
    prefix: String,
    /// `s3://bucket/prefix`, without the query: the form that a document prints.
    shown: String,
    /// The named collection that the write fills and every `BACKUP` and `RESTORE` names: `COLLECTION`, or the
    /// collection of a test step that needs another content (`Target::in_collection`).
    collection: String,
    /// How often a request is sent before a target that does not answer is an error (`Target::patient`).
    tries: u32,
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

impl Target {
    /// `url`: the value of `BIGBROTR_BACKUP_URL`. `credentials`: the text of `secrets/backup_credentials`, read only for
    /// an `s3://` target. Every error is a refusal: a retry without a change fails again.
    ///
    /// The rules of the value are those of `Address`. Requests use the path style.
    pub fn parse(
        url: &str,
        credentials: impl FnOnce() -> Result<String, Error>,
    ) -> Result<Target, Error> {
        let address = Address::parse(url)?;
        let shown = address.shown();
        let Address::S3 {
            bucket,
            prefix,
            endpoint,
            region,
        } = address
        else {
            return Ok(Target::File {
                root: PathBuf::from(FILE_MOUNT),
                url: shown,
            });
        };
        let bucket = Bucket::new(endpoint, UrlStyle::Path, bucket, region)
            .map_err(|e| refused(&format!("BIGBROTR_BACKUP_URL: {e}")))?;
        let text = credentials()?;
        let words: Vec<&str> = text.split_whitespace().collect();
        let (key, secret) = match (words.as_slice(), text.trim_end().lines().count()) {
            ([key, secret], 1) => (*key, *secret),
            _ => {
                return Err(refused(
                    "secrets/backup_credentials holds one line: <key id> <secret>",
                ));
            }
        };
        // ring, never aws-lc-rs (docs/spec/code.md#admission); rustls 0.23.48 deprecates it only because ring has no
        // post-quantum key exchange.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(provider)
            .map_err(|e| failed(format!("TLS of the backup target: {e}")))?
            .https_or_http()
            .enable_http1()
            .build();
        Ok(Target::S3(Box::new(S3 {
            bucket,
            credentials: Credentials::new(key, secret),
            prefix: if prefix.is_empty() {
                String::new()
            } else {
                format!("{prefix}/")
            },
            shown,
            collection: COLLECTION.to_owned(),
            tries: 1,
            client: Client::builder(hyper_util::rt::TokioExecutor::new()).build(https),
        })))
    }

    /// The target as a document or a line prints it: never a credential or the endpoint's query.
    pub fn shown(&self) -> &str {
        match self {
            Target::File { url, .. } => url,
            Target::S3(s3) => &s3.shown,
        }
    }

    /// The destination of a `BACKUP` or a `base_backup` at `rel`. `rel` is made of checked segments only.
    pub fn clickhouse(&self, rel: &str) -> String {
        match self {
            Target::File { .. } => format!("Disk('backups', '{rel}')"),
            Target::S3(s3) => format!("S3({}, '{}{rel}')", s3.collection, s3.prefix),
        }
    }

    /// This target through the named collection `name` in place of `bb_backup`, for the write and for every
    /// destination. Only a test names another collection: one that puts another content into it than the test values
    /// that every test writes into `bb_backup` (docs/spec/deploy.md#test-s3). `name` is `[a-z0-9_]`.
    pub fn in_collection(self, name: &str) -> Target {
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "a collection name is [a-z0-9_]"
        );
        match self {
            Target::S3(mut s3) => {
                name.clone_into(&mut s3.collection);
                Target::S3(s3)
            }
            file => file,
        }
    }

    /// This target, whose bucket is asked `tries` times when it does not answer, by this process and by ClickHouse. A
    /// command takes it once the target has answered: until then a wrong address is refused at the first request.
    pub(in crate::ops) fn patient(&self, tries: u32) -> Target {
        let mut target = self.clone();
        if let Target::S3(s3) = &mut target {
            s3.tries = tries;
        }
        target
    }

    /// The setting of a `BACKUP` or a `RESTORE` that asks this target as often as this process does.
    pub(super) fn tries(&self) -> String {
        let tries = match self {
            Target::File { .. } => 1,
            Target::S3(s3) => s3.tries,
        };
        format!("backup_restore_s3_retry_attempts = {tries}")
    }

    /// How many files a check of the target reads at once.
    pub(super) fn reads(&self) -> usize {
        match self {
            Target::File { .. } => 1,
            Target::S3(_) => BUCKET_READS,
        }
    }

    /// Writes the named collection of an `s3://` target, as the admin user, before ClickHouse reads or writes the
    /// target; nothing for a `file://` target. `CREATE ... IF NOT EXISTS`, then one `ALTER ... SET` of the three keys that
    /// also `DELETE`s every other key: the collection exists at every instant, so a `BACKUP` of another command never
    /// meets it missing, and a key that a hand or an older version added stops acting. When the `ALTER` fails, the keys
    /// are read again and it runs once more: of two writers that delete the same key, one fails (`BAD_ARGUMENTS`).
    /// ClickHouse shows the values as `[HIDDEN]` in `system.query_log` and `system.named_collections`.
    /// Only a holder of the job lock `backup` writes it, the lock of every `BACKUP` and `RESTORE` at the target: the
    /// collection belongs to the whole host, and a process whose `BIGBROTR_BACKUP_URL` names another target (`.env`
    /// edited while maintain runs with the old one) would else send the next `BACKUP` of a running backup there
    /// (docs/spec/deploy.md#backup). A command that only reads the target reads it through this process.
    pub async fn write_collection(&self, ch: &crate::client::Client) -> Result<(), Error> {
        let Target::S3(s3) = self else {
            return Ok(());
        };
        let name = &s3.collection;
        let at = format!("write the named collection {name}");
        ch.query(&format!(
            "CREATE NAMED COLLECTION IF NOT EXISTS {name} AS {}",
            s3.values()
        ))
        .execute()
        .await
        .map_err(crate::ch_error(at.clone()))?;
        let mut tries = 0;
        loop {
            tries += 1;
            let keys: Vec<String> = ch
                .query(
                    "SELECT arrayMap(k -> hex(k), mapKeys(collection)) FROM system.named_collections WHERE name = ?",
                )
                .bind(name.as_str())
                .fetch_optional()
                .await
                .map_err(crate::ch_error(at.clone()))?
                .unwrap_or_default();
            let keys: Vec<Vec<u8>> = keys
                .iter()
                .map(|k| {
                    hex::decode(k).map_err(|e| failed(format!("{at}: a key name is not hex: {e}")))
                })
                .collect::<Result<_, _>>()?;
            let result = ch.query(&s3.alter(keys)).execute().await;
            match result {
                Ok(()) => return Ok(()),
                Err(_) if tries < 2 => {}
                Err(source) if source.to_string().contains("(BAD_ARGUMENTS)") => {
                    return Err(Error::BackupFailed {
                        detail: format!("clickhouse: {at}, twice: {source}; nothing was written"),
                        fix: format!(
                            "run the command again; when it fails each time, the collection holds a key that no \
                             ALTER removes, such as url[0] beside url: run DROP NAMED COLLECTION {name} as the admin \
                             user, and the next command creates it again"
                        ),
                    });
                }
                Err(source) => return Err(Error::ClickHouse { at, source }),
            }
        }
    }

    /// Writes `bytes` at `rel`, whole or not at all: a reader never sees a part of the file. On a `file://` target the
    /// file and its folder are synced before the call returns, so a power loss after it never leaves `BACKUP.json`
    /// empty beside the files it names.
    pub async fn put(&self, rel: &str, bytes: Vec<u8>) -> Result<(), Error> {
        match self {
            Target::File { root, .. } => {
                let path = root.join(rel);
                let tmp = root.join(format!("{rel}.tmp"));
                let write = async {
                    let parent = path.parent().unwrap_or(root);
                    tokio::fs::create_dir_all(parent).await?;
                    tokio::fs::write(&tmp, &bytes).await?;
                    // fsync of a read-only descriptor flushes the file's data too (Linux).
                    tokio::fs::File::open(&tmp).await?.sync_all().await?;
                    tokio::fs::rename(&tmp, &path).await?;
                    tokio::fs::File::open(parent).await?.sync_all().await
                };
                write.await.map_err(|e| failed(format!("write {rel}: {e}")))
            }
            Target::S3(s3) => {
                let key = s3.key(rel);
                let url = s3
                    .bucket
                    .put_object(Some(&s3.credentials), &key)
                    .sign(SIGNED_FOR);
                s3.expect(
                    Method::PUT,
                    url,
                    bytes.into(),
                    &format!("write {rel}"),
                    &[StatusCode::OK],
                )
                .await
                .map(drop)
            }
        }
    }

    /// The file at `rel`; `None` when there is none.
    pub async fn get(&self, rel: &str) -> Result<Option<Vec<u8>>, Error> {
        match self {
            Target::File { root, .. } => match tokio::fs::read(root.join(rel)).await {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(failed(format!("read {rel}: {e}"))),
            },
            Target::S3(s3) => {
                let url = s3
                    .bucket
                    .get_object(Some(&s3.credentials), &s3.key(rel))
                    .sign(SIGNED_FOR);
                let (status, body) = s3
                    .send(Method::GET, url, Bytes::new(), &format!("read {rel}"))
                    .await?;
                match status {
                    StatusCode::OK => Ok(Some(body.to_vec())),
                    StatusCode::NOT_FOUND => Ok(None),
                    other => Err(s3.status(&format!("read {rel}"), other)),
                }
            }
        }
    }

    /// Writes the file at `rel` into `to` as it comes, in blocks: a file of the record is larger than the memory. A file
    /// whose disk gives an error in place of its bytes is damaged; every other error is of the target. A read that is
    /// dropped ends with the block in hand: a process does not end before its last read of a disk does.
    pub(super) async fn read_into<W: Write>(
        &self,
        rel: &str,
        mut to: W,
    ) -> Result<Found<W>, Error> {
        match self {
            Target::File { root, .. } => {
                let read = async {
                    let mut file = tokio::fs::File::open(root.join(rel)).await?;
                    let mut block = vec![0; 1 << 20];
                    loop {
                        match file.read(&mut block).await? {
                            0 => return std::io::Result::Ok(()),
                            n => to.write_all(&block[..n])?,
                        }
                    }
                };
                match read.await {
                    Ok(()) => Ok(Found::Read(to)),
                    Err(e) if e.kind() == ErrorKind::NotFound => Ok(Found::Gone),
                    // EIO: a bad block of the disk. A disk that is gone gives it too: the caller asks for the manifest.
                    Err(e) if e.raw_os_error() == Some(5) => Ok(Found::Unreadable(e.to_string())),
                    Err(e) => Err(failed(format!("read {rel}: {e}"))),
                }
            }
            Target::S3(s3) => Ok(if s3.read_into(rel, &mut to).await? {
                Found::Read(to)
            } else {
                Found::Gone
            }),
        }
    }

    /// The names of the files and folders directly in the folder `rel`, sorted; empty when it does not exist.
    pub async fn children(&self, rel: &str) -> Result<Vec<String>, Error> {
        let mut names = match self {
            Target::File { root, .. } => {
                let mut out = Vec::new();
                match tokio::fs::read_dir(root.join(rel)).await {
                    Ok(mut dir) => {
                        while let Some(entry) = dir
                            .next_entry()
                            .await
                            .map_err(|e| failed(format!("list {rel}: {e}")))?
                        {
                            out.push(entry.file_name().to_string_lossy().into_owned());
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(failed(format!("list {rel}: {e}"))),
                }
                out
            }
            Target::S3(s3) => {
                let folder = format!("{}{rel}/", s3.prefix);
                let listed = s3.list(&folder, true).await?;
                listed
                    .contents
                    .iter()
                    .map(|c| c.key.as_str())
                    .chain(listed.common_prefixes.iter().map(|p| p.prefix.as_str()))
                    .filter_map(|k| k.strip_prefix(&folder))
                    .map(|k| k.trim_end_matches('/').to_owned())
                    .filter(|k| !k.is_empty())
                    .collect()
            }
        };
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// Every file under the folder `rel`, by its path from the target, with its size: one listing, and no data is read.
    /// An object store lists by the prefix, 1,000 names a request. Empty when the folder does not exist.
    pub async fn files(&self, rel: &str) -> Result<BTreeMap<String, u64>, Error> {
        match self {
            Target::File { root, .. } => {
                let (root, at) = (root.clone(), rel.to_owned());
                tokio::task::spawn_blocking(move || {
                    let mut out = BTreeMap::new();
                    walk(&root.join(&at), &at, &mut out).map(|()| out)
                })
                .await
                .map_err(std::io::Error::other)
                .and_then(|walked| walked)
                .map_err(|e| failed(format!("list {rel}: {e}")))
            }
            Target::S3(s3) => {
                let listed = s3.list(&format!("{}{rel}/", s3.prefix), false).await?;
                let files = listed.contents.into_iter();
                Ok(files
                    .filter_map(|o| {
                        Some((
                            o.key.strip_prefix(&s3.prefix)?.to_owned(),
                            o.size.unwrap_or(0),
                        ))
                    })
                    .collect())
            }
        }
    }

    /// Deletes the file `rel`. A file that is not there is no error.
    pub async fn delete(&self, rel: &str) -> Result<(), Error> {
        match self {
            Target::File { root, .. } => match tokio::fs::remove_file(root.join(rel)).await {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Err(e) => Err(failed(format!("delete {rel}: {e}"))),
            },
            Target::S3(s3) => {
                let url = s3
                    .bucket
                    .delete_object(Some(&s3.credentials), &s3.key(rel))
                    .sign(SIGNED_FOR);
                s3.expect(
                    Method::DELETE,
                    url,
                    Bytes::new(),
                    &format!("delete {rel}"),
                    &[StatusCode::NO_CONTENT, StatusCode::OK],
                )
                .await
                .map(drop)
            }
        }
    }

    /// Deletes the folder `rel` and everything in it; `false` when it held nothing. An object store can list an empty
    /// folder for a while after its last object went (SeaweedFS does), so only a deleted file counts.
    pub async fn remove(&self, rel: &str) -> Result<bool, Error> {
        match self {
            Target::File { root, .. } => match tokio::fs::remove_dir_all(root.join(rel)).await {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
                Err(e) => Err(failed(format!("delete {rel}: {e}"))),
            },
            Target::S3(s3) => {
                let folder = format!("{}{rel}/", s3.prefix);
                let listed = s3.list(&folder, false).await?;
                for object in &listed.contents {
                    let url = s3
                        .bucket
                        .delete_object(Some(&s3.credentials), &object.key)
                        .sign(SIGNED_FOR);
                    s3.expect(
                        Method::DELETE,
                        url,
                        Bytes::new(),
                        &format!("delete {rel}"),
                        &[StatusCode::NO_CONTENT, StatusCode::OK],
                    )
                    .await?;
                }
                Ok(!listed.contents.is_empty())
            }
        }
    }
}

impl S3 {
    fn key(&self, rel: &str) -> String {
        format!("{}{rel}", self.prefix)
    }

    /// The three keys and their values, as `CREATE` and `ALTER` take them.
    fn values(&self) -> String {
        format!(
            "url = '{}', access_key_id = '{}', secret_access_key = '{}'",
            sql_quote(self.bucket.base_url().as_str()),
            sql_quote(self.credentials.key()),
            sql_quote(self.credentials.secret())
        )
    }

    /// The `ALTER` of the collection: `SET` of the three keys, and a `DELETE` of every other key of `keys` (the names
    /// as ClickHouse holds them, any bytes). Each name is a backquoted identifier with every byte as `\xHH`, so the
    /// statement is ASCII and no name needs another rule. Descending byte order: ClickHouse reads `.` and `[n]` in a
    /// name as a path, and deletes `a.b` before `a` and `k[1]` before `k` only in that order (measured on 26.8.59.11).
    fn alter(&self, mut keys: Vec<Vec<u8>>) -> String {
        keys.retain(|k| !KEYS.iter().any(|known| known.as_bytes() == k.as_slice()));
        keys.sort_unstable_by(|a, b| b.cmp(a));
        let mut sql = format!(
            "ALTER NAMED COLLECTION {} SET {}",
            self.collection,
            self.values()
        );
        for (i, key) in keys.iter().enumerate() {
            sql.push_str(if i == 0 { " DELETE `" } else { ", `" });
            for b in key {
                // Writing to a String cannot fail.
                let _ = write!(sql, "\\x{b:02X}");
            }
            sql.push('`');
        }
        sql
    }

    /// Every object under `folder` (a key prefix ending in `/`), page after page; with `one_level`, the objects and
    /// the folders directly in it.
    async fn list(&self, folder: &str, one_level: bool) -> Result<ListObjectsV2Response, Error> {
        let mut all: Option<ListObjectsV2Response> = None;
        let mut token: Option<String> = None;
        loop {
            let mut action: ListObjectsV2<'_> =
                self.bucket.list_objects_v2(Some(&self.credentials));
            action.with_prefix(folder);
            if one_level {
                action.with_delimiter("/");
            }
            if let Some(t) = &token {
                action.with_continuation_token(t.clone());
            }
            let at = format!(
                "list {}",
                folder.strip_prefix(&self.prefix).unwrap_or(folder)
            );
            let body = self
                .expect(
                    Method::GET,
                    action.sign(SIGNED_FOR),
                    Bytes::new(),
                    &at,
                    &[StatusCode::OK],
                )
                .await?;
            let text = String::from_utf8_lossy(&body);
            let page = ListObjectsV2::parse_response(&text)
                .map_err(|e| failed(format!("{at}: the answer is not a list: {e}")))?;
            token.clone_from(&page.next_continuation_token);
            match &mut all {
                None => all = Some(page),
                Some(a) => {
                    a.contents.extend(page.contents);
                    a.common_prefixes.extend(page.common_prefixes);
                }
            }
            if token.is_none() {
                break;
            }
        }
        all.ok_or_else(|| failed(format!("list {folder}: no answer")))
    }

    async fn expect(
        &self,
        method: Method,
        url: ::url::Url,
        body: Bytes,
        at: &str,
        ok: &[StatusCode],
    ) -> Result<Bytes, Error> {
        let (status, answer) = self.send(method, url, body, at).await?;
        if ok.contains(&status) {
            Ok(answer)
        } else {
            Err(self.status(at, status))
        }
    }

    /// One signed request, sent again while the target does not answer or says that it is busy: `tries` times, and no
    /// more once `PAUSE_MAX` for each of them has passed, for a target that drops the packets makes one try last minutes
    /// (`REQUEST_TIMEOUT`), and the caller holds the job lock. The URL holds the signature, so no error text carries it.
    async fn send(
        &self,
        method: Method,
        url: ::url::Url,
        body: Bytes,
        at: &str,
    ) -> Result<(StatusCode, Bytes), Error> {
        let began = tokio::time::Instant::now();
        let mut tried = 0;
        loop {
            let request = Request::builder()
                .method(method.clone())
                .uri(url.as_str())
                .body(Full::new(body.clone()))
                .map_err(|e| failed(format!("{}: {at}: {e}", self.shown)))?;
            let exchange = async {
                let response = self
                    .client
                    .request(request)
                    .await
                    .map_err(|e| e.to_string())?;
                let status = response.status();
                let body = response
                    .into_body()
                    .collect()
                    .await
                    .map_err(|e| e.to_string())?
                    .to_bytes();
                Ok::<_, String>((status, body))
            };
            tried += 1;
            let answer = tokio::time::timeout(REQUEST_TIMEOUT, exchange).await;
            let again = tried < self.tries && began.elapsed() < PAUSE_MAX * self.tries;
            match answer {
                Ok(Ok((status, _))) if busy(status) && again => {}
                Ok(Ok(answer)) => return Ok(answer),
                _ if again => {}
                Ok(Err(e)) => return Err(failed(format!("{}: {at}: {e}", self.shown))),
                Err(_) => {
                    return Err(failed(format!(
                        "{}: {at}: no answer in {} s",
                        self.shown,
                        REQUEST_TIMEOUT.as_secs()
                    )));
                }
            }
            tokio::time::sleep(pause(tried)).await;
        }
    }

    /// Writes the object `rel` into `to` as it comes; `false` when there is none. After a connection that broke, the next
    /// request asks for the bytes that are missing, and the count of the tries starts again with each byte that came.
    async fn read_into(&self, rel: &str, to: &mut impl Write) -> Result<bool, Error> {
        let at = format!("read {rel}");
        let (mut from, mut tried) = (0, 0);
        loop {
            let before = from;
            let why = match self.read_from(rel, &mut from, to).await {
                Ok(StatusCode::OK | StatusCode::PARTIAL_CONTENT) => return Ok(true),
                // The connection broke after the last byte.
                Ok(StatusCode::RANGE_NOT_SATISFIABLE) if from > 0 => return Ok(true),
                Ok(StatusCode::NOT_FOUND) => return Ok(false),
                Ok(status) if !busy(status) => return Err(self.status(&at, status)),
                Ok(status) => format!("the target answered HTTP {status}"),
                Err(why) => why,
            };
            tried = if from > before { 1 } else { tried + 1 };
            if tried >= self.tries {
                return Err(failed(format!("{}: {at}: {why}", self.shown)));
            }
            tokio::time::sleep(pause(tried)).await;
        }
    }

    /// One request for the object `rel` from its byte `from` on, which moves with each byte that went into `to`.
    async fn read_from(
        &self,
        rel: &str,
        from: &mut u64,
        to: &mut impl Write,
    ) -> Result<StatusCode, String> {
        let late = |_| format!("no byte in {} s", STALL.as_secs());
        let url = self
            .bucket
            .get_object(Some(&self.credentials), &self.key(rel))
            .sign(SIGNED_FOR);
        let mut request = Request::get(url.as_str());
        if *from > 0 {
            request = request.header(RANGE, format!("bytes={from}-"));
        }
        let request = request
            .body(Full::new(Bytes::new()))
            .map_err(|e| e.to_string())?;
        let answer = tokio::time::timeout(STALL, self.client.request(request));
        let mut answer = answer.await.map_err(late)?.map_err(|e| e.to_string())?;
        let status = answer.status();
        match (status, *from) {
            (StatusCode::OK, 0) | (StatusCode::PARTIAL_CONTENT, _) => {}
            (StatusCode::OK, _) => return Err("the target gives no part of a file".to_owned()),
            _ => return Ok(status),
        }
        while let Some(frame) = tokio::time::timeout(STALL, answer.body_mut().frame())
            .await
            .map_err(late)?
        {
            if let Ok(bytes) = frame.map_err(|e| e.to_string())?.into_data() {
                to.write_all(&bytes).map_err(|e| e.to_string())?;
                *from += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            }
        }
        Ok(status)
    }

    fn status(&self, at: &str, status: StatusCode) -> Error {
        failed(format!(
            "{}: {at}: the target answered HTTP {status}",
            self.shown
        ))
    }
}

/// The target answers, and asks for another try.
fn busy(status: StatusCode) -> bool {
    status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS
}

/// The wait after `tried` requests that failed.
fn pause(tried: u32) -> Duration {
    (PAUSE * 2_u32.saturating_pow(tried.saturating_sub(1).min(16))).min(PAUSE_MAX)
}

/// Adds each file under `folder` to `out`, by its path from `rel` on. A link is a file of its own size: a listing never
/// leaves the target. What another program takes away meanwhile is not there.
fn walk(folder: &Path, rel: &str, out: &mut BTreeMap<String, u64>) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let path = format!("{rel}/{}", entry.file_name().to_string_lossy());
        match entry.metadata() {
            Ok(is) if is.is_dir() => walk(&entry.path(), &path, out)?,
            Ok(is) => drop(out.insert(path, is.len())),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// A folder or file name that goes into a path and a ClickHouse string unquoted.
pub fn safe_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// A ClickHouse string literal's content: `\` and `'` escaped.
fn sql_quote(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

fn refused(reason: &str) -> Error {
    Error::BackupRefused {
        reason: reason.to_owned(),
        fix: FIX_TARGET.to_owned(),
    }
}

pub(crate) fn failed(detail: String) -> Error {
    Error::BackupFailed {
        detail,
        fix: FIX_TARGET.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds() -> Result<String, Error> {
        Ok("key-id secret-x\n".to_owned())
    }

    // Property: the forms of BIGBROTR_BACKUP_URL that docs/spec/deploy.md#backup names parse, and the shown form holds
    // no credential and no query. Source of truth: the URLs of the spec and of the test S3 server, by hand.
    #[test]
    fn parses_both_forms() {
        let t = Target::parse("file:///mnt/usb/bigbrotr-backups", creds).unwrap();
        assert!(matches!(&t, Target::File { root, .. } if root == &PathBuf::from("/backups")));
        assert_eq!(
            t.clickhouse("pieces/a/b/c"),
            "Disk('backups', 'pieces/a/b/c')"
        );
        let t = Target::parse(
            "s3://bucket/a/b?endpoint=http://127.0.0.1:18333&region=x",
            creds,
        )
        .unwrap();
        assert_eq!(t.shown(), "s3://bucket/a/b");
        assert_eq!(
            t.clickhouse("pieces/e/1/i"),
            "S3(bb_backup, 'a/b/pieces/e/1/i')"
        );
        let Target::S3(s3) = &t else { unreachable!() };
        assert!(
            s3.values()
                .starts_with("url = 'http://127.0.0.1:18333/bucket/'"),
            "{}",
            s3.values()
        );
        let t = t.in_collection("bb_backup_t_1");
        assert_eq!(
            t.clickhouse("pieces/e/1/i"),
            "S3(bb_backup_t_1, 'a/b/pieces/e/1/i')"
        );
        let t = Target::parse("s3://bucket", creds).unwrap();
        assert_eq!(t.shown(), "s3://bucket");
        let Target::S3(s3) = &t else { unreachable!() };
        assert!(
            s3.values()
                .contains("'https://s3.us-east-1.amazonaws.com/bucket/'")
        );
    }

    // Property: the text of an address is one per place: the folder, or the bucket, the prefix, the endpoint and the
    // region, with their defaults written out and the order and the case of the line gone. Source of truth: the forms
    // and the defaults of docs/spec/deploy.md#backup, by hand.
    #[test]
    fn address_has_one_text_per_place() {
        let text = |url: &str| Address::parse(url).unwrap().to_string();
        assert_eq!(text("file:///mnt/usb/backups"), "file:///mnt/usb/backups");
        let aws = "s3://bucket?endpoint=https://s3.us-east-1.amazonaws.com/&region=us-east-1";
        for url in [
            "s3://bucket",
            "s3://bucket/",
            "s3://bucket?region=us-east-1",
        ] {
            assert_eq!(text(url), aws);
        }
        for url in [
            "s3://bucket/a/b?endpoint=http://h.example:80&region=x",
            "s3://bucket/a/b/?region=x&endpoint=HTTP://H.example",
        ] {
            assert_eq!(
                text(url),
                "s3://bucket/a/b?endpoint=http://h.example/&region=x"
            );
        }
    }

    // Property: every malformed target or credential file is refused (exit 2) and no message holds the secret.
    // Source of truth: the rules of Target::parse, case by case.
    #[test]
    fn refuses_bad_targets() {
        for url in [
            "/mnt/usb",
            "file://relative",
            "s3://ab/x",
            "s3://Bucket/x",
            "s3://bucket/../x",
            "s3://bucket/x?endpoint=ftp://h",
            "s3://bucket/x?endpoint=http://u:p@h",
            "s3://bucket/x?endpoint=http://h/path",
            "s3://bucket/x?other=1",
        ] {
            let e = Target::parse(url, creds).err().unwrap();
            assert_eq!(e.exit_code(), 2, "{url}");
            assert_eq!(Address::parse(url).unwrap_err().to_string(), e.to_string());
        }
        for text in ["", "SECRET1", "k SECRET1 x", "k SECRET1\nk SECRET2\n"] {
            let e = Target::parse("s3://bucket/x", || Ok(text.to_owned()))
                .err()
                .unwrap();
            assert_eq!(e.exit_code(), 2, "{text:?}");
            assert!(!e.to_string().contains("SECRET"), "{e}");
        }
    }

    // Property: a quote or backslash in a credential cannot end the string of the collection statement. Source of
    // truth: the escape rules of ClickHouse string literals.
    #[test]
    fn collection_escapes_quotes() {
        let t = Target::parse("s3://bucket", || Ok("k' x\\'y".to_owned())).unwrap();
        let Target::S3(s3) = &t else { unreachable!() };
        let values = s3.values();
        assert!(values.contains(r"access_key_id = 'k\''"), "{values}");
        assert!(values.contains(r"secret_access_key = 'x\\\'y'"), "{values}");
    }

    // Property: the ALTER sets the three keys and deletes every other key, each name a backquoted identifier of `\xHH`
    // bytes (ASCII, whatever the name holds), in descending byte order so that `a.b` goes before `a` and `k[1]` before
    // `k`. Source of truth: the names written out by hand, and the byte values of ASCII.
    #[test]
    fn alter_deletes_other_keys_as_hex() {
        let t = Target::parse("s3://bucket", creds).unwrap();
        let Target::S3(s3) = &t else { unreachable!() };
        let set = format!("ALTER NAMED COLLECTION bb_backup SET {}", s3.values());
        let known: Vec<Vec<u8>> = KEYS.iter().map(|k| k.as_bytes().to_vec()).collect();
        assert_eq!(s3.alter(known.clone()), set);
        let mut keys = known;
        keys.extend([
            b"a".to_vec(),
            b"a.b".to_vec(),
            vec![0xFF, b'`'],
            b"k[1]".to_vec(),
        ]);
        assert_eq!(
            s3.alter(keys),
            format!(r"{set} DELETE `\xFF\x60`, `\x6B\x5B\x31\x5D`, `\x61\x2E\x62`, `\x61`")
        );
    }

    // Property (docs/spec/deploy.md#backup-verify, "The files first"): a file of a bucket is read whole, each byte once
    // and in its place, over a refused connection, an answer 503 and a connection that breaks in its middle; the read asks
    // only for the bytes that are missing. A target that is asked once ends at the first of them, and one that is asked
    // twice at the second try with no byte between. A file that is not there is no error. Source of truth: the bytes that
    // the server of the test sends, and the `Range` header of each request as it comes (RFC 9110).
    #[tokio::test]
    async fn a_broken_read_goes_on() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let file: Vec<u8> = (0..100_000_u32).flat_map(u32::to_le_bytes).collect();
        let served = |file: Vec<u8>| async move {
            let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = server.local_addr().unwrap();
            let answers = tokio::spawn(async move {
                let mut asked = Vec::new();
                for turn in 0..6 {
                    let (mut socket, _) = server.accept().await.unwrap();
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        head.push(socket.read_u8().await.unwrap());
                    }
                    let head = String::from_utf8(head).unwrap().to_lowercase();
                    let from = head.lines().find_map(|l| l.strip_prefix("range: bytes="));
                    let from: usize = from.map_or(0, |r| r.trim_end_matches('-').parse().unwrap());
                    asked.push(from);
                    let (status, body, cut) = match turn {
                        0 | 3 => ("503 Slow Down", &b"later"[..], 5),
                        1 => ("200 OK", &file[..], 150_000),
                        2 => ("206 Partial Content", &file[from..], 100_001),
                        4 => ("206 Partial Content", &file[from..], file.len() - from),
                        _ => ("404 Not Found", &b""[..], 0),
                    };
                    let length = body.len();
                    let head = format!(
                        "HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
                    );
                    socket.write_all(head.as_bytes()).await.unwrap();
                    socket.write_all(&body[..cut]).await.unwrap();
                }
                asked
            });
            let url = format!("s3://bucket/p?endpoint=http://{at}");
            (Target::parse(&url, creds).unwrap(), answers)
        };

        let (target, answers) = served(file.clone()).await;
        let read = target.patient(3).read_into("x", Vec::new()).await.unwrap();
        assert!(matches!(read, Found::Read(bytes) if bytes == file));
        let gone = target.read_into("y", Vec::new()).await.unwrap();
        assert!(matches!(gone, Found::Gone));
        assert_eq!(answers.await.unwrap(), [0, 0, 150_000, 250_001, 250_001, 0]);

        let (target, answers) = served(file.clone()).await;
        let once = target.read_into("x", Vec::new()).await;
        let once = once.err().unwrap().to_string();
        assert!(
            once.contains("read x: the target answered HTTP 503"),
            "{once}"
        );
        let broken = target.read_into("x", Vec::new()).await;
        assert!(broken.err().unwrap().to_string().contains("read x: "));
        answers.abort();
        assert!(answers.await.unwrap_err().is_cancelled());
        let away = target.patient(2).read_into("x", Vec::new()).await;
        let away = away.err().unwrap().to_string();
        assert!(away.contains("s3://bucket/p: read x: "), "{away}");
    }

    // Property (docs/spec/deploy.md#backup, "A target that does not answer"): a request that gets no answer is sent again,
    // and a target that takes each one and never answers ends the command after ten minutes and the request in hand, not
    // after the 120 times of five minutes. Source of truth: the requests as the server of the test took them, and the
    // paused clock.
    #[tokio::test(start_paused = true)]
    async fn a_silent_target_ends_the_command() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "s3://bucket/p?endpoint=http://{}",
            server.local_addr().unwrap()
        );
        let target = Target::parse(&url, creds).unwrap().patient(BACKUP_TRIES);
        let taken = tokio::spawn(async move {
            let mut open = Vec::new();
            loop {
                open.push(server.accept().await.unwrap());
                if open.len() == 3 {
                    return;
                }
            }
        });
        let began = tokio::time::Instant::now();
        let e = target.get("x").await.unwrap_err().to_string();
        assert!(e.contains("read x: no answer in 300 s"), "{e}");
        let min = began.elapsed().as_secs() / 60;
        assert!((10..=15).contains(&min), "{min} min");
        assert!(!taken.is_finished(), "a third request");
        taken.abort();
    }

    // Property (docs/spec/cli.md#exit-codes, exit 130): Ctrl-C drops the read of a file where it stands, and the process
    // then ends: it does not wait for the end of the file. Source of truth: `/dev/zero`, which has none; with a read that
    // goes on, the drop of the runtime never returns.
    #[test]
    fn a_dropped_read_ends() {
        let dev = Target::File {
            root: PathBuf::from("/dev"),
            url: String::new(),
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let stop = tokio::task::yield_now();
        let read = dev.read_into("zero", std::io::sink());
        let read = runtime.block_on(crate::interrupt::until(stop, read));
        assert!(read.is_none());
        drop(runtime);
    }

    // Property: a file that the disk refuses to give is damaged, and one that this user may not open is an error of the
    // target. Source of truth: `/proc/self/mem`, whose first byte is mapped in no process, so the kernel answers EIO, and
    // the mode of a file written here.
    #[tokio::test]
    async fn an_unreadable_file_is_damaged() {
        use std::os::unix::fs::OpenOptionsExt;
        let of = |root: &Path| Target::File {
            root: root.to_owned(),
            url: String::new(),
        };
        let mem = of(Path::new("/proc/self"));
        let mem = mem.read_into("mem", Vec::new()).await.unwrap();
        assert!(matches!(mem, Found::Unreadable(_)));
        let folder = std::env::temp_dir();
        let name = format!("bigbrotr-closed-{}", std::process::id());
        let mut closed = std::fs::OpenOptions::new();
        let made = closed.write(true).create_new(true).mode(0o0);
        made.open(folder.join(&name)).unwrap();
        // Nothing between the file and its removal can fail the test.
        let closed = of(&folder).read_into(&name, Vec::new()).await;
        std::fs::remove_file(folder.join(&name)).unwrap();
        assert!(
            closed
                .err()
                .unwrap()
                .to_string()
                .contains("ermission denied")
        );
    }
}
