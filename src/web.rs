mod config;
pub use config::bind_address;
mod passkeys;
mod passwords;
use crate::{
    db,
    domain::{self, Record},
};
use anyhow::{Result, bail};
use axum::{
    Router,
    body::to_bytes,
    extract::{DefaultBodyLimit, FromRequest, Multipart, Request, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use minijinja::Environment;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{collections::HashMap, sync::Arc};
use subtle::ConstantTimeEq;

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub templates: Arc<Environment<'static>>,
    pub encryption_key: [u8; 32],
    pub secure_cookies: bool,
    pub allow_signup: bool,
    invitations: Arc<HashMap<String, i64>>,
    password_blocklist: Arc<passwords::Blocklist>,
    pub(crate) webauthn: Option<Arc<webauthn_rs::prelude::Webauthn>>,
    pub http: reqwest::Client,
    pub asset_root: std::path::PathBuf,
}
impl AppState {
    pub fn new(pool: PgPool, encryption_key: [u8; 32], secure_cookies: bool) -> Result<Self> {
        let mut env = Environment::new();
        let asset_root = std::env::var_os("WORTH_ASSET_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or(std::env::current_dir()?);
        env.set_loader(minijinja::path_loader(asset_root.join("templates")));
        // Change the URL only when a script or stylesheet changes. Turbo can
        // then reload the page instead of keeping handlers from an older build.
        let mut versions = HashMap::new();
        for entry in std::fs::read_dir(asset_root.join("static"))? {
            let file = entry?.path();
            if matches!(
                file.extension().and_then(|ext| ext.to_str()),
                Some("css" | "js")
            ) {
                let digest = domain::hash(&std::fs::read_to_string(&file)?);
                versions.insert(
                    file.file_name().unwrap().to_string_lossy().into_owned(),
                    digest[..16].to_owned(),
                );
            }
        }
        env.add_global("asset_versions", versions);
        env.add_filter("money", |v: minijinja::Value, currency: Option<String>| {
            let currency = currency.as_deref().unwrap_or("USD");
            if v.is_none() || v.is_undefined() {
                return "Unavailable".to_string();
            }
            let Ok(n) = v.to_string().parse::<rust_decimal::Decimal>() else {
                return "Unavailable".to_string();
            };
            // A split must add up to all four ledger digits. Keep cents on
            // ordinary amounts and show additional digits only when needed.
            let n = n.round_dp(4).normalize();
            let text = format!("{:.*}", n.scale().max(2) as usize, n.abs());
            let (whole, fraction) = text.split_once('.').unwrap_or((&text, "00"));
            let mut grouped = String::new();
            for (i, c) in whole.chars().enumerate() {
                if i > 0 && (whole.len() - i) % 3 == 0 {
                    grouped.push(',')
                }
                grouped.push(c)
            }
            format!(
                "{}{}{}.{}",
                if n.is_sign_negative() { "−" } else { "" },
                if currency == "USD" {
                    "$".into()
                } else {
                    format!("{currency} ")
                },
                grouped,
                fraction
            )
        });
        env.add_filter("urlencode", |s: String| {
            url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>()
        });
        Ok(Self {
            pool,
            templates: Arc::new(env),
            asset_root,
            encryption_key,
            secure_cookies,
            allow_signup: true,
            invitations: Arc::default(),
            password_blocklist: Arc::default(),
            webauthn: None,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(40))
                .build()?,
        })
    }
}
pub fn router(state: AppState) -> Router {
    Router::new().route("/up",get(||async{"OK"})).route("/ready",get(ready)).nest_service("/assets",tower_http::services::ServeDir::new(state.asset_root.join("static")))
    .route("/icon.png",get(||async{([(header::CONTENT_TYPE,"image/png")],include_bytes!("../static/icon.png").as_slice())}))
    .route("/icon.svg",get(||async{([(header::CONTENT_TYPE,"image/svg+xml")],include_str!("../static/icon.svg"))}))
    .route("/manifest.json",get(||async{axum::Json(json!({"name":"Worth","short_name":"Worth","start_url":"/","display":"standalone","theme_color":"#008d82","background_color":"#f4f7f6","icons":[{"src":"/icon.png","sizes":"512x512","type":"image/png"}]}))}))
    .route("/service-worker",get(||async{([(header::CONTENT_TYPE,"text/javascript")],"// Worth intentionally does not cache private financial pages.\n")}))
    .fallback(dispatch).layer(DefaultBodyLimit::max(26*1024*1024)).layer(axum::middleware::from_fn_with_state(state.clone(), protect)).with_state(state)
}

// Keep liveness independent of downstream outages. Readiness checks the app's
// own pool and schema without creating a session or disclosing a DB error.
async fn ready(State(state): State<AppState>) -> StatusCode {
    let check = sqlx::query("SELECT token_hash FROM web_sessions LIMIT 0").execute(&state.pool);
    match tokio::time::timeout(std::time::Duration::from_secs(2), check).await {
        Ok(Ok(_)) => StatusCode::OK,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn protect(
    State(state): State<AppState>,
    req: Request,
    next: axum::middleware::Next,
) -> Response {
    let host_ok = state.webauthn.as_ref().is_none_or(|auth| {
        let origin = auth.get_allowed_origins()[0].origin().ascii_serialization();
        let expected = origin.split_once("://").unwrap().1;
        let host = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .or_else(|| req.uri().authority().map(|h| h.as_str()));
        host.is_some_and(|h| h.eq_ignore_ascii_case(expected))
    });
    let mut response = if host_ok || matches!(req.uri().path(), "/up" | "/ready") {
        next.run(req).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    };
    if state.secure_cookies {
        response.headers_mut().insert(
            header::STRICT_TRANSPORT_SECURITY,
            "max-age=31536000".parse().unwrap(),
        );
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert("x-content-type-options", "nosniff".parse().unwrap());
    // A no-referrer policy suppresses Origin on native form submissions.
    response
        .headers_mut()
        .insert("referrer-policy", "same-origin".parse().unwrap());
    response
        .headers_mut()
        .insert("x-frame-options", "DENY".parse().unwrap());
    response.headers_mut().insert(
        "content-security-policy",
        "base-uri 'none'; frame-ancestors 'none'; form-action 'self'; object-src 'none'; script-src 'self' https://cdn.plaid.com"
            .parse()
            .unwrap(),
    );
    response.headers_mut().insert(
        "permissions-policy",
        "publickey-credentials-create=(self), publickey-credentials-get=(self)"
            .parse()
            .unwrap(),
    );
    response
}
fn cookie_name(state: &AppState) -> &'static str {
    if state.secure_cookies {
        "__Host-worth_session"
    } else {
        "_worth_rust_session"
    }
}
pub struct Session {
    pub token: String,
    pub csrf: String,
    pub user: Option<Value>,
}
pub struct Input {
    pub params: Value,
    pub uploads: HashMap<String, (String, Vec<u8>)>,
}
fn insert_param(value: &mut Value, parts: &[&str], text: Value) {
    if parts.is_empty() {
        *value = text;
        return;
    }
    if parts[0].is_empty() {
        if !value.is_array() {
            *value = json!([])
        }
        value.as_array_mut().unwrap().push(text);
        return;
    }
    if !value.is_object() {
        *value = json!({})
    }
    let next = value
        .as_object_mut()
        .unwrap()
        .entry(parts[0])
        .or_insert(Value::Null);
    insert_param(next, &parts[1..], text)
}
fn add_field(params: &mut Value, key: &str, text: &str) -> Result<()> {
    let normalized = key.replace(']', "");
    let parts = normalized.split('[').take(9).collect::<Vec<_>>();
    if parts[0].is_empty() || parts.len() > 8 || key.len() > 1024 {
        bail!("Invalid form field")
    }
    insert_param(params, &parts, json!(text));
    Ok(())
}

fn parse_pairs(raw: &str) -> Result<Value> {
    let mut value = json!({});
    for (i, (k, v)) in url::form_urlencoded::parse(raw.as_bytes()).enumerate() {
        if i >= 60_000 {
            bail!("Too many fields")
        }
        add_field(&mut value, &k, &v)?;
    }
    Ok(value)
}
async fn input(req: Request) -> Result<Input> {
    let query = req.uri().query().unwrap_or("").to_string();
    let mut params = parse_pairs(&query)?;
    if let Some(map) = params.as_object_mut() {
        for field in [
            "authenticity_token",
            "password",
            "current_password",
            "password_confirmation",
            "credential",
            "public_token",
            "user",
        ] {
            map.remove(field);
        }
    }
    let mut uploads = HashMap::new();
    let content = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if content.starts_with("multipart/form-data") {
        if req.method() != axum::http::Method::POST
            || req.uri().path().trim_end_matches('/') != "/imports"
        {
            bail!("Uploads are only available on the import form")
        }
        let mut form = Multipart::from_request(req, &())
            .await
            .map_err(|_| anyhow::anyhow!("Invalid upload"))?;
        let mut fields = 0;
        while let Some(field) = form.next_field().await? {
            fields += 1;
            if fields > 16 {
                bail!("Too many upload fields")
            }
            let name = field.name().unwrap_or("").to_string();
            let filename = field.file_name().map(str::to_owned);
            if filename.is_some() && (name != "file" || !uploads.is_empty()) {
                bail!("Choose a single file")
            }
            let bytes = field.bytes().await?;
            if let Some(filename) = filename {
                if !bytes.is_empty() {
                    uploads.insert(name, (filename, bytes.to_vec()));
                }
            } else {
                if bytes.len() > 8192 {
                    bail!("Invalid upload field")
                }
                add_field(&mut params, &name, std::str::from_utf8(&bytes)?)?;
            }
        }
    } else {
        let bytes = to_bytes(req.into_body(), 2 * 1024 * 1024).await?;
        if !bytes.is_empty() {
            let body = if content.starts_with("application/json") {
                serde_json::from_slice::<Value>(&bytes)?
            } else {
                parse_pairs(std::str::from_utf8(&bytes)?)?
            };
            let Value::Object(map) = body else {
                bail!("Expected form fields")
            };
            for (k, v) in map {
                params[k] = v;
            }
        }
    }
    Ok(Input { params, uploads })
}
async fn session(state: &AppState, cookie: &str) -> Result<Session> {
    let token = cookie
        .split(';')
        .filter_map(|s| s.trim().split_once('='))
        .find(|(k, _)| *k == cookie_name(state))
        .map(|(_, v)| v)
        .unwrap_or("");
    if token.len() == 64 {
        let row: Option<Value> = sqlx::query_scalar(
            "UPDATE web_sessions s SET last_seen_at=now() WHERE token_hash=$1 AND expires_at>now()
                AND last_seen_at>now()-interval '1 hour' RETURNING to_jsonb(s)",
        )
        .bind(domain::hash(token))
        .fetch_optional(&state.pool)
        .await?;
        if let Some(row) = row {
            let user: Option<Value> = if row.id("user_id") != 0 {
                sqlx::query_scalar(
                    "SELECT to_jsonb(u) FROM users u WHERE id=$1 AND session_token=$2",
                )
                .bind(row.id("user_id"))
                .bind(row.s("user_session_token"))
                .fetch_optional(&state.pool)
                .await?
            } else {
                None
            };
            if row.id("user_id") == 0 || user.is_some() {
                return Ok(Session {
                    token: token.into(),
                    csrf: row.s("csrf_token").into(),
                    user,
                });
            }
        }
    }
    let token = random_token();
    let csrf = random_token();
    sqlx::query("INSERT INTO web_sessions(token_hash,csrf_token) VALUES($1,$2)")
        .bind(domain::hash(&token))
        .bind(&csrf)
        .execute(&state.pool)
        .await?;
    Ok(Session {
        token,
        csrf,
        user: None,
    })
}
pub fn random_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}
enum Verification {
    None,
    Registered,
    SignedIn(i64),
}

// Commit the credential change, security history and new session together.
// Do not issue a new cookie until all three have succeeded.
async fn rotate(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    session: &mut Session,
    user: Option<Value>,
    verification: Verification,
    event: Option<&'static str>,
) -> Result<()> {
    let token = random_token();
    let csrf = random_token();
    if let Some(kind) = event {
        let actor = user
            .as_ref()
            .or(session.user.as_ref())
            .ok_or_else(|| anyhow::anyhow!("Sign in again."))?;
        sqlx::query("INSERT INTO security_events(user_id,kind) VALUES($1,$2)")
            .bind(actor.id("id"))
            .bind(kind)
            .execute(&mut *tx)
            .await?;
        if kind != "signed_out_everywhere" {
            passwords::clear(&mut tx, actor.s("email")).await?;
        }
    }
    sqlx::query(
        "DELETE FROM web_sessions WHERE token_hash=$1 AND expires_at>now()
                AND last_seen_at>now()-interval '1 hour' RETURNING token_hash",
    )
    .bind(domain::hash(&session.token))
    .fetch_one(&mut *tx)
    .await?;
    let sign_in_key = match verification {
        Verification::SignedIn(id) => Some(id),
        _ => None,
    };
    sqlx::query("INSERT INTO web_sessions(token_hash,csrf_token,user_id,user_session_token,verified_at,sign_in_passkey_id)
            VALUES($1,$2,$3,$4,CASE WHEN $5 THEN now() END,$6)")
        .bind(domain::hash(&token)).bind(&csrf).bind(user.as_ref().map(|u|u.id("id")))
        .bind(user.as_ref().map(|u|u.s("session_token")))
        .bind(!matches!(verification,Verification::None)).bind(sign_in_key)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    session.token = token;
    session.csrf = csrf;
    session.user = user;
    Ok(())
}
async fn dispatch(State(state): State<AppState>, req: Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().trim_end_matches('/').to_string();
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        path
    };
    if path.split('/').nth(1) == Some("sign_up") && !state.signup_available() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let cookie = req
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let header_csrf = req
        .headers()
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let origins = req.headers().get_all(header::ORIGIN);
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_get = matches!(method, axum::http::Method::GET | axum::http::Method::HEAD);
    if !is_get {
        let expected = match &state.webauthn {
            Some(auth) => auth.get_allowed_origins()[0].origin().ascii_serialization(),
            None => format!(
                "{}://{host}",
                if state.secure_cookies {
                    "https"
                } else {
                    "http"
                }
            ),
        };
        if origins
            .iter()
            .any(|source| source.as_bytes() != expected.as_bytes())
            || origins.iter().count() > 1
            || host.is_empty()
        {
            return (StatusCode::FORBIDDEN, "Request origin does not match Worth").into_response();
        }
    }
    let mut session = match session(&state, &cookie).await {
        Ok(s) => s,
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "Worth is temporarily unavailable",
            )
                .into_response();
        }
    };
    if session.user.is_none() && path == "/imports" && !is_get {
        return Redirect::to("/sign_in").into_response();
    }
    if path == "/sessions/revoke" && method != axum::http::Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let input = match input(req).await {
        Ok(v) => v,
        Err(_) => return (StatusCode::BAD_REQUEST, "Invalid request or upload").into_response(),
    };
    let effective_method = if input.params.s("_method").is_empty() {
        method.as_str().to_string()
    } else {
        input.params.s("_method").to_uppercase()
    };
    let recovery_params = if ["/sign_in", "/sign_up", "/sign_out", "/password"]
        .contains(&path.as_str())
        || path.starts_with("/api/")
    {
        json!({"email":input.params.s("email")})
    } else {
        input.params.clone()
    };
    let result: Result<Response> = async {
        if !is_get {
            let supplied = if !header_csrf.is_empty() {
                header_csrf.as_str()
            } else {
                input.params.s("authenticity_token")
            };
            if !bool::from(supplied.as_bytes().ct_eq(session.csrf.as_bytes())) {
                return Ok((
                    StatusCode::FORBIDDEN,
                    "Your form expired. Reload the page and try again.",
                )
                    .into_response());
            }
        }
        if path.starts_with("/api/passkeys/") {
            if method != axum::http::Method::POST {
                return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response());
            }
            return Ok(passkeys::handle(&state, &mut session, &path, &input.params).await);
        }
        if ["/sign_in", "/sign_up", "/sign_out"].contains(&path.as_str()) && !is_get {
            return authenticate(&state, &mut session, &path, &input.params).await;
        }
        if session.user.is_none()
            && !(["/sign_in", "/sign_up", "/sign_in/passkey"].contains(&path.as_str()) && is_get)
        {
            if path.starts_with("/api/") {
                return Ok((
                    StatusCode::UNAUTHORIZED,
                    axum::Json(json!({"error":"unauthorized"})),
                )
                    .into_response());
            }
            return Ok(Redirect::to("/sign_in").into_response());
        }
        if path == "/sessions/revoke" {
            return sign_out_everywhere(&state, &mut session).await;
        }
        if is_get {
            crate::views::page(&state, &session, &path, &input.params, None).await
        } else {
            crate::actions::mutate(&state, &mut session, &path, &effective_method, input).await
        }
    }
    .await;
    let mut response = match result {
        Ok(r) => r,
        Err(error) => {
            let message = if let Some(db_error) = error.downcast_ref::<sqlx::Error>() {
                match db_error
                    .as_database_error()
                    .and_then(|e| e.code())
                    .as_deref()
                {
                    Some("23505") => {
                        "That record already exists. Choose a different value.".to_string()
                    }
                    _ => {
                        "The change could not be saved. Check the fields and try again.".to_string()
                    }
                }
            } else {
                error.to_string()
            };
            tracing::warn!("Request validation or operation failed");
            if path.starts_with("/api/") {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    axum::Json(json!({"error":message})),
                )
                    .into_response()
            } else {
                let body = format!(
                    "<!doctype html><html lang=\"en\"><head><title>Review your changes · Worth</title><link rel=\"stylesheet\" href=\"/assets/application.css\"><link rel=\"stylesheet\" href=\"/assets/worth.css\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"></head><body><main class=\"error-page\"><a class=\"wordmark\" href=\"/\">worth</a><h1>Review your changes</h1><p role=\"alert\">{}</p><p>Use Back to return to your form with your entries, then correct the fields and submit again.</p><a href=\"/\">Return to Worth</a></main></body></html>",
                    escape(&message)
                );
                let mut recovery = recovery_params.clone();
                if let Some(fields) = recovery.as_object_mut() {
                    fields.remove("authenticity_token");
                }
                recovery["_recover_form"] = json!(!is_get);
                let recovery_path = path
                    .strip_suffix("/split")
                    .or_else(|| path.strip_suffix("/unsplit"))
                    .unwrap_or(&path);
                let recovery_path = if !is_get
                    && path == "/transactions/bulk_update"
                    && recovery.s("duplicate_review") == "1"
                {
                    "/transactions/duplicates"
                } else if !is_get && recovery_path == "/transactions" {
                    "/transactions/new"
                } else {
                    recovery_path
                };
                match crate::views::page(&state, &session, recovery_path, &recovery, Some(&message))
                    .await
                {
                    Ok(mut response) => {
                        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
                        response
                    }
                    Err(_) => (StatusCode::UNPROCESSABLE_ENTITY, Html(body)).into_response(),
                }
            }
        }
    };
    let cookie = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=86400{}",
        cookie_name(&state),
        session.token,
        if state.secure_cookies { "; Secure" } else { "" }
    );
    response
        .headers_mut()
        .insert(header::SET_COOKIE, cookie.parse().unwrap());
    response
}
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
// Keep edits, protected fields and selection IDs out of export, paging and return URLs.
pub(crate) fn transaction_query(p: &Value) -> String {
    let filters = [
        "q",
        "from",
        "to",
        "account_id",
        "category_id",
        "currency",
        "source",
        "source_account_name",
        "tag",
        "min_amount",
        "max_amount",
        "flow",
        "flag",
        "expense_type",
        "reportable",
        "sort",
        "direction",
        "per_page",
    ];
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(filters.into_iter().filter_map(|key| {
            p[key]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(|value| (key, value))
        }))
        .finish()
}

pub fn redirect(path: &str, note: &str) -> Response {
    let separator = if path.contains('?') { '&' } else { '?' };
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("notice", note)
        .finish();
    Redirect::to(&format!("{path}{separator}{query}")).into_response()
}
async fn sign_out_everywhere(state: &AppState, session: &mut Session) -> Result<Response> {
    let user = session
        .user
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Sign in again."))?;
    let id = user.id("id");
    let mut tx = state.pool.begin().await?;
    // Rotate the account version as well as removing sessions. This invalidates
    // passkey ceremonies and logins already in flight on another device.
    sqlx::query(
        "UPDATE users SET session_token=$1,updated_at=now()
        WHERE id=$2 AND session_token=$3 RETURNING id",
    )
    .bind(random_token())
    .bind(id)
    .bind(user.s("session_token"))
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM passkey_challenges WHERE user_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM web_sessions WHERE user_id=$1 AND token_hash<>$2")
        .bind(id)
        .bind(domain::hash(&session.token))
        .execute(&mut *tx)
        .await?;
    rotate(
        tx,
        session,
        None,
        Verification::None,
        Some("signed_out_everywhere"),
    )
    .await?;
    Ok(redirect("/sign_in", "Signed out of Worth on all devices."))
}

async fn authenticate(
    state: &AppState,
    session: &mut Session,
    path: &str,
    p: &Value,
) -> Result<Response> {
    if path == "/sign_out" {
        rotate(
            state.pool.begin().await?,
            session,
            None,
            Verification::None,
            None,
        )
        .await?;
        return Ok(Redirect::to("/sign_in").into_response());
    }
    let fields = if p["user"].is_object() { &p["user"] } else { p };
    let email = fields.s("email").trim().to_lowercase();
    if email.len() > 254 {
        bail!("Enter a valid email address")
    }
    let password = fields.s("password");
    if !passwords::allowed(state, session, &email).await? {
        return Ok(passwords::limited());
    }
    let user = if path == "/sign_up" {
        if !state.allow_signup && !state.invited(&email, fields.s("invitation")) {
            bail!("Check the email and invitation code or request a new invitation")
        }
        if !email.contains('@') {
            bail!("Enter a valid email address")
        }
        let digest = passwords::digest(
            password,
            fields.s("password_confirmation"),
            &state.password_blocklist,
        )
        .await?;
        let mut tx = state.pool.begin().await?;
        let user=sqlx::query_scalar::<_,Value>("INSERT INTO users(email,password_digest,session_token,password_nfc) VALUES($1,$2,$3,true) RETURNING to_jsonb(users)").bind(email).bind(digest).bind(random_token()).fetch_one(&mut *tx).await?;
        rotate(
            tx,
            session,
            Some(user),
            Verification::None,
            Some("account_created"),
        )
        .await?;
        return Ok(Redirect::to("/").into_response());
    } else {
        let user: Option<Value> =
            sqlx::query_scalar("SELECT to_jsonb(u) FROM users u WHERE lower(email)=$1")
                .bind(&email)
                .fetch_optional(&state.pool)
                .await?;
        if !passwords::verify(password, user.as_ref().unwrap_or(&Value::Null)).await?
            || user.is_none()
        {
            bail!("Email or password is incorrect")
        }
        user.unwrap()
    };
    if passkeys::begin_login(state, session, &user).await? {
        return Ok(Redirect::to("/sign_in/passkey").into_response());
    }
    // Rehash only a completed password-only sign-in. Preserve the exact
    // verified bytes. Never overwrite a concurrent password or factor change.
    let upgrade = if user.s("password_digest").starts_with("$2") {
        Some(passwords::hash(password.to_owned()).await?)
    } else {
        None
    };
    let mut tx = state.pool.begin().await?;
    if let Some(replacement) = upgrade {
        sqlx::query(
            "UPDATE users SET password_digest=$1, updated_at=now()
             WHERE id=$2 AND session_token=$3 AND password_digest=$4 RETURNING id",
        )
        .bind(replacement)
        .bind(user.id("id"))
        .bind(user.s("session_token"))
        .bind(user.s("password_digest"))
        .fetch_one(&mut *tx)
        .await?;
    }
    rotate(
        tx,
        session,
        Some(user),
        Verification::None,
        Some("signed_in"),
    )
    .await?;
    Ok(Redirect::to("/").into_response())
}
pub async fn change_password(
    state: &AppState,
    session: &mut Session,
    p: &Value,
) -> Result<Response> {
    let user = session.user.as_ref().unwrap();
    let fields = if p["user"].is_object() { &p["user"] } else { p };
    if !passwords::allowed(state, session, user.s("email")).await? {
        return Ok(passwords::limited());
    }
    if !passwords::verify(fields.s("current_password"), user).await? {
        bail!("Current password is incorrect")
    }
    let digest = passwords::digest(
        fields.s("password"),
        fields.s("password_confirmation"),
        &state.password_blocklist,
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    let user:Value=sqlx::query_scalar("UPDATE users SET password_digest=$1,session_token=$2,password_nfc=true,updated_at=now() WHERE id=$3 AND session_token=$4 RETURNING to_jsonb(users)").bind(digest).bind(random_token()).bind(user.id("id")).bind(user.s("session_token")).fetch_one(&mut *tx).await?;
    rotate(
        tx,
        session,
        Some(user),
        Verification::None,
        Some("password_changed"),
    )
    .await?;
    Ok(redirect(
        "/",
        "Password changed; other sessions have been signed out.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn readiness_fails_closed_while_liveness_stays_up() -> Result<()> {
        use tower::ServiceExt;
        let pool = PgPoolOptions::new().connect_lazy("postgresql://localhost/unused")?;
        pool.close().await;
        let app = router(AppState::new(pool, [0; 32], false)?);
        for (path, status) in [
            ("/up", StatusCode::OK),
            ("/ready", StatusCode::SERVICE_UNAVAILABLE),
            ("/sign_in", StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let r = app
                .clone()
                .oneshot(Request::get(path).body(axum::body::Body::empty())?)
                .await?;
            assert_eq!(r.status(), status);
            assert_eq!(r.headers()["cache-control"], "no-store");
            assert!(!r.headers().contains_key("set-cookie"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn bounded_forms_keep_normal_arrays_and_require_object_bodies() -> Result<()> {
        assert_eq!(
            parse_pairs("ids[]=7&ids[]=8&splits[0][name]=Rent")?,
            json!({"ids":["7","8"],"splits":{"0":{"name":"Rent"}}})
        );
        assert!(parse_pairs("a[b][c][d][e][f][g][h][i]=1").is_err());
        assert!(parse_pairs("[]=absent").is_err());
        let req = Request::post("/sign_in?password=ignored&authenticity_token=ignored")
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from("{}"))?;
        assert_eq!(input(req).await?.params, json!({}));
        let req = Request::post("/sign_in")
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from("[]"))?;
        assert!(input(req).await.is_err());
        Ok(())
    }
}
