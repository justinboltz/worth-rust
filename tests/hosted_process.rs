#![cfg(unix)]

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use sqlx::postgres::PgPoolOptions;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn hosted_process_uses_platform_port_secure_cookies_and_sigterm() -> Result<()> {
    let admin_url = std::env::var("WORTH_TEST_ADMIN_URL")
        .unwrap_or_else(|_| "postgresql://localhost/postgres".into());
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&admin_url)
        .await?;
    let database = format!("worth_rust_test_{}", uuid::Uuid::new_v4().simple());
    let working_directory = std::env::temp_dir().join(&database);
    std::fs::create_dir(&working_directory)?;
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&admin)
        .await?;
    let result: Result<()> = async {
        let mut database_url: url::Url = admin_url.parse()?;
        database_url.set_path(&database);
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            listener.local_addr()?.port()
        };
        let mut server = Server(
            Command::new(env!("CARGO_BIN_EXE_worth"))
                .current_dir(&working_directory)
                .env("DATABASE_URL", database_url.as_str())
                .env("WORTH_ENCRYPTION_KEY", STANDARD.encode([42u8; 32]))
                .env("COOKIE_SECURE", "true")
                .env("PORT", port.to_string())
                .env("WORTH_ASSET_ROOT", env!("CARGO_MANIFEST_DIR"))
                .env_remove("BIND_ADDRESS")
                .env_remove("PLAID_CLIENT_ID")
                .env_remove("PLAID_SECRET")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("start Worth with hosted settings")?,
        );
        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(response) = client.get(format!("{base}/up")).send().await {
                if response.status().is_success() {
                    ensure!(response.headers()["x-worth-runtime"] == "rust");
                    break;
                }
            }
            ensure!(
                server.0.try_wait()?.is_none(),
                "Worth exited before becoming ready"
            );
            ensure!(
                Instant::now() < deadline,
                "Worth did not become ready on PORT"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let sign_in = client.get(format!("{base}/sign_in")).send().await?;
        ensure!(sign_in.status().is_success());
        let cookie = sign_in.headers()["set-cookie"].to_str()?;
        ensure!(cookie.contains("; Secure") && cookie.contains("; HttpOnly"));
        ensure!(sign_in.text().await?.contains("Sign in"));
        let css = client
            .get(format!("{base}/assets/application.css"))
            .send()
            .await?;
        ensure!(css.status().is_success() && css.text().await?.len() > 100);

        // Render terminates the old process with SIGTERM during a replacement.
        ensure!(
            Command::new("kill")
                .args(["-TERM", &server.0.id().to_string()])
                .status()?
                .success()
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = server.0.try_wait()? {
                ensure!(
                    status.success(),
                    "Worth did not shut down gracefully: {status}"
                );
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "Worth did not finish SIGTERM shutdown"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }
    .await;
    // Only remove the disposable database created by this test, even on failure.
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&admin)
        .await?;
    admin.close().await;
    std::fs::remove_dir(&working_directory)?;
    result
}
