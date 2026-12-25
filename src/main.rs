use anyhow::{bail, Context, Result};
use argon2::{Argon2, PasswordHasher};
use std::io::Read;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("hash-password") => {
            let mut p = String::new();
            std::io::stdin().read_to_string(&mut p)?;
            let p = p.trim_end_matches(['\n', '\r']);
            if p.is_empty() {
                bail!("give the password on standard input");
            }
            println!("{}", Argon2::default().hash_password(p.as_bytes()).map_err(|e| anyhow::anyhow!("{e}"))?);
            Ok(())
        }
        Some("--help" | "-h") => {
            println!("cal-mirror [CONFIG]          run the service (default: $CAL_MIRROR_CONFIG or /config/cal-mirror.yaml)\ncal-mirror hash-password     read a password on standard input and print its argon2id hash");
            Ok(())
        }
        other => run(other.map(str::to_string)).await,
    }
}

async fn run(path: Option<String>) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt().json().with_env_filter(filter).init();
    let path = path.or_else(|| std::env::var("CAL_MIRROR_CONFIG").ok()).unwrap_or_else(|| "/config/cal-mirror.yaml".into());
    let cfg = cal_mirror::config::Config::load(&path)?;
    let (listen, demo) = (cfg.listen.clone(), cfg.demo);
    let engine = cal_mirror::build(cfg).await?;
    if demo {
        cal_mirror::demo::seed(&engine.db).await?;
    } else {
        engine.start();
    }
    let l = tokio::net::TcpListener::bind(&listen).await.with_context(|| format!("cannot listen on {listen}"))?;
    tracing::info!(listen, demo, "cal-mirror is running");
    axum::serve(l, cal_mirror::web::router(engine.clone())).with_graceful_shutdown(stop()).await?;
    // Wait for the write under way, so that its result is stored.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(20), engine.lock.lock()).await;
    tracing::info!("cal-mirror has stopped");
    Ok(())
}

async fn stop() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signals work");
    tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
}
