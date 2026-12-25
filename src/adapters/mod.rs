//! One adapter per provider type, all with the same small interface.
pub mod caldav;
pub mod feed;
pub mod google;
pub mod m365;
pub mod oauth;

use crate::config::Config;
use crate::db::Source;
use crate::ics::Cal;
use crate::secrets::SecretStore;
use async_trait::async_trait;
use reqwest::{RequestBuilder, Response, StatusCode};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum AErr {
    #[error("{0}")]
    Auth(String),
    #[error("not found")]
    NotFound,
    #[error("the item changed at the same time")]
    Conflict,
    #[error("the provider asked to wait {} s", .0.as_secs())]
    RateLimited(Duration),
    #[error("the sync marker is no longer valid")]
    MarkerGone,
    #[error("{0}")]
    Other(String),
}
pub type ARes<T> = Result<T, AErr>;

impl From<reqwest::Error> for AErr {
    fn from(e: reqwest::Error) -> Self {
        // The address can itself be a secret (feed links), so it never reaches a message.
        let e = e.without_url();
        AErr::Other(if e.is_timeout() {
            "the server did not answer in time".into()
        } else if e.is_connect() {
            "cannot connect to the server".into()
        } else {
            format!("request failed: {e}")
        })
    }
}

/// What cal-mirror stamps on everything it writes.
#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    pub kind: String,
    pub link: String,
}

#[derive(Clone, Debug)]
pub struct Remote {
    pub id: String,
    pub version: String,
    pub marker: Option<Marker>,
    /// As read. CalDAV documents are not yet normalised, so that unknown content survives a write.
    pub cal: Cal,
    /// The owner declined this event in the source calendar.
    pub declined: bool,
    /// Not a booking: written by an older mirror, or a pseudo-event such as a working location.
    pub skip: bool,
    /// The owner's address on this calendar, when they are a guest here and someone else organises.
    pub invited: Option<String>,
}

#[derive(Debug)]
pub enum Change {
    Upsert(Box<Remote>),
    Removed(String),
}

#[derive(Debug)]
pub struct Changes {
    pub items: Vec<Change>,
    pub marker: String,
    /// Set when `items` is a complete listing of everything that ends after this time.
    pub full_since: Option<i64>,
}

#[async_trait]
pub trait Adapter: Send + Sync {
    /// Changes since a marker, or a complete listing when there is none.
    async fn changes_since(&self, marker: Option<&str>) -> ARes<Changes>;
    async fn get(&self, id: &str) -> ARes<Option<Remote>>;
    /// The id a new item will have, so that it can be stored before the write.
    fn new_id(&self, link: &str) -> String;
    /// Create or replace. Safe to repeat after a crash. Returns the final id and version.
    async fn put(&self, id: &str, cal: &Cal, marker: &Marker, if_version: Option<&str>) -> ARes<(String, String)>;
    /// Deleting something that is already gone succeeds.
    async fn delete(&self, id: &str) -> ARes<()>;
    /// Set the owner's answer, for the whole event or one occurrence, and have the provider tell the organizer.
    async fn respond(&self, _id: &str, _slot: Option<chrono::DateTime<chrono::Utc>>, _status: &str) -> ARes<()> {
        Err(AErr::Other("this calendar takes no answers".into()))
    }
    /// One authenticated read; returns the calendar's name.
    async fn test(&self) -> ARes<String>;
}

pub struct Http {
    pub client: reqwest::Client,
    pub insecure: bool,
}

impl Http {
    pub fn new(insecure: bool) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(10))
            .user_agent("cal-mirror")
            .https_only(!insecure)
            .build()
            .expect("the HTTP client builds");
        Http { client, insecure }
    }
    pub fn check(&self, url: &str) -> ARes<url::Url> {
        let u = url::Url::parse(url).map_err(|_| AErr::Other("the address in the secret is not valid".into()))?;
        if u.scheme() != "https" && !(self.insecure && u.scheme() == "http") {
            return Err(AErr::Other("only https:// addresses are allowed".into()));
        }
        Ok(u)
    }
}

pub fn retry_after(r: &Response) -> Duration {
    let v = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).unwrap_or("");
    let secs = v
        .parse::<u64>()
        .ok()
        .or_else(|| httpdate::parse_http_date(v).ok().and_then(|t| t.duration_since(std::time::SystemTime::now()).ok()).map(|d| d.as_secs() + 1));
    Duration::from_secs(secs.unwrap_or(30).clamp(1, 3600))
}

/// Send a JSON request to Google or Microsoft and sort the failures.
pub async fn send_json(req: RequestBuilder) -> ARes<serde_json::Value> {
    let r = req.send().await?;
    let s = r.status();
    if s.is_success() {
        if s == StatusCode::NO_CONTENT || r.content_length() == Some(0) {
            return Ok(serde_json::Value::Null);
        }
        let b = r.bytes().await?;
        return if b.is_empty() {
            Ok(serde_json::Value::Null)
        } else {
            serde_json::from_slice(&b).map_err(|_| AErr::Other("the provider sent an unreadable answer".into()))
        };
    }
    let wait = retry_after(&r);
    let body: serde_json::Value = r.json().await.unwrap_or_default();
    let code = body["error"]["code"].as_str().unwrap_or("").to_string();
    let reason = body["error"]["errors"][0]["reason"].as_str().unwrap_or("").to_string();
    Err(match s.as_u16() {
        429 => AErr::RateLimited(wait),
        403 if reason.to_lowercase().contains("ratelimit") || reason == "quotaExceeded" => AErr::RateLimited(wait),
        503 if wait.as_secs() != 30 => AErr::RateLimited(wait),
        401 => AErr::Auth("the provider rejected the sign-in".into()),
        403 => AErr::Auth("the sign-in does not allow this calendar or action".into()),
        404 => AErr::NotFound,
        410 if reason == "deleted" => AErr::NotFound,
        410 => AErr::MarkerGone,
        409 | 412 => AErr::Conflict,
        400 if code.eq_ignore_ascii_case("SyncStateNotFound") || code.eq_ignore_ascii_case("SyncStateInvalid") => AErr::MarkerGone,
        n => AErr::Other(format!("the provider answered {n} {}", if reason.is_empty() { code } else { reason }).trim().to_string()),
    })
}

/// Shared parts from which adapters are built.
pub struct Factory {
    pub http: Arc<Http>,
    pub secrets: Arc<SecretStore>,
    pub tokens: Arc<oauth::TokenCache>,
    pub cfg: Arc<Config>,
}

impl Factory {
    pub fn auth(&self, s: &Source) -> oauth::Auth {
        oauth::Auth {
            http: self.http.clone(),
            secrets: self.secrets.clone(),
            cache: self.tokens.clone(),
            source_id: s.id.clone(),
            secret_ref: s.secret_ref.clone(),
            google: s.kind == "google",
            endpoints: self.cfg.endpoints.clone(),
        }
    }

    pub async fn build(&self, s: &Source) -> ARes<Box<dyn Adapter>> {
        let v = self.secrets.get(&s.secret_ref).await.map_err(|e| AErr::Other(e.to_string()))?;
        let need = |k: &str| v.get(k).filter(|x| !x.is_empty()).cloned().ok_or_else(|| AErr::Other(format!("the secret has no value named {k}")));
        Ok(match s.kind.as_str() {
            "caldav" => {
                let addrs = self.cfg.identities.iter().map(|i| i.address.clone()).collect();
                Box::new(caldav::CalDav::new(self.http.clone(), &need("url")?, need("username")?, need("password")?, addrs)?)
            }
            "feed" => {
                let addrs = self.cfg.identities.iter().map(|i| i.address.clone()).collect();
                Box::new(feed::Feed::new(self.http.clone(), &need("link").or_else(|_| need("url"))?, addrs)?)
            }
            "google" | "m365" => {
                need("refresh_token").map_err(|_| AErr::Auth("not signed in yet".into()))?;
                if s.confirmed == 0 {
                    return Err(AErr::Other("choose the calendar and press Save first".into()));
                }
                let auth = self.auth(s);
                if s.kind == "google" {
                    let cal = if s.calendar_ref.is_empty() { "primary" } else { &s.calendar_ref };
                    Box::new(google::Google { auth, calendar: cal.into(), legacy: self.cfg.legacy_markers.clone(), invites: s.is_outside() })
                } else {
                    Box::new(m365::M365 { auth, calendar: s.calendar_ref.clone() })
                }
            }
            k => return Err(AErr::Other(format!("unknown source type {k}"))),
        })
    }
}
