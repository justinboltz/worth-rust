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

pub fn bind_address() -> Result<String> {
    resolve_bind(optional("BIND_ADDRESS")?, optional("PORT")?.as_deref())
}

fn resolve_bind(address: Option<String>, port: Option<&str>) -> Result<String> {
    if let Some(address) = address {
        let _: SocketAddr = address.parse().context("Invalid BIND_ADDRESS")?;
        return Ok(address);
    }
    match port {
        Some(port) => {
            let port = port
                .parse::<std::num::NonZeroU16>()
                .context("Invalid PORT")?;
            Ok(format!("0.0.0.0:{port}"))
        }
        None => Ok("127.0.0.1:3001".into()),
    }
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
    /// Private registration runs alongside closed public registration.
    /// Store only a digest bound to one normalized address and an expiry.
    pub fn with_invitations(mut self, config: &str) -> Result<Self> {
        ensure!(
            !self.allow_signup,
            "Set WORTH_ALLOW_SIGNUP=false for invitations"
        );
        let entries: HashMap<String, i64> = serde_json::from_str(config)
            .map_err(|_| anyhow::anyhow!("Invalid WORTH_SIGNUP_INVITES"))?;
        ensure!(
            !entries.is_empty()
                && entries.iter().all(|(digest, expiry)| {
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                        && *expiry > 0
                }),
            "Invalid WORTH_SIGNUP_INVITES"
        );
        self.invitations = Arc::new(entries);
        Ok(self)
    }

    pub(crate) fn signup_available(&self) -> bool {
        let now = chrono::Utc::now().timestamp();
        self.allow_signup || self.invitations.values().any(|expiry| *expiry > now)
    }

    pub(super) fn invited(&self, email: &str, code: &str) -> bool {
        let code = code.trim();
        if code.len() != 32 || !code.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let digest = domain::hash(&format!("{email}\n{code}"));
        self.invitations
            .get(&digest)
            .is_some_and(|expiry| *expiry > chrono::Utc::now().timestamp())
    }

    pub async fn from_env() -> Result<Self> {
        let state = Self::configured()?;
        let migrate = flag(
            optional("WORTH_AUTO_MIGRATE")?.as_deref(),
            true,
            "WORTH_AUTO_MIGRATE",
        )?;
        if migrate {
            db::initialize(&state.pool).await?;
        }
        state.preflight().await?;
        Ok(state)
    }

    /// Read-only checks before listening or starting the bank worker.
    pub async fn preflight(&self) -> Result<()> {
        db::check_schema(&self.pool).await?;
        let rp = self
            .webauthn
            .as_ref()
            .and_then(|auth| auth.get_allowed_origins()[0].domain());
        let mismatch: bool = sqlx::query_scalar(
            "SELECT EXISTS(
              SELECT FROM passkey_users u JOIN passkeys p ON p.user_id=u.user_id
              WHERE $1::text IS NULL OR u.rp_id<>$1)",
        )
        .bind(rp)
        .fetch_one(&self.pool)
        .await?;
        ensure!(
            !mismatch,
            "Restore the WORTH_ORIGIN for the enrolled passkeys before starting Worth"
        );
        let items: Vec<(i64, String, String)> =
            sqlx::query_as("SELECT user_id,plaid_item_id,access_token FROM plaid_items")
                .fetch_all(&self.pool)
                .await?;
        for (owner, item, token) in items {
            crate::protected::decrypt(
                &self.encryption_key,
                &token,
                &crate::plaid::aad(owner, &item),
            )
            .map_err(|_| {
                anyhow::anyhow!(
                    "Cannot open a bank credential. Verify the encryption key and backup."
                )
            })?;
        }
        // Do not load several decoded workbooks into memory at the same time.
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM import_batches WHERE imported_at IS NULL
              AND preview_expires_at>now() AND settings->>'encrypted_source'='true'",
        )
        .fetch_all(&self.pool)
        .await?;
        for id in ids {
            let row: Option<Value> = sqlx::query_scalar(
                "SELECT to_jsonb(b) FROM import_batches b
                WHERE id=$1 AND imported_at IS NULL AND preview_expires_at>now()",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
            if let Some(mut batch) = row {
                crate::imports::open_preview(&mut batch, &self.encryption_key).map_err(|_| {
                    anyhow::anyhow!(
                        "Cannot open an active import. Verify the encryption key and backup."
                    )
                })?;
            }
        }
        Ok(())
    }

    pub fn configured() -> Result<Self> {
        let key = STANDARD
            .decode(
                optional("WORTH_ENCRYPTION_KEY")?
                    .context("Set WORTH_ENCRYPTION_KEY. See bin/setup")?,
            )
            .map_err(|_| anyhow::anyhow!("Invalid base64 WORTH_ENCRYPTION_KEY"))?;
        let key: [u8; 32] = key
            .try_into()
            .map_err(|_| anyhow::anyhow!("WORTH_ENCRYPTION_KEY must decode to 32 bytes"))?;
        let mut state = Settings {
            bind: &bind_address()?,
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
        if let Some(config) = optional("WORTH_SIGNUP_INVITES")? {
            state = state.with_invitations(&config)?;
        }
        if let Some(path) = std::env::var_os("WORTH_PASSWORD_BLOCKLIST") {
            state.password_blocklist = Arc::new(
                passwords::Blocklist::load(std::path::Path::new(&path))
                    .context("Failed to load WORTH_PASSWORD_BLOCKLIST")?,
            );
        }
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn platform_port_respects_explicit_bind_and_rejects_invalid_ports() -> Result<()> {
        assert_eq!(resolve_bind(None, None)?, "127.0.0.1:3001");
        assert_eq!(resolve_bind(None, Some("10000"))?, "0.0.0.0:10000");
        assert_eq!(
            resolve_bind(Some("127.0.0.1:7000".into()), Some("10000"))?,
            "127.0.0.1:7000"
        );
        assert!(resolve_bind(Some("".into()), Some("10000")).is_err());
        for port in ["", "0", "65536", "-1", "x"] {
            assert!(resolve_bind(None, Some(port)).is_err());
        }
        Ok(())
    }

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
        for invalid in ["", "{}", "[]", r#"{"bad":1}"#] {
            assert!(state.clone().with_invitations(invalid).is_err());
        }
        let expired = state
            .clone()
            .with_invitations(&json!({domain::hash("x"): 1}).to_string())?;
        assert!(!expired.signup_available());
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
