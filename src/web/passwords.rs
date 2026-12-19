use super::*;
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use std::{collections::HashSet, io::Read, path::Path};
use unicode_normalization::UnicodeNormalization;

// Bound memory and CPU independently of Tokio's (much larger) blocking pool.
static HASH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

#[derive(Default)]
pub(crate) struct Blocklist(HashSet<String>);

impl Blocklist {
    pub(super) fn load(path: &Path) -> Result<Self> {
        // Use only an operator-provided, local list. No credential leaves Worth.
        const LIMIT: u64 = 8 * 1024 * 1024;
        let mut contents = String::new();
        let file = std::fs::File::open(path)?;
        if !file.metadata()?.is_file()
            || file.take(LIMIT + 1).read_to_string(&mut contents)? > LIMIT as usize
        {
            bail!("Invalid password blocklist")
        }
        let entries: HashSet<_> = contents
            .lines()
            .map(comparison)
            .filter(|s| !s.is_empty())
            .collect();
        if entries.is_empty() {
            bail!("Empty password blocklist")
        }
        Ok(Self(entries))
    }
}

fn comparison(value: &str) -> String {
    value.trim().nfc().collect::<String>().to_lowercase()
}

pub(super) async fn digest(
    password: &str,
    confirmation: &str,
    blocked: &Blocklist,
) -> Result<String> {
    if password.len() > 4096 || confirmation.len() > 4096 {
        bail!("Use a password between 15 and 256 characters")
    }
    let password: String = password.nfc().collect();
    if !password.chars().eq(confirmation.nfc()) {
        bail!("Passwords do not match")
    }
    if !(15..=256).contains(&password.chars().count()) {
        bail!("Use a password between 15 and 256 characters")
    }
    let comparable = comparison(&password);
    if blocked.0.contains(&comparable)
        || password.chars().all(|c| password.starts_with(c))
        || matches!(
            comparable.as_str(),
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
    hash(password).await
}

pub(super) async fn hash(password: String) -> Result<String> {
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

pub(super) async fn verify(password: &str, user: &Value) -> Result<bool> {
    if password.len() > 4096 {
        return Ok(false);
    }
    let password: String = if user.flag("password_nfc") {
        password.nfc().collect()
    } else {
        password.to_owned()
    };
    if password.len() > 1024 {
        return Ok(false);
    }
    let digest = user.s("password_digest").to_owned();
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
    async fn normalization_only_applies_to_new_credentials() -> Result<()> {
        let original = "cafe\u{301} on a quiet morning";
        let composed = "café on a quiet morning";
        let saved = digest(original, composed, &Blocklist::default()).await?;
        let user = json!({"password_digest":saved,"password_nfc":true});
        assert!(verify(composed, &user).await?);
        assert!(verify(original, &user).await?);
        let old = json!({"password_digest": hash(original.to_owned()).await?});
        assert!(verify(original, &old).await?);
        assert!(!verify(composed, &old).await?);
        let blocked = Blocklist([comparison(&composed.to_uppercase())].into());
        assert!(digest(original, original, &blocked).await.is_err());
        let short = "e\u{301}".repeat(8);
        assert!(digest(&short, &short, &Blocklist::default()).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn new_and_legacy_passwords() -> Result<()> {
        let pass = "a sufficiently long phrase";
        assert!(
            digest("too short", "too short", &Blocklist::default())
                .await
                .is_err()
        );
        let long = "🌱🌻".repeat(12);
        let saved = digest(&long, &long, &Blocklist::default()).await?;
        assert!(saved.starts_with("$argon2id$"));
        let saved = json!({"password_digest":saved,"password_nfc":true});
        assert!(verify(&long, &saved).await?);
        assert!(!verify(pass, &saved).await?);
        let legacy = json!({"password_digest":bcrypt::hash(pass, 4)?});
        assert!(verify(pass, &legacy).await?);
        assert!(
            !verify(
                &"a".repeat(73),
                &json!({"password_digest":bcrypt::hash("a".repeat(72), 4)?})
            )
            .await?
        );
        Ok(())
    }
}
