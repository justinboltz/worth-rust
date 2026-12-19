use super::*;
use anyhow::{Context, ensure};
use webauthn_rs::prelude::{Passkey, Webauthn, WebauthnBuilder};

impl AppState {
    pub fn with_origin(mut self, origin: &str) -> Result<Self> {
        let url = url::Url::parse(origin)?;
        let host = url
            .domain()
            .context("WORTH_ORIGIN must use a domain name")?;
        ensure!(
            url.origin().ascii_serialization() == origin.strip_suffix('/').unwrap_or(origin)
                && ((url.scheme() == "https" && self.secure_cookies)
                    || (url.scheme() == "http" && host == "localhost" && !self.secure_cookies)),
            "Use one exact HTTPS WORTH_ORIGIN and secure cookies, or http://localhost for local development"
        );
        self.webauthn = Some(Arc::new(
            WebauthnBuilder::new(host, &url)?.rp_name("Worth").build()?,
        ));
        Ok(self)
    }
}

async fn keys(state: &AppState, user: i64) -> Result<Vec<Passkey>> {
    let rows: Vec<Value> =
        sqlx::query_scalar("SELECT credential FROM passkeys WHERE user_id=$1 ORDER BY id")
            .bind(user)
            .fetch_all(&state.pool)
            .await?;
    rows.into_iter()
        .map(|row| Ok(serde_json::from_value(row)?))
        .collect()
}

// The state contains the expected challenge and authentication policy. Never send it to the client.
async fn remember(
    state: &AppState,
    session: &Session,
    user: &Value,
    purpose: &str,
    secret: Value,
    options: Value,
) -> Result<()> {
    sqlx::query("INSERT INTO passkey_challenges AS c(session_hash,user_id,user_session_token,purpose,state,options)
        VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT(session_hash) DO UPDATE SET
        user_id=excluded.user_id,user_session_token=excluded.user_session_token,purpose=excluded.purpose,
        state=excluded.state,options=excluded.options,expires_at=excluded.expires_at")
        .bind(domain::hash(&session.token)).bind(user.id("id")).bind(user.s("session_token"))
        .bind(purpose).bind(secret).bind(options).execute(&state.pool).await?;
    Ok(())
}

pub(super) async fn begin_login(
    state: &AppState,
    session: &mut Session,
    user: &Value,
) -> Result<bool> {
    let credentials = keys(state, user.id("id")).await?;
    if credentials.is_empty() {
        return Ok(false);
    }
    let auth = state
        .webauthn
        .as_ref()
        .context("Passkey sign-in is unavailable. Contact the Worth operator.")?;
    let (options, secret) = auth.start_passkey_authentication(&credentials)?;
    rotate(
        state.pool.begin().await?,
        session,
        None,
        Verification::None,
        None,
    )
    .await?;
    remember(state, session, user, "login", json!(secret), json!(options)).await?;
    Ok(true)
}

async fn verified_recently(state: &AppState, session: &Session) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM web_sessions WHERE token_hash=$1 AND verified_at>now()-interval '5 minutes')")
        .bind(domain::hash(&session.token)).fetch_one(&state.pool).await?)
}

fn problem(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({"error":message}))).into_response()
}

pub(super) async fn handle(
    state: &AppState,
    session: &mut Session,
    path: &str,
    p: &Value,
) -> Response {
    match ceremony(state, session, path, p).await {
        Ok(response) => response,
        Err(_) => problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Passkey verification failed or expired. Start again by signing in.",
        ),
    }
}

async fn ceremony(
    state: &AppState,
    session: &mut Session,
    path: &str,
    p: &Value,
) -> Result<Response> {
    let auth = state.webauthn.as_ref().context("Configuration missing")?;
    let hash = domain::hash(&session.token);
    match path {
        "/api/passkeys/login/start" if session.user.is_none() => {
            let options:Value=sqlx::query_scalar("SELECT options FROM passkey_challenges WHERE session_hash=$1 AND purpose='login' AND expires_at>now()")
                .bind(hash).fetch_one(&state.pool).await?;
            return Ok(axum::Json(options).into_response());
        }
        "/api/passkeys/login/finish" if session.user.is_none() => {
            return finish(state, session, auth, p, "login").await;
        }
        "/api/passkeys/register/finish" if session.user.is_some() => {
            return finish(state, session, auth, p, "register").await;
        }
        "/api/passkeys/register/start" | "/api/passkeys/remove" => {}
        _ => return Ok(problem(StatusCode::FORBIDDEN, "Sign in again to continue.")),
    }
    let user = session.user.as_ref().context("Sign in required")?;
    let id = user.id("id");
    if !passwords::allowed(state, session, user.s("email")).await? {
        return Ok(passwords::limited());
    }
    if !passwords::verify(p.s("current_password"), user.s("password_digest")).await? {
        return Ok(problem(
            StatusCode::FORBIDDEN,
            "Enter your current password.",
        ));
    }
    let credentials = keys(state, id).await?;
    if !credentials.is_empty() && !verified_recently(state, session).await? {
        return Ok(problem(
            StatusCode::FORBIDDEN,
            "Sign out and sign in with a passkey within five minutes of making this change.",
        ));
    }
    if path.ends_with("/remove") {
        if credentials.len() < 2 {
            return Ok(problem(
                StatusCode::CONFLICT,
                "Add a backup passkey before removing the last one.",
            ));
        }
        let mut tx = state.pool.begin().await?;
        let confirmed:bool=sqlx::query_scalar("SELECT EXISTS(
            SELECT FROM web_sessions s JOIN passkeys k ON k.id=s.sign_in_passkey_id AND k.user_id=s.user_id
            WHERE s.user_id=$1 AND s.token_hash=$2 AND k.id<>$3 AND s.verified_at>now()-interval '5 minutes')")
            .bind(id).bind(domain::hash(&session.token)).bind(p.id("id")).fetch_one(&mut *tx).await?;
        if !confirmed {
            return Ok(problem(
                StatusCode::FORBIDDEN,
                "Sign in with a different passkey that you plan to keep, then try again within five minutes.",
            ));
        }
        invalidate(&mut tx, user).await?;
        let result = sqlx::query("DELETE FROM passkeys WHERE user_id=$1 AND id=$2")
            .bind(id)
            .bind(p.id("id"))
            .execute(&mut *tx)
            .await?;
        ensure!(result.rows_affected() == 1, "Missing credential");
        // End this session too. The remaining key must verify before further use.
        rotate(
            tx,
            session,
            None,
            Verification::None,
            Some("passkey_removed"),
        )
        .await?;
        return Ok(axum::Json(json!({"redirect":"/sign_in"})).into_response());
    }
    let handle: String = sqlx::query_scalar(
        "INSERT INTO passkey_users (user_id) VALUES ($1)
        ON CONFLICT (user_id) DO UPDATE SET user_id=excluded.user_id RETURNING handle::text",
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await?;
    let exclude = credentials
        .iter()
        .map(|key| key.cred_id().clone())
        .collect();
    let (options, secret) = auth.start_passkey_registration(
        handle.parse()?,
        user.s("email"),
        user.s("email"),
        Some(exclude),
    )?;
    remember(state, session, user, "register", json!(secret), Value::Null).await?;
    Ok(axum::Json(options).into_response())
}

// Guard the credential set and every outstanding login with the same account version.
async fn invalidate(conn: &mut sqlx::PgConnection, user: &Value) -> Result<Value> {
    Ok(sqlx::query_scalar("UPDATE users SET session_token=$1,updated_at=now() WHERE id=$2 AND session_token=$3 RETURNING to_jsonb(users)")
        .bind(random_token()).bind(user.id("id")).bind(user.s("session_token")).fetch_one(conn).await?)
}

async fn finish(
    state: &AppState,
    session: &mut Session,
    auth: &Webauthn,
    p: &Value,
    purpose: &str,
) -> Result<Response> {
    // Consume before verification, outside the transaction, even on failure.
    let (id,version,secret):(i64,String,Value)=sqlx::query_as("DELETE FROM passkey_challenges
        WHERE session_hash=$1 AND purpose=$2 AND expires_at>now() RETURNING user_id,user_session_token,state")
        .bind(domain::hash(&session.token)).bind(purpose).fetch_one(&state.pool).await?;
    let mut tx = state.pool.begin().await?;
    let mut user: Value = sqlx::query_scalar(
        "SELECT to_jsonb(u) FROM users u WHERE id=$1 AND session_token=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(version)
    .fetch_one(&mut *tx)
    .await?;
    let (next, verification) = if purpose == "register" {
        ensure!(
            session.user.as_ref().is_some_and(|u| u.id("id") == id),
            "Sign in required"
        );
        let key = auth.finish_passkey_registration(
            &serde_json::from_value(p["credential"].clone())?,
            &serde_json::from_value(secret)?,
        )?;
        let label = p.s("label").trim();
        if label.chars().count() > 64 || label.chars().any(char::is_control) {
            return Ok(problem(
                StatusCode::BAD_REQUEST,
                "Use a passkey name of up to 64 characters.",
            ));
        }
        sqlx::query("INSERT INTO passkeys(user_id,credential_id,credential,label) VALUES ($1,$2,$3,NULLIF($4,''))")
            .bind(id)
            .bind(key.cred_id().as_ref())
            .bind(json!(key)).bind(label)
            .execute(&mut *tx)
            .await?;
        user = invalidate(&mut tx, &user).await?;
        ("/password/edit", Verification::Registered)
    } else {
        let result = auth.finish_passkey_authentication(
            &serde_json::from_value(p["credential"].clone())?,
            &serde_json::from_value(secret)?,
        )?;
        ensure!(result.user_verified(), "Device verification required");
        let stored: Value = sqlx::query_scalar(
            "SELECT credential FROM passkeys WHERE user_id=$1 AND credential_id=$2 FOR UPDATE",
        )
        .bind(id)
        .bind(result.cred_id().as_ref())
        .fetch_one(&mut *tx)
        .await?;
        let mut key: Passkey = serde_json::from_value(stored)?;
        key.update_credential(&result)
            .context("Unknown credential")?;
        let key_id=sqlx::query_scalar("UPDATE passkeys SET credential=$1,last_used_at=now() WHERE user_id=$2 AND credential_id=$3 RETURNING id")
            .bind(json!(key)).bind(id).bind(result.cred_id().as_ref()).fetch_one(&mut *tx).await?;
        ("/", Verification::SignedIn(key_id))
    };
    // Persist the RP only after verification, under the same account lock.
    let rp = auth.get_allowed_origins()[0]
        .domain()
        .context("Missing passkey domain")?;
    let bound = sqlx::query(
        "UPDATE passkey_users SET rp_id=$1 WHERE user_id=$2 AND (rp_id IS NULL OR rp_id=$1)",
    )
    .bind(rp)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    ensure!(bound.rows_affected() == 1, "Passkey domain changed");
    let event = if purpose == "register" {
        "passkey_added"
    } else {
        "passkey_sign_in"
    };
    rotate(tx, session, Some(user), verification, Some(event)).await?;
    Ok(axum::Json(json!({"redirect":next})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn origins_are_fixed_and_secure() -> Result<()> {
        let pool = PgPoolOptions::new().connect_lazy("postgresql://localhost/unused")?;
        let state = AppState::new(pool, [0; 32], false)?;
        assert!(state.clone().with_origin("http://localhost:3001").is_ok());
        assert!(state.clone().with_origin("http://worth.example").is_err());
        assert!(state.clone().with_origin("https://worth.example").is_err());
        let secure = AppState {
            secure_cookies: true,
            ..state
        };
        assert!(
            secure
                .clone()
                .with_origin("https://worth.example/sub")
                .is_err()
        );
        assert!(secure.with_origin("https://worth.example").is_ok());
        Ok(())
    }
}
