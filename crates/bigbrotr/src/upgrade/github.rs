//! The releases at GitHub: their list, and the two files that each one attaches (docs/spec/security.md#outbound).

use std::time::Duration;

use bigbrotr_core::doc::{ProblemDoc, ProblemType, Sought};
use http_body_util::{BodyExt, Full, Limited};
use hyper::header::{LOCATION, USER_AGENT};
use hyper::{Request, StatusCode, Uri};
use serde::Deserialize;

use super::release::Version;
use super::{COMPOSE, SUMS};
use crate::cli::{Class, Failure};
use crate::https::{self, HttpsClient};

/// The page of the releases, for people.
pub(super) const PAGE: &str = "github.com/BigBrotr/bigbrotr/releases";
const LIST: &str = "https://api.github.com/repos/BigBrotr/bigbrotr/releases?per_page=100";
const FILES: &str = "https://github.com/BigBrotr/bigbrotr/releases/download";
/// One file or one list, its redirects included, in this time (start value).
const WITHIN: Duration = Duration::from_secs(30);
/// GitHub answers for an attached file with one redirect to the host that keeps it (start value).
const REDIRECTS: usize = 5;
/// The most bytes of an attached file, and of the list with its release notes (start values).
const FILE_BYTES: usize = 1 << 20;
const LIST_BYTES: usize = 16 << 20;

/// Where the releases are.
pub(super) struct GitHub {
    list: String,
    files: String,
    client: HttpsClient,
}

/// One release of the list: its version and the day it came out, `2027-04-28`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Released {
    pub(super) version: Version,
    pub(super) day: Option<String>,
}

/// Why a read gave no bytes.
enum Missed {
    NotThere,
    /// What happened, in words.
    Failed(String),
}

impl GitHub {
    /// The fixed URLs of the product.
    pub(super) fn new() -> Result<GitHub, Failure> {
        GitHub::at(LIST.to_owned(), FILES.to_owned())
    }

    /// The releases of a server that answers as GitHub does.
    pub(super) fn at(list: String, files: String) -> Result<GitHub, Failure> {
        let client = https::client()
            .map_err(|e| Failure::internal("TLS to GitHub does not start".into(), e))?;
        Ok(GitHub {
            list,
            files,
            client,
        })
    }

    /// The newest releases that are out, 100 at most: no draft, no pre-release, no tag that is no version.
    pub(super) async fn releases(&self) -> Result<Vec<Released>, Failure> {
        #[derive(Deserialize)]
        struct Row {
            tag_name: String,
            #[serde(default)]
            draft: bool,
            #[serde(default)]
            prerelease: bool,
            published_at: Option<String>,
        }
        let day = |at: String| {
            let day = at.get(..10)?;
            let plain = |b: u8| b.is_ascii_digit() || b == b'-';
            day.bytes().all(plain).then(|| day.to_owned())
        };
        let failed = |why| unavailable("the list of the releases", why);
        let bytes = match self.get(&self.list, LIST_BYTES).await {
            Ok(bytes) => bytes,
            Err(Missed::NotThere) => return Err(failed("HTTP 404".into())),
            Err(Missed::Failed(why)) => return Err(failed(why)),
        };
        let rows: Vec<Row> = serde_json::from_slice(&bytes)
            .map_err(|_| failed("the answer is no list of releases".into()))?;
        Ok(rows
            .into_iter()
            .filter(|r| !r.draft && !r.prerelease)
            .filter_map(|r| {
                Some(Released {
                    version: r.tag_name.strip_prefix('v')?.parse().ok()?,
                    day: r.published_at.and_then(day),
                })
            })
            .collect())
    }

    /// `SHA256SUMS` and `compose.yaml` of the release `version`.
    pub(super) async fn files(&self, version: Version) -> Result<(Vec<u8>, Vec<u8>), Failure> {
        let file = async |name: &str| {
            let url = format!("{}/v{version}/{name}", self.files);
            self.get(&url, FILE_BYTES).await.map_err(|e| match e {
                Missed::NotThere => Failure {
                    class: Class::NotFound,
                    problem: Box::new(ProblemDoc::not_found(
                        Sought::Release,
                        format!("there is no {name} of a release {version}"),
                        format!("{PAGE} has no such release or file; nothing was changed"),
                        vec!["bigbrotr upgrade".into()],
                    )),
                },
                Missed::Failed(why) => {
                    unavailable(&format!("{name} of the release {version}"), why)
                }
            })
        };
        Ok((file(SUMS).await?, file(COMPOSE).await?))
    }

    async fn get(&self, url: &str, most: usize) -> Result<Vec<u8>, Missed> {
        tokio::time::timeout(WITHIN, self.follow(url, most))
            .await
            .unwrap_or_else(|_| {
                let secs = WITHIN.as_secs();
                Err(Missed::Failed(format!("no whole answer in {secs} s")))
            })
    }

    /// The body of the last answer behind `url`, of `most` bytes at most.
    async fn follow(&self, url: &str, most: usize) -> Result<Vec<u8>, Missed> {
        let failed = |why: &str| Missed::Failed(why.to_owned());
        let mut at: Uri = url.parse().map_err(|_| failed("the URL is not valid"))?;
        for _ in 0..=REDIRECTS {
            let request = Request::get(at.clone())
                .header(USER_AGENT, bigbrotr_net::USER_AGENT)
                .body(Full::default())
                .map_err(|_| failed("the request is not valid"))?;
            let answer = self.client.request(request).await;
            let answer = answer.map_err(|_| failed("no answer"))?;
            let status = answer.status();
            if status.is_redirection() {
                let to = answer.headers().get(LOCATION).and_then(|v| v.to_str().ok());
                at = redirected(&at, to.unwrap_or_default()).map_err(failed)?;
                continue;
            }
            if status == StatusCode::NOT_FOUND {
                return Err(Missed::NotThere);
            }
            if status != StatusCode::OK {
                return Err(Missed::Failed(format!("HTTP {}", status.as_u16())));
            }
            let body = Limited::new(answer.into_body(), most).collect().await;
            return body.map(|b| b.to_bytes().to_vec()).map_err(|_| {
                Missed::Failed(format!("the answer ended early or is over {most} bytes"))
            });
        }
        Err(failed("too many redirects"))
    }
}

/// The URL that `to`, the `Location` of the answer of `at`, names. A redirect never leaves HTTPS.
pub(super) fn redirected(at: &Uri, to: &str) -> Result<Uri, &'static str> {
    let whole = if to.starts_with('/') && !to.starts_with("//") {
        let host = at.authority().map_or("", |a| a.as_str());
        format!("{}://{host}{to}", at.scheme_str().unwrap_or("https"))
    } else {
        to.to_owned()
    };
    let next: Uri = whole.parse().map_err(|_| "a redirect to no URL")?;
    match (at.scheme_str(), next.scheme_str(), next.host()) {
        (_, None, _) | (_, _, None) => Err("a redirect to no URL"),
        (Some(from), Some(to), _) if to == "https" || to == from => Ok(next),
        _ => Err("a redirect that leaves HTTPS"),
    }
}

fn unavailable(what: &str, why: String) -> Failure {
    Failure::unavailable(
        ProblemType::ReleaseUnavailable,
        format!("GitHub did not give {what}"),
        format!("{why}; nothing was changed"),
        vec![format!("curl -I https://{PAGE}")],
    )
}
