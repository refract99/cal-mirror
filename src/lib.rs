//! cal-mirror keeps one self-hosted calendar consistent with every other calendar its owner uses.
pub mod adapters;
pub mod answers;
pub mod call;
pub mod config;
pub mod db;
pub mod demo;
pub mod engine;
pub mod filing;
pub mod guests;
pub mod ics;
pub mod itip;
pub mod jobs;
pub mod mail;
pub mod metrics;
pub mod rules;
pub mod secrets;
pub mod titles;
pub mod tz;
pub mod web;

use anyhow::{Context, Result};
use std::sync::Arc;

/// Open the database, sync the bootstrap file into it, and assemble the service.
pub async fn build(cfg: config::Config) -> Result<Arc<engine::Engine>> {
    // `ring` keeps the build free of cmake and C++; the deprecation only notes its lack of post-quantum key exchange.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    tz::set_default(cfg.timezone.parse().map_err(|_| anyhow::anyhow!("unknown timezone"))?);
    let db = db::Db::open(&cfg.database_url).await?;
    let mut tx = db.pool.begin().await?;
    sqlx::query("DELETE FROM identities").execute(&mut *tx).await?;
    for (i, id) in cfg.identities.iter().enumerate() {
        sqlx::query("INSERT INTO identities (address, smtp_secret_ref, default_category, position) VALUES ($1,$2,$3,$4)")
            .bind(&id.address)
            .bind(&id.smtp_secret)
            .bind(&id.default_category)
            .bind(i as i64)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO settings (key, value) VALUES ('notify', $1) ON CONFLICT (key) DO NOTHING")
        .bind(&cfg.identities[0].address)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let secrets = secrets::SecretStore::new(&cfg.secrets).await.context("cannot set up secrets")?;
    let cfg = Arc::new(cfg);
    let factory =
        adapters::Factory { http: Arc::new(adapters::Http::new(cfg.allow_insecure)), secrets: Arc::new(secrets), tokens: Default::default(), cfg: cfg.clone() };
    let e = Arc::new(engine::Engine::new(db, cfg, factory));
    e.recover_mail().await?;
    Ok(e)
}
