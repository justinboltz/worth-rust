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
    let bind = worth::hosting::bind_address(
        std::env::var("BIND_ADDRESS").ok().as_deref(),
        std::env::var("PORT").ok().as_deref(),
    )?;
    let state = worth::web::AppState::from_env().await?;
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .context("binding Worth server")?;
    tracing::info!(%bind, "Worth is ready");
    let worker = tokio::spawn(worth::plaid::worker(state.clone()));
    axum::serve(listener, worth::web::router(state))
        .with_graceful_shutdown(worth::hosting::shutdown_signal())
        .await?;
    worker.abort();
    Ok(())
}
