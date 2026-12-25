//! The bootstrap file, read once at start.
use anyhow::{bail, Context, Result};
use serde::Deserialize;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "d_listen")]
    pub listen: String,
    pub database_url: String,
    pub timezone: String,
    /// Address of the console as the browser sees it. Needed for provider sign-in.
    #[serde(default)]
    pub public_url: String,
    pub admin: Admin,
    pub secrets: Secrets,
    pub identities: Vec<Identity>,
    /// Extended-property keys of other mirrors (by default the Python cal-mirror, up to 0.2) whose leftover holds must not be read as bookings.
    #[serde(default = "d_legacy")]
    pub legacy_markers: Vec<String>,
    /// Development only: permits http:// calendars and unencrypted SMTP.
    #[serde(default)]
    pub allow_insecure: bool,
    /// Development only: serve the console from seeded data and do no polling or sending.
    #[serde(default)]
    pub demo: bool,
    #[serde(default)]
    pub endpoints: Endpoints,
}

#[derive(Clone, Deserialize)]
pub struct Admin {
    /// `namespace/name` of a secret whose `password_hash` key holds an argon2id hash.
    pub password_hash_secret: String,
}

#[derive(Clone, Deserialize)]
pub struct Secrets {
    pub provider: String,
    #[serde(default)]
    pub namespace: String,
    /// Directory for the file provider.
    #[serde(default)]
    pub path: String,
}

#[derive(Clone, Deserialize)]
pub struct Identity {
    pub address: String,
    pub smtp_secret: String,
    #[serde(default)]
    pub default_category: String,
}

/// Provider addresses. Only tests change these.
#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct Endpoints {
    pub google_api: String,
    pub google_auth: String,
    pub google_token: String,
    pub graph_api: String,
    pub ms_login: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            google_api: "https://www.googleapis.com/calendar/v3".into(),
            google_auth: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            google_token: "https://oauth2.googleapis.com/token".into(),
            graph_api: "https://graph.microsoft.com/v1.0".into(),
            ms_login: "https://login.microsoftonline.com".into(),
        }
    }
}

fn d_listen() -> String {
    "0.0.0.0:8080".into()
}
fn d_legacy() -> Vec<String> {
    vec!["cal_mirror_source".into()]
}

impl Config {
    pub fn load(path: &str) -> Result<Config> {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {path}"))?;
        Self::from_yaml(&text)
    }
    pub fn from_yaml(text: &str) -> Result<Config> {
        let mut c: Config = serde_yaml_ng::from_str(text).context("the bootstrap file is not valid")?;
        c.timezone.parse::<chrono_tz::Tz>().map_err(|_| anyhow::anyhow!("unknown timezone {}", c.timezone))?;
        if c.identities.is_empty() {
            bail!("at least one identity is required");
        }
        for i in &mut c.identities {
            i.address = i.address.trim().to_lowercase();
        }
        c.public_url = c.public_url.trim_end_matches('/').to_string();
        Ok(c)
    }
}
