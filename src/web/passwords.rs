use super::*;
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};

// Bound memory and CPU independently of Tokio's (much larger) blocking pool.
static HASH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub(super) async fn digest(password: String, confirmation: &str) -> Result<String> {
    if password != confirmation {
        bail!("Passwords do not match")
    }
    if !(15..=256).contains(&password.chars().count()) {
        bail!("Use a password between 15 and 256 characters")
    }
    if password.chars().all(|c| password.starts_with(c))
        || matches!(
            password.trim().to_lowercase().as_str(),
            "password1234567"
                | "password12345678"
                | "123456789012345"
                | "1234567890123456"
                | "qwertyuiopasdfgh"
                | "correct horse battery staple"
        )
    {
        bail!("Choose a less common password")
    }
    let slot = HASH_SLOTS.acquire().await?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
            .map_err(|_| anyhow::anyhow!("Could not save the password"))
    })
    .await?
}

pub(super) async fn verify(password: &str, digest: &str) -> Result<bool> {
    if password.len() > 1024 {
        return Ok(false);
    }
    let password = password.to_owned();
    let digest = digest.to_owned();
    let slot = HASH_SLOTS.acquire().await?;
    Ok(tokio::task::spawn_blocking(move || {
        let _slot = slot;
        if digest.starts_with("$2") {
            // Preserve Rails and earlier Worth accounts without accepting truncated input.
            return password.len() <= 72 && bcrypt::verify(password, &digest).unwrap_or(false);
        }
        if let Ok(hash) = PasswordHash::new(&digest) {
            Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok()
        } else {
            // Keep the dominant password work on unknown accounts too.
            let _ = Argon2::default().hash_password(password.as_bytes());
            false
        }
    })
    .await?)
}

// Persist the fixed window across restarts and app replicas. Never store email addresses here.
pub(super) async fn allowed(state: &AppState, session: &Session, email: &str) -> Result<bool> {
    for (key, limit) in [
        (format!("session:{}", session.token), 20),
        (format!("account:{}", email.trim().to_lowercase()), 10),
    ] {
        let n: i32 = sqlx::query_scalar(
            "INSERT INTO auth_attempts AS a(bucket, attempts, reset_at)
            VALUES($1, 1, now()+interval '10 minutes') ON CONFLICT(bucket) DO UPDATE SET
            attempts = CASE WHEN a.reset_at <= now() THEN 1 ELSE LEAST(a.attempts+1,100) END,
            reset_at = CASE WHEN a.reset_at <= now() THEN excluded.reset_at ELSE a.reset_at END
            RETURNING attempts",
        )
        .bind(domain::hash(&key))
        .fetch_one(&state.pool)
        .await?;
        if n > limit {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn limited() -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, "600")],
        "Too many attempts. Try again in 10 minutes.",
    )
        .into_response()
}

pub(super) async fn clear(conn: &mut sqlx::PgConnection, email: &str) -> Result<()> {
    sqlx::query("DELETE FROM auth_attempts WHERE bucket=$1")
        .bind(domain::hash(&format!(
            "account:{}",
            email.trim().to_lowercase()
        )))
        .execute(conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn new_and_legacy_passwords() -> Result<()> {
        let pass = "a sufficiently long phrase";
        assert!(digest("too short".into(), "too short").await.is_err());
        let long = "🌱🌻".repeat(12);
        let saved = digest(long.clone(), &long).await?;
        assert!(saved.starts_with("$argon2id$"));
        assert!(verify(&long, &saved).await?);
        assert!(!verify(pass, &saved).await?);
        let legacy = bcrypt::hash(pass, 4)?;
        assert!(verify(pass, &legacy).await?);
        assert!(!verify(&"a".repeat(73), &bcrypt::hash("a".repeat(72), 4)?).await?);
        Ok(())
    }
}
