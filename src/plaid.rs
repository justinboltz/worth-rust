pub use crate::protected::{decrypt, encrypt};
use crate::{
    db,
    domain::{self, Record},
    web::{AppState, random_token},
};
use anyhow::{Result, bail};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) fn aad(user: i64, item: &str) -> String {
    format!("worth:plaid:{user}:{item}")
}
async fn post(state: &AppState, path: &str, mut body: Value) -> Result<Value> {
    body["client_id"] = json!(
        std::env::var("PLAID_CLIENT_ID")
            .map_err(|_| anyhow::anyhow!("Configure PLAID_CLIENT_ID and PLAID_SECRET in .env"))?
    );
    body["secret"] = json!(
        std::env::var("PLAID_SECRET")
            .map_err(|_| anyhow::anyhow!("Configure PLAID_CLIENT_ID and PLAID_SECRET in .env"))?
    );
    let env = std::env::var("PLAID_ENV").unwrap_or_else(|_| "sandbox".into());
    let base = match env.as_str() {
        "sandbox" => "https://sandbox.plaid.com",
        "development" => "https://development.plaid.com",
        "production" => "https://production.plaid.com",
        _ => bail!("Unsupported Plaid environment"),
    };
    let response = state
        .http
        .post(format!("{base}{path}"))
        .header("Plaid-Version", "2020-09-14")
        .json(&body)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Bank connection request failed; try again later"))?;
    let status = response.status();
    let result: Value = response
        .json()
        .await
        .map_err(|_| anyhow::anyhow!("Plaid returned an unreadable response"))?;
    if !status.is_success() || !result.s("error_code").is_empty() {
        bail!(
            "Plaid error: {}",
            if result.s("error_code").is_empty() {
                "provider_unavailable"
            } else {
                result.s("error_code")
            }
        )
    }
    Ok(result)
}
pub async fn enqueue(state: &AppState, user: i64, item: i64) -> Result<bool> {
    let mut tx = state.pool.begin().await?;
    let inserted = enqueue_in(&mut tx, user, item).await?;
    tx.commit().await?;
    Ok(inserted)
}
async fn enqueue_in(tx: &mut PgConnection, user: i64, item: i64) -> Result<bool> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT id FROM plaid_items WHERE user_id=$1 AND id=$2 FOR UPDATE")
            .bind(user)
            .bind(item)
            .fetch_optional(&mut *tx)
            .await?;
    if found.is_none() {
        bail!("Connection not found")
    };
    let token = random_token();
    let inserted=sqlx::query("INSERT INTO sync_jobs(plaid_item_id,request_token) VALUES($1,$2) ON CONFLICT(plaid_item_id) DO NOTHING").bind(item).bind(&token).execute(&mut *tx).await?.rows_affected()>0;
    if inserted {
        sqlx::query(
            "UPDATE plaid_items SET sync_requested_at=now(),sync_request_token=$1 WHERE id=$2",
        )
        .bind(token)
        .bind(item)
        .execute(&mut *tx)
        .await?;
    }
    Ok(inserted)
}
// Institution metadata is shared by multiple users. Only accept the bank's
// identity from Plaid's authenticated accounts response, never the browser.
fn institution_info<'a>(accounts: &'a Value, provider: &str) -> Result<(&'a str, &'a str)> {
    let item = &accounts["item"];
    let id = item.s("institution_id");
    if id.is_empty() || item.s("item_id") != provider {
        bail!("Plaid did not confirm the institution for this connection")
    }
    let name = item.s("institution_name").trim();
    Ok((id, if name.is_empty() { id } else { name }))
}

pub async fn api(state: &AppState, user: i64, path: &str, p: &Value) -> Result<Response> {
    if path.ends_with("/link_token") {
        let products = std::env::var("PLAID_PRODUCTS").unwrap_or_else(|_| "transactions".into());
        let countries = std::env::var("PLAID_COUNTRY_CODES").unwrap_or_else(|_| "US".into());
        let mut body = json!({"client_name":"Worth","user":{"client_user_id":user.to_string()},"products":products.split(',').map(str::trim).collect::<Vec<_>>(),"country_codes":countries.split(',').map(str::trim).collect::<Vec<_>>(),"language":"en","transactions":{"days_requested":std::env::var("PLAID_TRANSACTIONS_DAYS_REQUESTED").ok().and_then(|s|s.parse::<u32>().ok()).unwrap_or(730)}});
        if let Ok(uri) = std::env::var("PLAID_REDIRECT_URI") {
            body["redirect_uri"] = json!(uri)
        }
        let response = post(state, "/link/token/create", body).await?;
        return Ok(Json(json!({"link_token":response["link_token"]})).into_response());
    }
    if path.ends_with("/exchange_public_token") {
        if p.s("public_token").is_empty() {
            bail!("A public token is required")
        }
        let exchange = post(
            state,
            "/item/public_token/exchange",
            json!({"public_token":p["public_token"]}),
        )
        .await?;
        let token = exchange.s("access_token");
        let provider = exchange.s("item_id");
        if token.is_empty() || provider.is_empty() {
            bail!("Plaid returned an incomplete connection")
        }
        let accounts = post(state, "/accounts/get", json!({"access_token":token})).await?;
        let (institution_id, institution_name) = institution_info(&accounts, provider)?;
        let mut tx = state.pool.begin().await?;
        sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
            .bind(user)
            .execute(&mut *tx)
            .await?;
        let existing: Option<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(p) FROM plaid_items p WHERE plaid_item_id=$1 FOR UPDATE",
        )
        .bind(provider)
        .fetch_optional(&mut *tx)
        .await?;
        if existing.as_ref().is_some_and(|r| r.id("user_id") != user) {
            bail!("This bank connection is already linked to another user")
        }
        let institution:i64=sqlx::query_scalar("INSERT INTO institutions(plaid_institution_id,name) VALUES($1,$2) ON CONFLICT(plaid_institution_id) DO UPDATE SET name=excluded.name,updated_at=now() RETURNING id").bind(institution_id).bind(institution_name).fetch_one(&mut *tx).await?;
        let item=db::save(&mut tx,"plaid_items",user,existing.map(|r|r.id("id")),json!({"institution_id":institution,"plaid_item_id":provider,"access_token":encrypt(&state.encryption_key,token,&aad(user,provider))?,"status":"active"})).await?;
        let rows = accounts["accounts"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Plaid account list missing"))?;
        upsert_accounts(&mut tx, user, item.id("id"), rows).await?;
        // A relink replaces the credential and any job using the old one.
        // Publish the item, accounts and initial refresh in one transaction.
        sqlx::query("DELETE FROM sync_jobs WHERE plaid_item_id=$1")
            .bind(item.id("id"))
            .execute(&mut *tx)
            .await?;
        enqueue_in(&mut tx, user, item.id("id")).await?;
        tx.commit().await?;
        return Ok(
            Json(json!({"plaid_item":{"id":item.id("id")},"accounts":rows.len()})).into_response(),
        );
    }
    if path.ends_with("/sync") {
        let id = path.split('/').nth(5).unwrap_or("").parse::<i64>()?;
        let enqueued = enqueue(state, user, id).await?;
        if p["async"] == false || p.s("async") == "false" || p.s("async") == "0" {
            if !enqueued {
                return Ok((
                    StatusCode::CONFLICT,
                    Json(json!({"error":"sync_in_progress"})),
                )
                    .into_response());
            }
            let job:Value=sqlx::query_scalar("UPDATE sync_jobs SET locked_at=now(),attempts=attempts+1 WHERE plaid_item_id=$1 AND locked_at IS NULL RETURNING to_jsonb(sync_jobs)").bind(id).fetch_optional(&state.pool).await?.ok_or_else(||anyhow::anyhow!("Refresh already started in background"))?;
            let result = run_job(state, &job).await;
            if result.is_err() {
                record_failure(state, &job).await?;
            }
            return Ok(Json(result?).into_response());
        }
        return Ok((StatusCode::ACCEPTED,Json(json!({"enqueued":enqueued,"status":if enqueued{"enqueued"}else{"busy"},"plaid_item":{"id":id}}))).into_response());
    }
    Ok((StatusCode::NOT_FOUND, Json(json!({"error":"not_found"}))).into_response())
}
fn bank_amount(value: &Value) -> Result<rust_decimal::Decimal> {
    let raw = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => bail!("Bank amount missing"),
    };
    domain::amount(&raw).map_err(|_| anyhow::anyhow!("Bank amount does not fit the ledger"))
}
pub async fn upsert_accounts(
    conn: &mut PgConnection,
    user: i64,
    item: i64,
    rows: &[Value],
) -> Result<()> {
    for payload in rows {
        if payload.s("account_id").trim().is_empty() || !payload["balances"].is_object() {
            bail!("Incomplete bank account")
        }
        for field in ["available", "current", "limit"] {
            let amount = &payload["balances"][field];
            if !amount.is_null() {
                bank_amount(amount)?;
            }
        }
        let id: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM accounts WHERE user_id=$1 AND plaid_account_id=$2 AND plaid_item_id=$3",
        )
        .bind(user)
        .bind(payload.s("account_id"))
        .bind(item)
        .fetch_optional(&mut *conn)
        .await?;
        let b = &payload["balances"];
        let currency = if b.s("iso_currency_code").is_empty() {
            b["unofficial_currency_code"].clone()
        } else {
            b["iso_currency_code"].clone()
        };
        let account=db::save(conn,"accounts",user,id,json!({"plaid_item_id":item,"plaid_account_id":payload["account_id"],"name":payload["name"],"official_name":payload["official_name"],"account_type":payload["type"],"subtype":payload["subtype"],"mask":payload["mask"],"iso_currency_code":currency,"current_balance":b["current"],"available_balance":b["available"],"limit_balance":b["limit"]})).await?;
        if !b["current"].is_null() {
            let existing:Option<i64>=sqlx::query_scalar("SELECT id FROM balance_snapshots WHERE user_id=$1 AND account_id=$2 AND as_of_date=$3").bind(user).bind(account.id("id")).bind(domain::today()).fetch_optional(&mut *conn).await?;
            db::save(conn,"balance_snapshots",user,existing,json!({"account_id":account.id("id"),"as_of_date":domain::today(),"current_balance":b["current"],"available_balance":b["available"],"iso_currency_code":currency})).await?;
        }
    }
    Ok(())
}
pub async fn upsert_transactions(
    conn: &mut PgConnection,
    user: i64,
    item: i64,
    rows: &[Value],
) -> Result<()> {
    let rules = db::rows(conn, "transaction_rules", user).await?;
    for p in rows {
        if p.s("transaction_id").trim().is_empty()
            || domain::date(p.s("date")).is_err()
            || !p["pending"].is_boolean()
        {
            bail!("Incomplete bank transaction")
        }
        let amount = bank_amount(&p["amount"])?;
        let account: i64 = sqlx::query_scalar(
            "SELECT id FROM accounts WHERE user_id=$1 AND plaid_item_id=$2 AND plaid_account_id=$3",
        )
        .bind(user)
        .bind(item)
        .bind(p.s("account_id"))
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Bank transaction references an unavailable account"))?;
        let existing:Option<Value>=sqlx::query_scalar("SELECT to_jsonb(t) FROM transactions t WHERE user_id=$1 AND plaid_item_id=$4 AND (plaid_transaction_id=$2 OR ($3<>'' AND plaid_transaction_id=$3)) ORDER BY (plaid_transaction_id=$2) DESC LIMIT 1").bind(user).bind(p.s("transaction_id")).bind(p.s("pending_transaction_id")).bind(item).fetch_optional(&mut *conn).await?;
        let id = existing.as_ref().map(|t| t.id("id"));
        let mut t = existing.clone().unwrap_or_else(|| json!({"user_id":user}));
        let changed_split = t.flag("is_split") && t.dec("amount") != amount;
        let currency = if !p.s("iso_currency_code").is_empty() {
            p["iso_currency_code"].clone()
        } else {
            p["unofficial_currency_code"].clone()
        };
        let attrs = json!({"account_id":account,"plaid_item_id":item,"plaid_transaction_id":p["transaction_id"],"source":"plaid","source_transaction_id":null,"pending":p.flag("pending"),"amount":p["amount"],"iso_currency_code":currency,"date":p["date"],"authorized_date":p["authorized_date"],"name":if !p.s("name").is_empty(){p.s("name")}else if !p.s("merchant_name").is_empty(){p.s("merchant_name")}else{"Transaction"},"merchant_name":p["merchant_name"],"merchant_entity_id":p["merchant_entity_id"],"payment_channel":p["payment_channel"],"pending_transaction_id":p["pending_transaction_id"],"original_description":p["original_description"],"raw_payload":p});
        for (k, v) in attrs.as_object().unwrap() {
            t[k] = v.clone()
        }
        if changed_split {
            t["split_needs_review"] = json!(true)
        }
        if id.is_none() {
            for r in &rules {
                domain::apply_rule(r, &mut t)
            }
        }
        let t = db::save(conn, "transactions", user, id, t).await?;
        if t.flag("is_split") {
            sqlx::query("UPDATE transactions SET date=$1,iso_currency_code=$2,updated_at=now() WHERE user_id=$3 AND parent_id=$4").bind(t.day("date")).bind(t.s("iso_currency_code")).bind(user).bind(t.id("id")).execute(&mut *conn).await?;
        }
    }
    Ok(())
}
// Gather a complete update before locking the user's ledger. On a provider
// mutation the first set of pages is discarded, including its partial cursor.
async fn collect_pages<F: Future<Output = Result<Value>> + Send>(
    initial: &str,
    mut fetch: impl FnMut(String) -> F,
) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>, String)> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let mut cursor = initial.to_string();
        let mut added = vec![];
        let mut modified = vec![];
        let mut removed = vec![];
        let mut retry = false;
        let mut pages = std::collections::HashSet::new();
        loop {
            let response = match fetch(cursor.clone()).await {
                Ok(v) => v,
                Err(e)
                    if e.to_string()
                        .contains("TRANSACTIONS_SYNC_MUTATION_DURING_PAGINATION")
                        && attempt < 2 =>
                {
                    retry = true;
                    break;
                }
                Err(e) => return Err(e),
            };
            for (key, dest) in [
                ("added", &mut added),
                ("modified", &mut modified),
                ("removed", &mut removed),
            ] {
                dest.extend(
                    response[key]
                        .as_array()
                        .ok_or_else(|| anyhow::anyhow!("Incomplete sync page"))?
                        .iter()
                        .cloned(),
                )
            }
            cursor = response.s("next_cursor").into();
            if cursor.is_empty() {
                bail!("Plaid sync cursor missing")
            };
            if !response["has_more"]
                .as_bool()
                .ok_or_else(|| anyhow::anyhow!("Incomplete sync page"))?
            {
                break;
            }
            if !pages.insert(cursor.clone()) || cursor == initial {
                bail!("Bank sync did not advance. Worth will retry later.")
            }
        }
        if retry {
            continue;
        }
        return Ok((added, modified, removed, cursor));
    }
}

async fn run_job(state: &AppState, job: &Value) -> Result<Value> {
    let item: Value = sqlx::query_scalar(
        "SELECT to_jsonb(p) FROM plaid_items p WHERE id=$1 AND sync_request_token=$2",
    )
    .bind(job.id("plaid_item_id"))
    .bind(job.s("request_token"))
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| anyhow::anyhow!("Refresh request superseded"))?;
    let user = item.id("user_id");
    let token = decrypt(
        &state.encryption_key,
        item.s("access_token"),
        &aad(user, item.s("plaid_item_id")),
    )?;
    let accounts = post(state, "/accounts/get", json!({"access_token":token})).await?;
    let (added, modified, removed, cursor) = collect_pages(item.s("cursor"), |cursor: String| {
        let mut body = json!({"access_token":token,"count":500});
        if !cursor.is_empty() {
            body["cursor"] = json!(cursor)
        }
        post(state, "/transactions/sync", body)
    })
    .await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    let current = db::owned(&mut tx, "plaid_items", user, item.id("id")).await?;
    if current.s("sync_request_token") != job.s("request_token")
        || current.s("cursor") != item.s("cursor")
    {
        bail!("Refresh request superseded")
    };
    // A reclaimed attempt must never publish data from its predecessor.
    settle_claim(&mut tx, job, true).await?;
    upsert_accounts(
        &mut tx,
        user,
        item.id("id"),
        accounts["accounts"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Bank accounts missing"))?,
    )
    .await?;
    upsert_transactions(&mut tx, user, item.id("id"), &added).await?;
    upsert_transactions(&mut tx, user, item.id("id"), &modified).await?;
    for r in &removed {
        if r.s("transaction_id").trim().is_empty() {
            bail!("Incomplete bank removal")
        }
        let id:Option<i64>=sqlx::query_scalar("SELECT id FROM transactions WHERE user_id=$1 AND plaid_item_id=$2 AND plaid_transaction_id=$3").bind(user).bind(item.id("id")).bind(r.s("transaction_id")).fetch_optional(&mut *tx).await?;
        if let Some(id) = id {
            sqlx::query("DELETE FROM transactions WHERE user_id=$1 AND parent_id=$2")
                .bind(user)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            db::delete(&mut tx, "transactions", user, id).await?;
        }
    }
    domain::refresh(&mut tx, user).await?;
    db::save(
        &mut tx,
        "plaid_items",
        user,
        Some(item.id("id")),
        json!({"cursor":cursor,"last_synced_at":chrono::Utc::now().naive_utc(),"status":"active"}),
    )
    .await?;
    tx.commit().await?;
    Ok(
        json!({"plaid_item":{"id":item.id("id")},"added":added.len(),"modified":modified.len(),"removed":removed.len()}),
    )
}
async fn record_failure(state: &AppState, job: &Value) -> Result<()> {
    let mut tx = state.pool.begin().await?;
    settle_claim(&mut tx, job, false).await?;
    tx.commit().await?;
    Ok(())
}

// Take locks in the same order as enqueue. On success, removal of the job,
// balances, transactions and the sync cursor all commit or roll back together.
async fn settle_claim(conn: &mut PgConnection, job: &Value, success: bool) -> Result<()> {
    let item = job.id("plaid_item_id");
    let token = job.s("request_token");
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM plaid_items
        WHERE id=$1 AND sync_request_token=$2 FOR UPDATE",
    )
    .bind(item)
    .bind(token)
    .fetch_optional(&mut *conn)
    .await?;
    if current.is_none() {
        bail!("Refresh request superseded");
    }
    // request_token spans retries. attempts identifies which worker holds this lease.
    let done = success || job.id("attempts") >= 5;
    let sql = if done {
        "DELETE FROM sync_jobs WHERE id=$1 AND plaid_item_id=$2 AND request_token=$3
          AND attempts=$4 AND locked_at IS NOT NULL"
    } else {
        "UPDATE sync_jobs SET locked_at=NULL,available_at=now()+interval '1 minute'*attempts,
         last_error='Refresh failed. Retry scheduled.' WHERE id=$1 AND plaid_item_id=$2 AND request_token=$3
         AND attempts=$4 AND locked_at IS NOT NULL"
    };
    let changed = sqlx::query(sql)
        .bind(job.id("id"))
        .bind(item)
        .bind(token)
        .bind(job.id("attempts"))
        .execute(&mut *conn)
        .await?;
    if changed.rows_affected() != 1 {
        bail!("Refresh attempt superseded");
    }
    sqlx::query(
        "UPDATE plaid_items SET
        sync_requested_at=CASE WHEN $1 THEN NULL ELSE sync_requested_at END,
        sync_request_token=CASE WHEN $1 THEN NULL ELSE sync_request_token END,
        status=CASE WHEN $2 THEN status ELSE 'errored' END WHERE id=$3",
    )
    .bind(done)
    .bind(success)
    .bind(item)
    .execute(conn)
    .await?;
    Ok(())
}
pub async fn worker(state: AppState) {
    loop {
        let job=sqlx::query_scalar::<_,Value>("UPDATE sync_jobs SET locked_at=now(),attempts=attempts+1 WHERE id=(SELECT id FROM sync_jobs WHERE available_at<=now() AND (locked_at IS NULL OR locked_at<now()-interval '20 minutes') ORDER BY id FOR UPDATE SKIP LOCKED LIMIT 1) RETURNING to_jsonb(sync_jobs)").fetch_optional(&state.pool).await;
        match job {
            Ok(Some(job)) => {
                let result = run_job(&state, &job).await;
                if result.is_err() {
                    tracing::warn!(
                        job_id = job.id("id"),
                        "Bank refresh failed; see connection status"
                    );
                    if record_failure(&state, &job).await.is_err() {
                        tracing::warn!("Bank refresh lease ended or update failed")
                    }
                }
            }
            Ok(None) => {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            Err(_) => {
                tracing::error!("Bank refresh queue unavailable");
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires disposable WORTH_TEST_ADMIN_URL"]
    async fn refresh_attempts_are_atomic_and_exclusive() -> Result<()> {
        use sqlx::Connection;
        let mut conn = PgConnection::connect(&std::env::var("WORTH_TEST_ADMIN_URL")?).await?;
        // No provider or permanent tables involved. Require a private temporary schema.
        sqlx::raw_sql(
            "CREATE TEMP TABLE plaid_items(id bigint, sync_request_token text,
             status text, sync_requested_at timestamptz);
            CREATE TEMP TABLE sync_jobs(id bigint, plaid_item_id bigint, request_token text,
             attempts integer, locked_at timestamptz, available_at timestamptz, last_error text);
            SET search_path TO pg_temp;
            INSERT INTO plaid_items VALUES(7,'request','active',now());
            INSERT INTO sync_jobs VALUES(41,7,'request',2,now(),now(),NULL);",
        )
        .execute(&mut conn)
        .await?;
        let mut claim = json!({"id":41,"plaid_item_id":7,"request_token":"request","attempts":1});
        for success in [true, false] {
            let mut tx = conn.begin().await?;
            assert!(settle_claim(&mut tx, &claim, success).await.is_err());
            tx.rollback().await?;
        }
        claim["attempts"] = json!(2);
        let mut tx = conn.begin().await?;
        settle_claim(&mut tx, &claim, true).await?;
        tx.rollback().await?; // Simulate a failed ledger write after claiming.
        let pending="SELECT count(*) FROM sync_jobs j JOIN plaid_items p ON p.id=j.plaid_item_id
            AND p.sync_request_token=j.request_token WHERE j.locked_at IS NOT NULL AND p.status='active'";
        assert_eq!(
            sqlx::query_scalar::<_, i64>(pending)
                .fetch_one(&mut conn)
                .await?,
            1
        );
        let mut tx = conn.begin().await?;
        settle_claim(&mut tx, &claim, false).await?;
        tx.commit().await?;
        let paused: bool =
            sqlx::query_scalar("SELECT locked_at IS NULL AND available_at>now() FROM sync_jobs")
                .fetch_one(&mut conn)
                .await?;
        assert!(paused);
        let mut tx = conn.begin().await?;
        assert!(settle_claim(&mut tx, &claim, true).await.is_err());
        tx.rollback().await?;
        for (attempt, success) in [(5, false), (3, true)] {
            let mut tx = conn.begin().await?;
            sqlx::query("UPDATE sync_jobs SET attempts=$1,locked_at=now()")
                .bind(attempt)
                .execute(&mut *tx)
                .await?;
            claim["attempts"] = json!(attempt);
            settle_claim(&mut tx, &claim, success).await?;
            let finished: bool = sqlx::query_scalar(
                "SELECT sync_request_token IS NULL AND sync_requested_at IS NULL
               AND NOT EXISTS (SELECT FROM sync_jobs) FROM plaid_items",
            )
            .fetch_one(&mut *tx)
            .await?;
            assert!(finished);
            if success {
                tx.commit().await?
            } else {
                tx.rollback().await?
            }
        }
        Ok(())
    }

    fn page(next: &str, more: bool) -> Value {
        json!({"added":[next], "modified":[],"removed":[],"next_cursor":next,"has_more":more})
    }
    #[tokio::test]
    async fn provider_mutation_restarts_from_durable_cursor() -> Result<()> {
        let mut calls = Vec::new();
        let mut last = page("end", false);
        last["modified"] = json!(["updated"]);
        last["removed"] = json!(["deleted"]);
        let mut responses = [
            Ok(page("discard", true)),
            Err(anyhow::anyhow!(
                "TRANSACTIONS_SYNC_MUTATION_DURING_PAGINATION"
            )),
            Ok(page("first", true)),
            Ok(last),
        ]
        .into_iter();
        let (added, modified, removed, next) = collect_pages("saved", |cursor: String| {
            calls.push(cursor);
            std::future::ready(responses.next().unwrap())
        })
        .await?;
        assert_eq!(calls, ["saved", "discard", "saved", "first"]);
        assert_eq!(added, [json!("first"), json!("end")]);
        assert_eq!(modified, [json!("updated")]);
        assert_eq!(removed, [json!("deleted")]);
        assert_eq!(next, "end");
        Ok(())
    }

    #[tokio::test]
    async fn incomplete_or_stalled_sync_can_never_publish_a_cursor() {
        for key in ["added", "removed", "modified", "next_cursor", "has_more"] {
            let mut invalid = page("next", false);
            invalid[key] = Value::Null;
            assert!(
                collect_pages("saved", |_| std::future::ready(Ok(invalid.clone())))
                    .await
                    .is_err()
            );
        }
        assert!(
            collect_pages("saved", |_| std::future::ready(Ok(page("repeat", true))))
                .await
                .is_err()
        );
        let mut calls = 0;
        let result = collect_pages("saved", |_| {
            calls += 1;
            std::future::ready(Err(anyhow::anyhow!(
                "TRANSACTIONS_SYNC_MUTATION_DURING_PAGINATION"
            )))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn provider_amounts_must_fit_without_rounding() -> Result<()> {
        assert_eq!(bank_amount(&json!(-23.4512))?, domain::amount("-23.4512")?);
        for bad in [
            Value::Null,
            json!(false),
            json!("invalid"),
            json!("5.12345"),
        ] {
            assert!(bank_amount(&bad).is_err());
        }
        Ok(())
    }

    #[test]
    fn institution_must_belong_to_the_exchanged_item() -> Result<()> {
        let mut accounts = json!({"item":{"item_id":"bank-item","institution_id":"bank-id","institution_name":"Test bank"}});
        assert_eq!(
            institution_info(&accounts, "bank-item")?,
            ("bank-id", "Test bank")
        );
        assert!(institution_info(&accounts, "different-item").is_err());
        accounts["item"]["institution_name"] = Value::Null;
        assert_eq!(
            institution_info(&accounts, "bank-item")?,
            ("bank-id", "bank-id")
        );
        accounts["item"]["institution_id"] = Value::Null;
        assert!(institution_info(&accounts, "bank-item").is_err());
        Ok(())
    }
}
