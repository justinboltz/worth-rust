use anyhow::{Context, Result, bail};

/// A hosting platform supplies PORT; explicit local bind settings still win.
pub fn bind_address(explicit: Option<&str>, port: Option<&str>) -> Result<String> {
    if let Some(address) = explicit {
        if address.trim().is_empty() {
            bail!("BIND_ADDRESS must not be empty");
        }
        return Ok(address.to_owned());
    }
    match port {
        Some(value) => {
            let port = value
                .parse::<u16>()
                .context("PORT must be a valid TCP port")?;
            if port == 0 {
                bail!("PORT must not be zero");
            }
            Ok(format!("0.0.0.0:{port}"))
        }
        None => Ok("127.0.0.1:3001".into()),
    }
}

pub async fn shutdown_signal() {
    let interrupt = async {
        tokio::signal::ctrl_c()
            .await
            .expect("register interrupt signal handler");
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("register termination signal handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = interrupt => {},
        _ = terminate => {},
    }
    tracing::info!("Worth is shutting down");
}
