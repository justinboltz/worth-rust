use super::*;
use anyhow::{Context, ensure};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use std::{net::SocketAddr, time::Duration};

fn flag(value: Option<&str>, default: bool, name: &str) -> Result<bool> {
    match value {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => bail!("{name} must be true or false"),
    }
}

fn optional(name: &str) -> Result<Option<String>> {
    std::env::var_os(name)
        .map(|v| {
            v.into_string()
                .map_err(|_| anyhow::anyhow!("{name} must be UTF-8"))
        })
        .transpose()
}

struct Settings<'a> {
    bind: &'a str,
    database: &'a str,
    origin: Option<&'a str>,
    secure_cookie: Option<&'a str>,
    allow_signup: Option<&'a str>,
    local_compose: bool,
}
impl Settings<'_> {
    fn prepare(self, key: [u8; 32]) -> Result<AppState> {
        let bind: SocketAddr = self
            .bind
            .parse()
            .context("Use an IP address and port for BIND_ADDRESS")?;
        let options: PgConnectOptions = self
            .database
            .parse()
            .map_err(|_| anyhow::anyhow!("Invalid PostgreSQL DATABASE_URL"))?;
        let database = options.get_database().unwrap_or_default();
        ensure!(
            database.starts_with("worth_rust_"),
            "DATABASE_URL must use a separate worth_rust_* database"
        );
        // The Compose service is published only to host loopback. Keep its exception
        // tied to that disposable development configuration.
        if self.local_compose {
            ensure!(
                options.get_host() == "db"
                    && database == "worth_rust_development"
                    && self
                        .origin
                        .is_none_or(|origin| origin.starts_with("http://localhost:")),
                "WORTH_LOCAL_COMPOSE is for the development Compose service only"
            );
        }
        let external = !bind.ip().is_loopback() && !self.local_compose;
        let https = self.origin.is_some_and(|s| s.starts_with("https://"));
        let secure = flag(self.secure_cookie, external || https, "COOKIE_SECURE")?;
        let hosted = external || secure || https;
        if hosted {
            ensure!(
                secure && https,
                "Use HTTPS WORTH_ORIGIN and COOKIE_SECURE=true for hosted Worth"
            );
            ensure!(
                options.get_socket().is_some()
                    || matches!(options.get_ssl_mode(), PgSslMode::VerifyFull),
                "Hosted Worth requires a private PostgreSQL socket or sslmode=verify-full"
            );
            ensure!(
                !key.iter().all(|byte| *byte == key[0]),
                "Generate a random WORTH_ENCRYPTION_KEY"
            );
        }
        let allow_signup = flag(self.allow_signup, !hosted, "WORTH_ALLOW_SIGNUP")?;
        // Build templates, HTTP client and WebAuthn configuration before the
        // first connection. Invalid configuration cannot trigger migrations.
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy_with(options);
        let mut state = AppState::new(pool, key, secure)?;
        state.allow_signup = allow_signup;
        if let Some(origin) = self.origin {
            state = state.with_origin(origin)?;
        }
        Ok(state)
    }
}

impl AppState {
    pub async fn from_env() -> Result<Self> {
        let key = STANDARD
            .decode(
                optional("WORTH_ENCRYPTION_KEY")?
                    .context("Set WORTH_ENCRYPTION_KEY. See bin/setup")?,
            )
            .map_err(|_| anyhow::anyhow!("Invalid base64 WORTH_ENCRYPTION_KEY"))?;
        let key: [u8; 32] = key
            .try_into()
            .map_err(|_| anyhow::anyhow!("WORTH_ENCRYPTION_KEY must decode to 32 bytes"))?;
        let state = Settings {
            bind: optional("BIND_ADDRESS")?
                .as_deref()
                .unwrap_or("127.0.0.1:3001"),
            database: optional("DATABASE_URL")?
                .as_deref()
                .unwrap_or("postgresql://localhost/worth_rust_development"),
            origin: optional("WORTH_ORIGIN")?.as_deref(),
            secure_cookie: optional("COOKIE_SECURE")?.as_deref(),
            allow_signup: optional("WORTH_ALLOW_SIGNUP")?.as_deref(),
            local_compose: flag(
                optional("WORTH_LOCAL_COMPOSE")?.as_deref(),
                false,
                "WORTH_LOCAL_COMPOSE",
            )?,
        }
        .prepare(key)?;
        db::initialize(&state.pool).await?;
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hosted() -> Settings<'static> {
        Settings {
            bind: "0.0.0.0:3001",
            database: "postgresql://example.test/worth_rust_private?sslmode=verify-full",
            origin: Some("https://worth.example.test"),
            secure_cookie: None,
            allow_signup: None,
            local_compose: false,
        }
    }
    #[tokio::test]
    async fn hosted_configuration_checked_without_connecting() -> Result<()> {
        let key = std::array::from_fn(|n| n as u8);
        let state = hosted().prepare(key)?;
        assert!(state.secure_cookies && !state.allow_signup);
        assert_eq!(state.pool.size(), 0);
        assert!(hosted().prepare([0; 32]).is_err());
        for settings in [
            Settings {
                origin: None,
                ..hosted()
            },
            Settings {
                origin: Some("https://worth.example.test/extra"),
                ..hosted()
            },
            Settings {
                secure_cookie: Some("false"),
                ..hosted()
            },
            Settings {
                allow_signup: Some("yes"),
                ..hosted()
            },
            Settings {
                local_compose: true,
                ..hosted()
            },
            Settings {
                database: "postgresql://example.test/worth_rust_private?sslmode=require",
                ..hosted()
            },
            Settings {
                database: "postgresql://example.test/rails?sslmode=verify-full",
                ..hosted()
            },
        ] {
            assert!(settings.prepare(key).is_err());
        }
        let local = Settings {
            bind: "127.0.0.1:3001",
            database: "postgresql://localhost/worth_rust_local",
            origin: None,
            ..hosted()
        }
        .prepare(key)?;
        assert!(local.allow_signup && !local.secure_cookies);
        let compose = Settings {
            local_compose: true,
            database: "postgresql://db/worth_rust_development",
            origin: None,
            secure_cookie: Some("false"),
            ..hosted()
        }
        .prepare(key)?;
        assert!(compose.allow_signup && !compose.secure_cookies);
        Ok(())
    }
}
