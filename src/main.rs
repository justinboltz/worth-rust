use anyhow::Context;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "worth=info,tower_http=info".into()),
        )
        .init();
    let mut args = std::env::args().skip(1);
    if let Some(command) = args.next() {
        anyhow::ensure!(
            matches!(command.as_str(), "migrate" | "check") && args.next().is_none(),
            "Usage: worth [check|migrate]"
        );
        let state = worth::web::AppState::configured()?;
        if command == "migrate" {
            worth::db::initialize(&state.pool).await?;
        }
        state.preflight().await?;
        tracing::info!("Worth preflight passed");
        state.pool.close().await;
        return Ok(());
    }
    let state = worth::web::AppState::from_env().await?;
    let bind = std::env::var("BIND_ADDRESS").unwrap_or_else(|_| "127.0.0.1:3001".into());
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .context("binding Worth server")?;
    tracing::info!(%bind, "Worth is ready");
    let pool = state.pool.clone();
    let cleanup = tokio::spawn(async move {
        let mut timer = tokio::time::interval(std::time::Duration::from_secs(900));
        loop {
            timer.tick().await;
            if worth::db::cleanup_expired(&pool).await.is_err() {
                tracing::warn!("Could not clear expired sessions and previews");
            }
        }
    });
    let worker = tokio::spawn(worth::plaid::worker(state.clone()));
    axum::serve(listener, worth::web::router(state))
        .with_graceful_shutdown(shutdown())
        .await?;
    worker.abort();
    cleanup.abort();
    Ok(())
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate()).expect("register SIGTERM");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("Draining Worth requests");
}
