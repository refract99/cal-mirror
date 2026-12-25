//! OAuth for Google and Microsoft: sign-in, code exchange, and access tokens from refresh tokens.
use super::{send_json, AErr, ARes, Http};
use crate::config::Endpoints;
use crate::secrets::{SecretStore, Values};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

#[derive(Default)]
pub struct TokenCache {
    pub tokens: Mutex<HashMap<String, (String, Instant)>>,
    /// Known expiry of each source's stored credential, Unix seconds.
    pub expiry: std::sync::Mutex<HashMap<String, i64>>,
}

#[derive(Clone)]
pub struct Auth {
    pub http: Arc<Http>,
    pub secrets: Arc<SecretStore>,
    pub cache: Arc<TokenCache>,
    pub source_id: String,
    pub secret_ref: String,
    pub google: bool,
    pub endpoints: Endpoints,
}

pub fn token_url(google: bool, e: &Endpoints, v: &Values) -> String {
    if google {
        e.google_token.clone()
    } else {
        format!("{}/{}/oauth2/v2.0/token", e.ms_login, v.get("tenant").map_or("common", |s| s))
    }
}

/// Read-only access unless cal-mirror will write to this calendar.
pub fn scope(google: bool, write: bool) -> &'static str {
    match (google, write) {
        (true, true) => "https://www.googleapis.com/auth/calendar",
        (true, false) => "https://www.googleapis.com/auth/calendar.readonly",
        (false, true) => "offline_access Calendars.ReadWrite",
        (false, false) => "offline_access Calendars.Read",
    }
}

pub fn authorize_url(google: bool, e: &Endpoints, v: &Values, redirect: &str, state: &str, challenge: &str, write: bool) -> ARes<String> {
    let base = if google { e.google_auth.clone() } else { format!("{}/{}/oauth2/v2.0/authorize", e.ms_login, v.get("tenant").map_or("common", |s| s)) };
    let id = v.get("client_id").ok_or_else(|| AErr::Other("the secret has no value named client_id".into()))?;
    let mut u = url::Url::parse(&base).map_err(|_| AErr::Other("the sign-in address is not valid".into()))?;
    u.query_pairs_mut()
        .append_pair("client_id", id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", redirect)
        .append_pair("scope", scope(google, write))
        .append_pair("state", state)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256");
    // The owner has several accounts, so the provider must not pick one by itself.
    if google {
        u.query_pairs_mut().append_pair("access_type", "offline").append_pair("prompt", "consent select_account");
    } else {
        u.query_pairs_mut().append_pair("prompt", "select_account");
    }
    Ok(u.into())
}

/// A finished sign-in that is not stored yet.
pub struct Granted {
    access: String,
    refresh: String,
    expires: Option<i64>,
}

/// Stands for the account's main calendar in a choice.
pub const MAIN: &str = "primary";

#[derive(Clone, Debug, Default)]
pub struct Account {
    pub address: String,
    pub calendars: Vec<Calendar>,
}

#[derive(Clone, Debug)]
pub struct Calendar {
    pub id: String,
    pub name: String,
    pub main: bool,
    pub write: bool,
}

fn expiry(j: &serde_json::Value) -> Option<i64> {
    j["refresh_token_expires_in"].as_i64().map(|s| crate::db::now() + s)
}

impl Auth {
    async fn call(&self, v: &Values, mut form: Vec<(&str, String)>) -> ARes<serde_json::Value> {
        let need = |k: &str| v.get(k).cloned().ok_or_else(|| AErr::Other(format!("the secret has no value named {k}")));
        form.push(("client_id", need("client_id")?));
        form.push(("client_secret", need("client_secret")?));
        let url = token_url(self.google, &self.endpoints, v);
        self.http.check(&url)?;
        let r = self.http.client.post(url).form(&form).send().await?;
        if r.status().is_client_error() && r.status().as_u16() != 429 {
            let j: serde_json::Value = r.json().await.unwrap_or_default();
            return Err(AErr::Auth(match j["error"].as_str() {
                Some("invalid_grant") => "the sign-in has expired or was revoked; sign in again".into(),
                Some(e) => format!("sign-in failed: {}", e.chars().take(60).collect::<String>()),
                None => "sign-in failed".into(),
            }));
        }
        if r.status().as_u16() == 429 {
            return Err(AErr::RateLimited(super::retry_after(&r)));
        }
        Ok(r.error_for_status()?.json().await?)
    }

    /// Trade the code of a finished sign-in for access. Nothing is stored before `keep`, so that
    /// the account can be looked at first.
    pub async fn exchange(&self, code: &str, redirect: &str, verifier: &str) -> ARes<Granted> {
        let v = self.secrets.get(&self.secret_ref).await.map_err(|e| AErr::Other(e.to_string()))?;
        let j = self
            .call(
                &v,
                vec![("grant_type", "authorization_code".into()), ("code", code.into()), ("redirect_uri", redirect.into()), ("code_verifier", verifier.into())],
            )
            .await?;
        let refresh = j["refresh_token"].as_str().ok_or_else(|| AErr::Auth("the provider did not return a lasting sign-in".into()))?;
        let access = j["access_token"].as_str().ok_or_else(|| AErr::Auth("the provider returned no access".into()))?;
        Ok(Granted { access: access.into(), refresh: refresh.into(), expires: expiry(&j) })
    }

    pub async fn keep(&self, g: &Granted) -> ARes<()> {
        self.store(&g.refresh, g.expires).await
    }

    /// The account behind a sign-in and its calendars: of `new`, or of the stored one.
    pub async fn calendars(&self, new: Option<&Granted>) -> ARes<Account> {
        let t = match new {
            Some(g) => g.access.clone(),
            None => self.token().await?,
        };
        let u = if self.google {
            format!("{}/users/me/calendarList?maxResults=250", self.endpoints.google_api.trim_end_matches('/'))
        } else {
            format!("{}/me/calendars?$top=100", self.endpoints.graph_api)
        };
        let j = send_json(self.http.client.get(self.http.check(&u)?).bearer_auth(t)).await?;
        let s = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
        let mut out = Account::default();
        for c in j[if self.google { "items" } else { "value" }].as_array().into_iter().flatten() {
            let main = c[if self.google { "primary" } else { "isDefaultCalendar" }] == true;
            let (name, owner, write) = if self.google {
                (
                    c["summaryOverride"].as_str().map_or(s(&c["summary"]), str::to_string),
                    s(&c["id"]),
                    matches!(c["accessRole"].as_str(), Some("owner" | "writer")),
                )
            } else {
                (s(&c["name"]), s(&c["owner"]["address"]), c["canEdit"] != false)
            };
            if main {
                out.address = owner.to_lowercase();
            }
            out.calendars.push(Calendar { id: if main { MAIN.into() } else { s(&c["id"]) }, name, main, write });
        }
        if out.address.is_empty() {
            return Err(AErr::Other("the provider did not say which account this is".into()));
        }
        out.calendars.sort_by_key(|c| (!c.main, c.name.to_lowercase()));
        Ok(out)
    }

    async fn store(&self, refresh: &str, exp: Option<i64>) -> ARes<()> {
        let mut new = Values::from([("refresh_token".to_string(), refresh.to_string())]);
        new.insert("expires_at".into(), exp.and_then(|e| chrono::DateTime::from_timestamp(e, 0)).map(|d| d.to_rfc3339()).unwrap_or_default());
        self.secrets.update(&self.secret_ref, new).await.map_err(|e| AErr::Other(e.to_string()))
    }

    async fn token(&self) -> ARes<String> {
        let mut c = self.cache.tokens.lock().await;
        if let Some((t, until)) = c.get(&self.source_id) {
            if *until > Instant::now() {
                return Ok(t.clone());
            }
        }
        let v = self.secrets.get(&self.secret_ref).await.map_err(|e| AErr::Other(e.to_string()))?;
        let old = v.get("refresh_token").filter(|t| !t.is_empty()).cloned().ok_or_else(|| AErr::Auth("not signed in yet".into()))?;
        let j = self.call(&v, vec![("grant_type", "refresh_token".into()), ("refresh_token", old.clone())]).await?;
        let mut exp = v.get("expires_at").and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d| d.timestamp());
        if let Some(n) = expiry(&j) {
            exp = Some(n);
        }
        // Microsoft rotates refresh tokens; keep the newest.
        if let Some(n) = j["refresh_token"].as_str().filter(|n| *n != old) {
            self.store(n, exp).await?;
        }
        let mut e = self.cache.expiry.lock().unwrap();
        match exp {
            Some(x) => e.insert(self.source_id.clone(), x),
            None => e.remove(&self.source_id),
        };
        drop(e);
        let t = j["access_token"].as_str().ok_or_else(|| AErr::Auth("the provider returned no access".into()))?.to_string();
        let life = j["expires_in"].as_u64().unwrap_or(3600).saturating_sub(120).max(30);
        c.insert(self.source_id.clone(), (t.clone(), Instant::now() + Duration::from_secs(life)));
        Ok(t)
    }

    /// Send an authenticated request, renewing the access token once if it is refused.
    pub async fn send(&self, make: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder) -> ARes<serde_json::Value> {
        let t = self.token().await?;
        match send_json(make(&self.http.client).bearer_auth(&t)).await {
            Err(AErr::Auth(m)) if m.contains("rejected") => {
                self.cache.tokens.lock().await.remove(&self.source_id);
                let t = self.token().await?;
                send_json(make(&self.http.client).bearer_auth(&t)).await
            }
            r => r,
        }
    }
}
