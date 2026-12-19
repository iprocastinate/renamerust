use anyhow::Result;
use autorename_rs::config::AppConfig;
use autorename_rs::db::Database;
use autorename_rs::handlers::{BotContext, run_update_loop};
use autorename_rs::telegram::TelegramCluster;
use autorename_rs::telegram::access::AccessController;
use autorename_rs::web::{WebState, serve_web};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cfg = AppConfig::from_env();
    info!(
        ram_mb = cfg.profile.detected_ram_mb,
        tier = cfg.profile.tier.as_str(),
        source = cfg.profile.ram_detection_source,
        webhook_port = cfg.webhook_port,
        "AutoRename-RS initialized"
    );

    if cfg.anti_bypass_secret_is_ephemeral {
        warn!("ANTI_BYPASS_SECRET is not set; using ephemeral secret for this process.");
    }

    cfg.validate()?;

    let healthy = Arc::new(AtomicBool::new(true));
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    // 1. Start Axum Web Server (/health, /ping, /stats, /ddl/status, /verify, /api/resolve)
    let web_handle = if cfg.webhook {
        let probe_flag = Arc::clone(&healthy);
        let state = WebState::new(
            cfg.clone(),
            Arc::new(move || probe_flag.load(Ordering::Relaxed)),
        );
        let web_rx = shutdown_rx.clone();
        Some(tokio::spawn(async move {
            if let Err(err) = serve_web(state, web_rx).await {
                tracing::error!(error = %err, "Axum web server terminated with error");
            }
        }))
    } else {
        None
    };

    // 2. Connect MongoDB & ensure idempotent indexes
    let db = Database::connect(&cfg.db_url, &cfg.db_name, cfg.default_token).await?;
    db.ensure_indexes().await?;

    // 3. Sync dynamic admins from DB
    let access = Arc::new(AccessController::new(&cfg));
    if let Ok(db_admins) = db.get_admin_ids().await {
        access.sync_admins(&db_admins).await;
    }

    // 4. Connect MTProto primary bot + WORKER_TOKENS pool + optional 4GB companion session
    let db_session = db.get_variable("USER_SESSION_STRING", "").await.ok();
    let mut cluster = TelegramCluster::connect(&cfg, db_session.as_deref()).await?;
    let ctx = BotContext::from_cluster(cfg, db, access, &cluster);
    let updates_rx = std::mem::replace(
        &mut cluster.primary_updates,
        tokio::sync::mpsc::channel(1).1,
    );

    info!(
        workers = cluster.workers.len(),
        companion_4gb = cluster.companion.is_some(),
        "AutoRename-RS fully online; starting MTProto update loop"
    );

    let loop_rx = shutdown_rx.clone();
    let mut update_handle = tokio::spawn(async move {
        run_update_loop(ctx, updates_rx, loop_rx).await
    });

    // Wait for Ctrl+C / SIGTERM or unexpected update loop termination
    let mut fatal_err: Option<anyhow::Error> = None;
    tokio::select! {
        res = tokio::signal::ctrl_c() => {
            res?;
            info!("Shutdown signal received; shutting down gracefully...");
        }
        join_res = &mut update_handle => {
            match join_res {
                Ok(Ok(())) => warn!("MTProto update loop exited unexpectedly"),
                Ok(Err(err)) => {
                    tracing::error!(error = %err, "MTProto update loop terminated with error");
                    fatal_err = Some(err);
                }
                Err(join_err) => {
                    tracing::error!(error = %join_err, "MTProto update loop task panicked");
                    fatal_err = Some(anyhow::anyhow!("MTProto update loop panicked: {join_err}"));
                }
            }
        }
    }

    healthy.store(false, Ordering::Relaxed);
    let _ = shutdown_tx.send(true);
    if !update_handle.is_finished() {
        let _ = update_handle.await;
    }
    cluster.shutdown();
    if let Some(handle) = web_handle {
        let _ = handle.await;
    }
    info!("AutoRename-RS shutdown complete");
    if let Some(err) = fatal_err {
        return Err(err);
    }
    Ok(())
}
