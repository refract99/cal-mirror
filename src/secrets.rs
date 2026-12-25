//! Secret values, from Kubernetes or from files. Never stored or logged.
use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

pub type Values = BTreeMap<String, String>;

enum Provider {
    Kube { client: kube::Client, namespace: String },
    File(PathBuf),
}

pub struct SecretStore {
    provider: Provider,
    cache: Mutex<HashMap<String, (Instant, Values)>>,
}

fn split(r: &str) -> Result<(&str, &str)> {
    let ok = |s: &str| {
        !s.is_empty() && s.len() < 254 && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
    };
    match r.split_once('/') {
        Some((ns, name)) if ok(ns) && ok(name) => Ok((ns, name)),
        _ => bail!("a secret is written as namespace/name"),
    }
}

impl SecretStore {
    pub async fn new(cfg: &crate::config::Secrets) -> Result<Self> {
        let provider = match cfg.provider.as_str() {
            "kubernetes" => {
                let client = kube::Client::try_default().await.context("cannot reach the Kubernetes API")?;
                let namespace = if cfg.namespace.is_empty() { client.default_namespace().to_string() } else { cfg.namespace.clone() };
                Provider::Kube { client, namespace }
            }
            "file" => Provider::File(PathBuf::from(if cfg.path.is_empty() { "secrets" } else { &cfg.path })),
            p => bail!("unknown secrets provider {p}"),
        };
        Ok(SecretStore { provider, cache: Mutex::new(HashMap::new()) })
    }

    fn api(client: &kube::Client, own: &str, ns: &str) -> Result<kube::Api<k8s_openapi::api::core::v1::Secret>> {
        if ns != own {
            bail!("only secrets in the namespace {own} can be read");
        }
        Ok(kube::Api::namespaced(client.clone(), ns))
    }

    pub async fn get(&self, r: &str) -> Result<Values> {
        let (ns, name) = split(r)?;
        if let Some((at, v)) = self.cache.lock().await.get(r) {
            if at.elapsed() < Duration::from_secs(60) {
                return Ok(v.clone());
            }
        }
        let v: Values = match &self.provider {
            Provider::Kube { client, namespace } => {
                let s = Self::api(client, namespace, ns)?.get(name).await.map_err(|e| match e {
                    kube::Error::Api(s) if s.code == 404 => anyhow::anyhow!("the secret {r} does not exist"),
                    _ => anyhow::anyhow!("cannot read the secret {r}"),
                })?;
                s.data.unwrap_or_default().into_iter().map(|(k, v)| (k, String::from_utf8_lossy(&v.0).trim().to_string())).collect()
            }
            Provider::File(dir) => {
                let p = dir.join(ns).join(format!("{name}.yaml"));
                let t = tokio::fs::read_to_string(&p).await.map_err(|_| anyhow::anyhow!("the secret {r} does not exist"))?;
                serde_yaml_ng::from_str(&t).map_err(|_| anyhow::anyhow!("the secret {r} is not a list of text values"))?
            }
        };
        self.cache.lock().await.insert(r.into(), (Instant::now(), v.clone()));
        Ok(v)
    }

    pub fn forget(&self, r: &str) {
        if let Ok(mut c) = self.cache.try_lock() {
            c.remove(r);
        }
    }

    /// Merge values into an existing secret.
    pub async fn update(&self, r: &str, new: Values) -> Result<()> {
        let (ns, name) = split(r)?;
        match &self.provider {
            Provider::Kube { client, namespace } => {
                let patch = serde_json::json!({ "stringData": new });
                Self::api(client, namespace, ns)?
                    .patch(name, &kube::api::PatchParams::default(), &kube::api::Patch::Merge(&patch))
                    .await
                    .map_err(|_| anyhow::anyhow!("cannot update the secret {r}"))?;
            }
            Provider::File(dir) => {
                self.cache.lock().await.remove(r);
                let mut v = self.get(r).await?;
                v.extend(new);
                let p = dir.join(ns).join(format!("{name}.yaml"));
                let tmp = p.with_extension("tmp");
                tokio::fs::write(&tmp, serde_yaml_ng::to_string(&v)?).await?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).await?;
                }
                tokio::fs::rename(&tmp, &p).await?;
            }
        }
        self.cache.lock().await.remove(r);
        Ok(())
    }
}
