//! Where the copies go: a folder, or a bucket of an object store. It knows files by their paths and nothing of what is in
//! them. A file is one request: written whole or not at all, and read whole, as none is larger than what this process can
//! hold (`rows::FILE`). A path is made of names that `is_name` takes, with `/` between them.

use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ::url::Url;
use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, Full};
use hyper::body::Body;
use hyper::{Method, Request, StatusCode};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use rusty_s3::actions::{ListObjectsV2, ListObjectsV2Response};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use tokio::time::Instant;

use crate::Error;

/// Where `config env` mounts the folder of a `file://` target in `maintain` and `cli`.
pub const FILE_MOUNT: &str = "/backups";

/// A signed request is valid this long; the request goes at once.
const SIGNED_FOR: Duration = Duration::from_secs(3_600);
/// One request ends within this time, its body too: a file at 60 KB a second.
const REQUEST: Duration = Duration::from_secs(300);
/// How long a store that has answered once is asked again while it does not answer, or says that it is busy (start value).
/// Before its first answer it is asked once: a wrong address shows at the first request.
const PATIENCE: Duration = Duration::from_secs(600);
/// The wait after the first request that failed, twice as long after each one up to the second value (start values).
const PAUSE: (Duration, Duration) = (Duration::from_millis(100), Duration::from_secs(5));

const FIX: &str = "check BIGBROTR_BACKUP_URL in .env and secrets/backup_credentials";

/// What `BIGBROTR_BACKUP_URL` names, with no credential: the rules of `parse` give a user, a password and any other query
/// key no place, so its text can be shown.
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
        endpoint: Url,
        region: String,
    },
}

impl Address {
    /// Every error is a refusal that names the rule, never the value.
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
        if !prefix.is_empty() && !prefix.split('/').all(is_name) {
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
        let endpoint = Url::parse(&endpoint).ok().filter(|u| {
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

    pub fn kind(&self) -> &'static str {
        match self {
            Address::File { .. } => "file",
            Address::S3 { .. } => "s3",
        }
    }

    /// The form for a person: `s3://bucket/prefix` or `file:///folder`.
    fn shown(&self) -> String {
        match self {
            Address::File { folder } => format!("file://{folder}"),
            Address::S3 { bucket, prefix, .. } if prefix.is_empty() => format!("s3://{bucket}"),
            Address::S3 { bucket, prefix, .. } => format!("s3://{bucket}/{prefix}"),
        }
    }
}

/// The whole of it in one form, so two lines that name one place have one text.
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
pub struct Target {
    /// What a person reads: never a credential or the query of the address.
    shown: String,
    place: Place,
}

#[derive(Clone)]
enum Place {
    Folder(PathBuf),
    Store(Box<ObjectStore>),
}

#[derive(Clone)]
struct ObjectStore {
    bucket: Bucket,
    credentials: Credentials,
    /// Empty, or ending in `/`.
    prefix: String,
    has_answered: Arc<AtomicBool>,
    client: Client<HttpsConnector<HttpConnector>, Full<Bytes>>,
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.shown)
    }
}

impl Target {
    /// `url`: the value of `BIGBROTR_BACKUP_URL`. `credentials`: the text of `secrets/backup_credentials`, read only for
    /// an `s3://` target. Every error is a refusal: the same again fails again.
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
            return Ok(Target {
                shown,
                place: Place::Folder(PathBuf::from(FILE_MOUNT)),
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
        // ring, never aws-lc-rs; rustls 0.23.48 deprecates it only because ring has no post-quantum key exchange.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(provider)
            .map_err(|e| failed(format!("TLS of the backup target: {e}")))?
            .https_or_http()
            .enable_http1()
            .build();
        Ok(Target {
            shown,
            place: Place::Store(Box::new(ObjectStore {
                bucket,
                credentials: Credentials::new(key, secret),
                prefix: if prefix.is_empty() {
                    String::new()
                } else {
                    format!("{prefix}/")
                },
                has_answered: Arc::default(),
                client: Client::builder(hyper_util::rt::TokioExecutor::new()).build(https),
            })),
        })
    }

    /// The folder `root` of this machine.
    pub fn folder(root: PathBuf) -> Target {
        Target {
            shown: format!("file://{}", root.display()),
            place: Place::Folder(root),
        }
    }

    pub fn shown(&self) -> &str {
        &self.shown
    }

    /// Whether it is a folder on the file system of `data`, with which it would be lost.
    pub(super) fn is_beside(&self, data: &Path) -> bool {
        let device = |path: &Path| std::fs::metadata(path).ok().map(|of| of.dev());
        match &self.place {
            Place::Store(_) => false,
            Place::Folder(root) => device(root).is_some_and(|own| device(data) == Some(own)),
        }
    }

    /// The free bytes of a folder; `None` of an object store, which has no such number.
    pub fn free(&self) -> Result<Option<u64>, Error> {
        match &self.place {
            Place::Store(_) => Ok(None),
            Place::Folder(root) => {
                let s = rustix::fs::statvfs(root).map_err(|e| self.fault("look at", "", &e))?;
                Ok(Some(s.f_bavail.saturating_mul(s.f_frsize)))
            }
        }
    }

    /// Writes `bytes` at `path`, whole or not at all. In a folder it is on the disk when this returns, with its name.
    pub async fn put(&self, path: &str, bytes: Bytes) -> Result<(), Error> {
        match &self.place {
            Place::Folder(root) => {
                let (file, part) = (root.join(path), root.join(format!("{path}.part")));
                let written = async {
                    tokio::fs::create_dir_all(file.parent().unwrap_or(root)).await?;
                    tokio::fs::write(&part, &bytes).await?;
                    // A sync of a file that is open for reading flushes its data too (Linux).
                    tokio::fs::File::open(&part).await?.sync_all().await?;
                    tokio::fs::rename(&part, &file).await?;
                    // Each folder holds the name of the one below it, and any of them can be new.
                    for folder in file.ancestors().skip(1).take_while(|f| f.starts_with(root)) {
                        tokio::fs::File::open(folder).await?.sync_all().await?;
                    }
                    std::io::Result::Ok(())
                };
                if let Err(e) = written.await {
                    // Its room is needed: the disk can be full.
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(self.fault("write", path, &e));
                }
                Ok(())
            }
            Place::Store(store) => {
                let key = store.key(path);
                let put = store.bucket.put_object(Some(&store.credentials), &key);
                let at = ("write", path);
                let (status, _) = self.ask(store, Method::PUT, put, bytes, at).await?;
                match status {
                    StatusCode::OK => Ok(()),
                    other => Err(self.status(at, other)),
                }
            }
        }
    }

    /// The file at `path`; `None` when the target does not give it: it has none, or its disk cannot read it.
    pub async fn get(&self, path: &str) -> Result<Option<Bytes>, Error> {
        match &self.place {
            Place::Folder(root) => match tokio::fs::read(root.join(path)).await {
                Ok(bytes) => Ok(Some(bytes.into())),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                // EIO: a bad block. A disk that is gone gives it too, so `list::get` looks at the target again.
                Err(e) if e.raw_os_error() == Some(5) => Ok(None),
                Err(e) => Err(self.fault("read", path, &e)),
            },
            Place::Store(store) => {
                let key = store.key(path);
                let get = store.bucket.get_object(Some(&store.credentials), &key);
                let at = ("read", path);
                let (status, bytes) = self.ask(store, Method::GET, get, Bytes::new(), at).await?;
                match status {
                    StatusCode::OK => Ok(Some(bytes)),
                    StatusCode::NOT_FOUND => Ok(None),
                    other => Err(self.status(at, other)),
                }
            }
        }
    }

    /// The names of the files and folders in `folder`, sorted; of all the target with an empty `folder`. None when it is
    /// not there.
    pub async fn names(&self, folder: &str) -> Result<Vec<String>, Error> {
        let mut names: Vec<String> = match &self.place {
            Place::Folder(root) => {
                let listed = async {
                    let mut names = Vec::new();
                    let mut entries = tokio::fs::read_dir(root.join(folder)).await?;
                    while let Some(entry) = entries.next_entry().await? {
                        names.push(entry.file_name().to_string_lossy().into_owned());
                    }
                    std::io::Result::Ok(names)
                };
                match listed.await {
                    Ok(names) => names,
                    Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
                    Err(e) => return Err(self.fault("list", folder, &e)),
                }
            }
            Place::Store(store) => {
                let key = store.folder(folder);
                let listed = self.list(store, folder, true).await?;
                let files = listed.contents.iter().map(|o| o.key.as_str());
                let folders = listed.common_prefixes.iter().map(|p| p.prefix.as_str());
                files
                    .chain(folders)
                    .filter_map(|k| k.strip_prefix(&key))
                    .map(|k| k.trim_end_matches('/').to_owned())
                    .filter(|k| !k.is_empty())
                    .collect()
            }
        };
        names.sort_unstable();
        Ok(names)
    }

    /// Every file below `folder`, by its path from the target, with its bytes. None when the folder is not there.
    pub async fn files(&self, folder: &str) -> Result<BTreeMap<String, u64>, Error> {
        match &self.place {
            Place::Folder(root) => {
                let (root, below) = (root.clone(), folder.to_owned());
                let walked = tokio::task::spawn_blocking(move || {
                    let mut files = BTreeMap::new();
                    walk(&root.join(&below), &below, &mut files).map(|()| files)
                });
                walked
                    .await
                    .map_err(std::io::Error::other)
                    .and_then(|walked| walked)
                    .map_err(|e| self.fault("list", folder, &e))
            }
            Place::Store(store) => {
                let listed = self.list(store, folder, false).await?;
                let files = listed.contents.into_iter().filter_map(|o| {
                    let path = o.key.strip_prefix(&store.prefix)?.to_owned();
                    Some((path, o.size.unwrap_or(0)))
                });
                Ok(files.collect())
            }
        }
    }

    /// Deletes the file at `path`; that it is not there is no error.
    pub async fn delete(&self, path: &str) -> Result<(), Error> {
        match &self.place {
            Place::Folder(root) => match tokio::fs::remove_file(root.join(path)).await {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Err(e) => Err(self.fault("delete", path, &e)),
            },
            Place::Store(store) => self.delete_key(store, &store.key(path)).await,
        }
    }

    /// Deletes `folder` with all that is in it; that it is not there is no error.
    pub async fn remove(&self, folder: &str) -> Result<(), Error> {
        match &self.place {
            Place::Folder(root) => match tokio::fs::remove_dir_all(root.join(folder)).await {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Err(e) => Err(self.fault("delete", folder, &e)),
            },
            Place::Store(store) => {
                for object in self.list(store, folder, false).await?.contents {
                    self.delete_key(store, &object.key).await?;
                }
                Ok(())
            }
        }
    }

    async fn delete_key(&self, store: &ObjectStore, key: &str) -> Result<(), Error> {
        let delete = store.bucket.delete_object(Some(&store.credentials), key);
        let at = ("delete", key);
        let (status, _) = self
            .ask(store, Method::DELETE, delete, Bytes::new(), at)
            .await?;
        match status {
            StatusCode::NO_CONTENT | StatusCode::OK | StatusCode::NOT_FOUND => Ok(()),
            other => Err(self.status(at, other)),
        }
    }

    /// Every object below `folder`, page after page; with `one_level`, the objects and the folders directly in it.
    async fn list(
        &self,
        store: &ObjectStore,
        folder: &str,
        one_level: bool,
    ) -> Result<ListObjectsV2Response, Error> {
        let (at, key) = (("list", folder), store.folder(folder));
        let mut all: Option<ListObjectsV2Response> = None;
        loop {
            let mut list: ListObjectsV2<'_> =
                store.bucket.list_objects_v2(Some(&store.credentials));
            list.with_prefix(key.clone());
            if one_level {
                list.with_delimiter("/");
            }
            let next = all.as_ref().and_then(|a| a.next_continuation_token.clone());
            if let Some(token) = next {
                list.with_continuation_token(token);
            }
            let (status, body) = self.ask(store, Method::GET, list, Bytes::new(), at).await?;
            if status != StatusCode::OK {
                return Err(self.status(at, status));
            }
            let mut page = ListObjectsV2::parse_response(&String::from_utf8_lossy(&body))
                .map_err(|e| self.fault("list", folder, &format!("the answer is no list: {e}")))?;
            if let Some(before) = all {
                page.contents.splice(0..0, before.contents);
                page.common_prefixes.splice(0..0, before.common_prefixes);
            }
            if page.next_continuation_token.is_none() {
                return Ok(page);
            }
            all = Some(page);
        }
    }

    /// One request, sent again while the store does not answer or is busy (`PATIENCE`). The address of a request holds its
    /// signature, so no error carries it.
    async fn ask<'a>(
        &self,
        store: &'a ObjectStore,
        method: Method,
        action: impl S3Action<'a>,
        body: Bytes,
        (verb, path): (&str, &str),
    ) -> Result<(StatusCode, Bytes), Error> {
        let url = action.sign(SIGNED_FOR);
        let (began, mut wait) = (Instant::now(), PAUSE.0);
        loop {
            let request = Request::builder()
                .method(method.clone())
                .uri(url.as_str())
                .body(Full::new(body.clone()))
                .map_err(|e| self.fault(verb, path, &e))?;
            let answer = tokio::time::timeout(REQUEST, async {
                let answer = store.client.request(request).await;
                let (head, mut body) = answer.map_err(|e| e.to_string())?.into_parts();
                // Into one place as it comes: a file is never twice in the memory.
                let length = usize::try_from(body.size_hint().lower()).unwrap_or(0);
                let mut bytes = BytesMut::with_capacity(length);
                while let Some(frame) = body.frame().await {
                    if let Ok(data) = frame.map_err(|e| e.to_string())?.into_data() {
                        bytes.extend_from_slice(&data);
                    }
                }
                Ok::<_, String>((head.status, bytes.freeze()))
            });
            let why = match answer.await {
                Ok(Ok((status, body))) => {
                    let busy = status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS;
                    store.has_answered.fetch_or(!busy, Ordering::Relaxed);
                    if !busy {
                        return Ok((status, body));
                    }
                    format!("the target answered HTTP {status}")
                }
                Ok(Err(why)) => why,
                Err(_) => format!("no answer in {} s", REQUEST.as_secs()),
            };
            if !store.has_answered.load(Ordering::Relaxed) || began.elapsed() >= PATIENCE {
                return Err(self.fault(verb, path, &why));
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(PAUSE.1);
        }
    }

    fn status(&self, (verb, path): (&str, &str), status: StatusCode) -> Error {
        self.fault(verb, path, &format!("the target answered HTTP {status}"))
    }

    fn fault(&self, verb: &str, path: &str, why: &dyn fmt::Display) -> Error {
        failed(format!("{}: {verb} {path}: {why}", self.shown))
    }
}

impl ObjectStore {
    fn key(&self, path: &str) -> String {
        format!("{}{path}", self.prefix)
    }

    /// The prefix of all that is in `folder`.
    fn folder(&self, folder: &str) -> String {
        match folder {
            "" => self.prefix.clone(),
            _ => format!("{}{folder}/", self.prefix),
        }
    }
}

/// Adds each file below `folder` to `files`, by its path from `below` on. A link is a file of its own size: a list never
/// leaves the target. What another program takes away meanwhile is not there.
fn walk(folder: &Path, below: &str, files: &mut BTreeMap<String, u64>) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if below.is_empty() {
            name
        } else {
            format!("{below}/{name}")
        };
        match entry.metadata() {
            Ok(is) if is.is_dir() => walk(&entry.path(), &path, files)?,
            Ok(is) => drop(files.insert(path, is.len())),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// A name of a file or of a folder that fits in a path, in an address and in a statement as it is.
pub(super) fn is_name(s: &str) -> bool {
    !matches!(s, "" | "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn refused(reason: &str) -> Error {
    Error::BackupRefused {
        reason: reason.to_owned(),
        fix: FIX.to_owned(),
    }
}

fn failed(detail: String) -> Error {
    Error::BackupFailed {
        detail,
        fix: FIX.to_owned(),
    }
}

#[cfg(test)]
mod tests;
