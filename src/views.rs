use crate::{
    actions, db,
    domain::{self, Ledger, Record},
    imports,
    web::{AppState, Session},
};
use anyhow::{Result, bail};
use axum::{
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use chrono::{Duration, Months};
use rust_decimal::Decimal;
use serde_json::{Value, json};

fn paginate_preview(preview: &mut Value, context: &mut Value, params: &Value, tiller: bool) {
    // CSV duplicate choices are submitted together, so keep those rows on one page.
    if let Some(rows) = preview["rows"].as_array_mut() {
        rows.retain(|r| match params.s("review") {
            "duplicates" => r.flag("duplicate") && !r.flag("existing") && !r.flag("conflict"),
            "changes" => r.flag("conflict"),
            _ => true,
        });
        let per_page = if tiller { 50 } else { rows.len().max(1) };
        let (page, pages) = retain_page(rows, params.id("page"), per_page);
        context["preview_pages"] = json!(pages);
        context["preview_page"] = json!(page);
    }
    if let Some(rows) = preview["balances"].as_array_mut() {
        context["balance_count"] = json!(rows.len());
        let (page, pages) = retain_page(rows, params.id("balance_page"), 100);
        context["balance_pages"] = json!(pages);
        context["balance_page"] = json!(page);
    }
}

fn retain_page(rows: &mut Vec<Value>, requested: i64, per_page: usize) -> (usize, usize) {
    let pages = rows.len().div_ceil(per_page).max(1);
    let page = requested.clamp(1, pages as i64) as usize;
    rows.truncate(page * per_page);
    rows.drain(..(page - 1) * per_page);
    (page, pages)
}

pub async fn page(
    state: &AppState,
    session: &Session,
    path: &str,
    p: &Value,
    error: Option<&str>,
) -> Result<Response> {
    let user = session.user.as_ref().map(|u| u.id("id")).unwrap_or(0);
    let mut conn = state.pool.acquire().await?;
    let l = if user == 0 {
        Ledger::default()
    } else {
        Ledger::load(&mut conn, user).await?
    };
    let mut categories = l
        .categories
        .iter()
        .map(|c| {
            let mut v = c.clone();
            v["display_name"] = json!(l.category_name(c.id("id")));
            v["expense_type"] = json!(l.category_expense(c.id("id")));
            v["expense_preference"] = json!(
                l.expenses
                    .iter()
                    .find(|choice| choice.id("category_id") == c.id("id"))
                    .map(|choice| choice.s("expense_type"))
            );
            v
        })
        .collect::<Vec<_>>();
    categories.sort_by(|a, b| a.s("display_name").cmp(b.s("display_name")));
    let parts = path.trim_matches('/').split('/').collect::<Vec<_>>();
    let section = parts[0];
    let id = parts.get(1).and_then(|s| s.parse::<i64>().ok());
    let mut context = json!({"path":path,"params":p,"csrf":session.csrf,"signed_in":user!=0,"user_id":user,"categories":categories,"accounts":l.accounts,"assets":l.assets,"today":domain::today(),"currencies":domain::CURRENCIES,"flags":domain::FLAGS,"notice":p["notice"],"draft":{},"screen":"dashboard","title":"Overview","form_action":"","form_method":"POST"});
    let nav = vec![
        ("/", "Overview"),
        ("/transactions", "Transactions"),
        ("/budgets", "Budgets"),
        ("/recurring", "Recurring"),
        ("/trends", "Trends"),
        ("/categories", "Categories"),
        ("/my-assets", "Assets"),
        ("/imports/new", "Import data"),
    ];
    context["navigation"]=json!(nav.iter().map(|(href,label)|json!({"href":href,"label":label,"active":if *href=="/"{path=="/"}else{path.starts_with(href.trim_end_matches("/new"))}})).collect::<Vec<_>>());
    match section {
        "sign_in" | "sign_up" | "password" => {
            context["screen"] = json!("auth");
            context["auth_kind"] = json!(section);
            context["allow_signup"] = json!(state.signup_available());
            context["require_invite"] = json!(!state.allow_signup);
            if path == "/sign_in/passkey" {
                // A separate browser session (for example, an Android Custom
                // Tab) must start its own sign-in before it can use a passkey.
                if user != 0 {
                    return Ok(axum::response::Redirect::to("/").into_response());
                }
                let pending: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM passkey_challenges WHERE session_hash=$1 AND purpose='login' AND expires_at>now())"
                ).bind(domain::hash(&session.token)).fetch_one(&mut *conn).await?;
                if !pending {
                    return Ok(axum::response::Redirect::to("/sign_in").into_response());
                }
                context["auth_kind"] = json!("passkey");
            } else if section == "password" && user != 0 {
                context["screen"] = json!("security");
                // Only expose aggregate session information, never tokens or request metadata.
                let sessions: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM web_sessions s
                    JOIN users u ON u.id=s.user_id AND u.session_token=s.user_session_token
                    WHERE u.id=$1 AND expires_at>now() AND last_seen_at>now()-interval '1 hour'",
                )
                .bind(user)
                .fetch_one(&mut *conn)
                .await?;
                let events:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('kind',kind,
                    'when',to_char(occurred_at AT TIME ZONE 'UTC','YYYY-MM-DD HH24:MI')) FROM security_events
                    WHERE user_id=$1 AND occurred_at>now()-interval '90 days' ORDER BY id DESC LIMIT 10")
                    .bind(user).fetch_all(&mut *conn).await?;
                context["session_count"] = json!(sessions);
                context["security_events"] = json!(events);
                context["passkeys_enabled"] = json!(state.webauthn.is_some());
                let keys: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',k.id,'label',k.label,'added',k.created_at::date,'used',k.last_used_at::date,
                     'current',s.sign_in_passkey_id=k.id,'can_remove',s.sign_in_passkey_id<>k.id AND s.verified_at>now()-interval '5 minutes')
                    FROM passkeys k JOIN web_sessions s ON k.user_id=s.user_id
                    WHERE k.user_id=$1 AND s.token_hash=$2 ORDER BY k.id")
                    .bind(user).bind(domain::hash(&session.token)).fetch_all(&mut *conn).await?;
                context["passkeys"] = json!(keys);
            }
            context["title"] = json!(match section {
                "sign_up" => "Create an account",
                "password" => "Account security",
                _ if path == "/sign_in/passkey" => "Verify your sign-in",
                _ => "Sign in",
            });
        }
        "" => {
            let currency = if domain::CURRENCIES.contains(&p.s("currency")) {
                p.s("currency")
            } else {
                "USD"
            };
            let report = l.report(
                domain::month_start(domain::today()),
                domain::today(),
                currency,
            );
            context["report"] = report;
            context["currency"] = json!(currency);
            let mut totals = std::collections::BTreeMap::<String, Decimal>::new();
            let mut missing = 0;
            for a in &l.accounts {
                if a.flag("tracked") && !a.flag("net_worth_excluded") {
                    if a["current_balance"].is_null() || a.s("iso_currency_code").is_empty() {
                        missing += 1;
                        continue;
                    }
                    *totals
                        .entry(a.s("iso_currency_code").to_string())
                        .or_default() += domain::signed_balance(a, a.dec("current_balance"));
                }
            }
            for a in &l.assets {
                *totals.entry(a.s("currency").to_string()).or_default() += a.dec("value")
            }
            context["missing_balances"] = json!(missing);
            context["net_worth"]=json!(totals.into_iter().map(|(currency,amount)|json!({"currency":currency,"amount":amount.to_string()})).collect::<Vec<_>>());
            context["recent_transactions"] = json!(
                l.search(&json!({}))?
                    .into_iter()
                    .take(8)
                    .collect::<Vec<_>>()
            );
            let items:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(p)-'access_token'-'sync_request_token'||jsonb_build_object('institution_name',i.name,'queued',EXISTS(SELECT 1 FROM sync_jobs j WHERE j.plaid_item_id=p.id)) FROM plaid_items p JOIN institutions i ON i.id=p.institution_id WHERE p.user_id=$1 ORDER BY i.name").bind(user).fetch_all(&mut *conn).await?;
            context["connections"] = json!(items);
        }
        "transactions" | "transactions.csv" => {
            context["title"] = json!("Transactions");
            context["screen"] = json!("transactions");
            context["rules_link"] = json!(true);
            if path.ends_with("/duplicates") {
                context["screen"] = json!("duplicates");
                context["title"] = json!("Review duplicates");
                context["groups"] = json!(
                    actions::duplicate_groups(&l)
                        .iter()
                        .map(|g| g
                            .iter()
                            .filter_map(|id| l.transaction(*id))
                            .map(|t| l.decorated(t))
                            .collect::<Vec<_>>())
                        .collect::<Vec<_>>()
                );
            } else if path.ends_with("/new") || id.is_some() {
                context["screen"] = json!("transaction");
                let draft = if let Some(id) = id {
                    let t = l
                        .transaction(id)
                        .ok_or_else(|| anyhow::anyhow!("Record not found"))?;
                    if t.id("parent_id") != 0 {
                        return Ok(axum::response::Redirect::to(&format!(
                            "/transactions/{}",
                            t.id("parent_id")
                        ))
                        .into_response());
                    }
                    l.decorated(t)
                } else {
                    json!({"source":"manual","date":domain::today(),"iso_currency_code":"USD","name":"","amount":"","tags":""})
                };
                let root = draft.id("id");
                if root != 0 {
                    context["split_revision"] = json!(l.split_revision(root));
                }
                context["splits"] = json!(
                    l.transactions
                        .iter()
                        .filter(|t| t.id("parent_id") == root && root != 0)
                        .map(|t| l.decorated(t))
                        .collect::<Vec<_>>()
                );
                context["form_action"] = json!(if let Some(id) = id {
                    format!("/transactions/{id}")
                } else {
                    "/transactions".into()
                });
                context["title"] = json!(if id.is_some() {
                    "Transaction details"
                } else {
                    "Add transaction"
                });
                context["draft"] = draft;
                context["draft"]["classification_choice"] =
                    json!(domain::classification_choice(&context["draft"]));
            } else {
                let rows = match l.search(p) {
                    Ok(rows) => rows,
                    Err(_) if error.is_some() => vec![],
                    Err(e) => return Err(e),
                };
                if section == "transactions.csv" || p.s("format") == "csv" {
                    return export(&rows);
                }
                let count = rows.len();
                let per_page = match p.id("per_page") {
                    25 => 25,
                    100 => 100,
                    _ => 50,
                };
                let pages = count.div_ceil(per_page).max(1);
                let page = p.id("page").max(1).min(pages as i64) as usize;
                context["rows"] = json!(
                    rows.into_iter()
                        .skip((page - 1) * per_page)
                        .take(per_page)
                        .collect::<Vec<_>>()
                );
                context["total_count"] = json!(count);
                context["page"] = json!(page);
                context["pages"] = json!(pages);
                context["per_page"] = json!(per_page);
                context["filter_query"] = json!(crate::web::transaction_query(p));
            }
        }
        "categories" => {
            context["screen"] = json!("categories");
            context["title"] = json!("Categories");
            context["form_action"] = json!("/categories");
            if let Some(id) = id {
                context["draft"] = db::owned(&mut conn, "categories", user, id).await?;
                context["form_action"] = json!(format!("/categories/{id}"));
            }
            let q = domain::normalize(p.s("q"));
            context["visible_categories"] = json!(
                context["categories"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|c| (q.is_empty()
                        || domain::normalize(c.s("display_name")).contains(&q))
                        && (p.s("kind").is_empty()
                            || if p.s("kind") == "system" {
                                c.flag("system")
                            } else {
                                c.id("user_id") == user
                            }))
                    .collect::<Vec<_>>()
            );
        }
        "transaction_rules" => {
            context["screen"] = json!("rules");
            context["title"] = json!("Transaction rules");
            context["rules"] = json!(
                l.rules
                    .iter()
                    .filter(|r| {
                        let q = domain::normalize(p.s("q"));
                        (q.is_empty()
                            || domain::normalize(&format!(
                                "{} {} {} {}",
                                r.s("match_text"),
                                r.s("source_account_name"),
                                r.s("tags"),
                                l.category_name(r.id("category_id"))
                            ))
                            .contains(&q))
                            && (p.s("kind").is_empty() || r.s("kind") == p.s("kind"))
                    })
                    .map(|r| {
                        let mut v = r.clone();
                        v["category_name"] = json!(l.category_name(r.id("category_id")));
                        v
                    })
                    .collect::<Vec<_>>()
            );
            context["form_action"] = json!("/transaction_rules");
            context["draft"] = json!({"description_operator":"contains","kind":"regular"});
            if let Some(id) = id {
                context["draft"] = db::owned(&mut conn, "transaction_rules", user, id).await?;
                context["form_action"] = json!(format!("/transaction_rules/{id}"));
            }
        }
        "budgets" => {
            context["screen"] = json!("budgets");
            context["title"] = json!("Monthly budgets");
            let month = if p.s("month").is_empty() {
                domain::month_start(domain::today())
            } else {
                domain::date(&format!("{}-01", p.s("month")))?
            };
            context["month"] = json!(month.format("%Y-%m").to_string());
            context["budgets"] = json!(
                l.budgets
                    .iter()
                    .map(|b| l.budget_summary(b, month))
                    .collect::<Vec<_>>()
            );
            context["draft"] = json!({"currency":"USD","starts_on":month});
            context["form_action"] = json!("/budgets");
            if let Some(id) = id {
                context["draft"] = db::owned(&mut conn, "budgets", user, id).await?;
                context["form_action"] = json!(format!("/budgets/{id}"));
            }
        }
        "my-assets" => {
            context["screen"] = json!("assets");
            context["visible_assets"] = json!(
                l.assets
                    .iter()
                    .filter(|a| (p.s("q").is_empty()
                        || domain::normalize(&format!("{} {}", a.s("name"), a.s("notes")))
                            .contains(&domain::normalize(p.s("q"))))
                        && (p.s("kind").is_empty() || a.s("asset_type") == p.s("kind")))
                    .collect::<Vec<_>>()
            );
            context["title"] = json!("My assets");
            context["form_action"] = json!("/my-assets");
            context["draft"] =
                json!({"currency":"USD","asset_type":"property","valued_on":domain::today()});
            if let Some(id) = id {
                context["draft"] = db::owned(&mut conn, "manual_assets", user, id).await?;
                context["form_action"] = json!(format!("/my-assets/{id}"));
                context["valuations"] = json!(
                    l.valuations
                        .iter()
                        .filter(|v| v.id("manual_asset_id") == id)
                        .collect::<Vec<_>>()
                );
            }
        }
        "recurring" => {
            context["screen"] = json!("recurring");
            context["title"] = json!("Bills and subscriptions");
            context["items"] = json!(l.recurring);
            context["dismissals"] = json!(l.dismissals);
            let suggestions = l.recurring_suggestions(domain::today());
            let pages = suggestions.len().div_ceil(8).max(1);
            let page = p.id("suggestion_page").max(1).min(pages as i64) as usize;
            context["suggestion_count"] = json!(suggestions.len());
            context["suggestion_page"] = json!(page);
            context["suggestion_pages"] = json!(pages);
            context["suggestions"] = json!(
                suggestions
                    .into_iter()
                    .skip((page - 1) * 8)
                    .take(8)
                    .collect::<Vec<_>>()
            );
            let mut upcoming = vec![];
            let mut totals = std::collections::BTreeMap::<(String, String), Decimal>::new();
            for item in &l.recurring {
                if item.id("account_id") != 0
                    && !l
                        .account(item.id("account_id"))
                        .is_some_and(|a| a.flag("tracked"))
                {
                    continue;
                }
                for date in
                    domain::occurrences(item, domain::today(), domain::today() + Duration::days(29))
                {
                    upcoming.push(json!({"date":date,"item":item}));
                    *totals
                        .entry((item.s("direction").into(), item.s("currency").into()))
                        .or_default() += item.dec("amount")
                }
            }
            upcoming.sort_by(|a, b| a.s("date").cmp(b.s("date")));
            context["upcoming"] = json!(upcoming);
            context["recurring_totals"]=json!(totals.into_iter().map(|((direction,currency),amount)|json!({"direction":direction,"currency":currency,"amount":amount.to_string()})).collect::<Vec<_>>());
            context["draft"] = json!({"currency":"USD","direction":"expense","frequency":"monthly","next_on":domain::today(),"status":"active"});
            context["form_action"] = json!("/recurring");
            if let Some(id) = id {
                let draft = db::owned(&mut conn, "recurring_items", user, id).await?;
                let mut history = l
                    .transactions
                    .iter()
                    .filter(|t| {
                        !draft.s("merchant_key").is_empty()
                            && t.day("date") <= domain::today()
                            && domain::merchant_key(t).as_deref() == Some(draft.s("merchant_key"))
                            && t.s("iso_currency_code") == draft.s("currency")
                            && t.id("account_id") == draft.id("account_id")
                            && (t.id("account_id") != 0
                                || t.s("source_account_name") == draft.s("source_account_name"))
                            && l.reportable(t)
                    })
                    .collect::<Vec<_>>();
                history.sort_unstable_by_key(|t| std::cmp::Reverse((t.day("date"), t.id("id"))));
                context["linked_history"] = json!(
                    history
                        .into_iter()
                        .take(6)
                        .map(|t| l.decorated(t))
                        .collect::<Vec<_>>()
                );
                context["draft"] = draft;
                context["form_action"] = json!(format!("/recurring/{id}"));
            } else if p.id("transaction_id") != 0 {
                let t = l
                    .transaction(p.id("transaction_id"))
                    .ok_or_else(|| anyhow::anyhow!("Transaction is unavailable"))?;
                let frequency = if ["weekly", "biweekly", "monthly", "quarterly", "yearly"]
                    .contains(&p.s("frequency"))
                {
                    p.s("frequency")
                } else {
                    "monthly"
                };
                let mut draft = json!({"name":if t.s("merchant_name").is_empty(){t.s("name")}else{t.s("merchant_name")},"amount":t.dec("amount").abs().to_string(),"currency":t.s("iso_currency_code"),"direction":if t.dec("amount")<Decimal::ZERO{"income"}else{"expense"},"frequency":frequency,"next_on":t.s("date"),"month_end":t.day("date")==domain::month_end(t.day("date")),"status":"active","account_id":t["account_id"],"source_account_name":t["source_account_name"],"merchant_key":domain::merchant_key(t)});
                let from = domain::today().max(t.day("date") + Duration::days(1));
                let dates = domain::occurrences(&draft, from, from + Duration::days(400));
                if let Some(next) = dates.first() {
                    draft["next_on"] = json!(next)
                }
                context["draft"] = draft;
                context["transaction_id"] = json!(p.id("transaction_id"));
            }
            let draft = &context["draft"];
            if !draft.s("merchant_key").is_empty() {
                let account = l
                    .account(draft.id("account_id"))
                    .map(|a| a.s("name"))
                    .unwrap_or(draft.s("source_account_name"));
                context["linked_source"] = json!({"account":account,"direction":draft.s("direction"),"currency":draft.s("currency")});
            }
        }
        "trends" => {
            context["screen"] = json!("trends");
            context["title"] = json!("Trends");
            let currency = if domain::CURRENCIES.contains(&p.s("currency")) {
                p.s("currency")
            } else {
                "USD"
            };
            let from = if !p.s("month").is_empty() {
                domain::date(&format!("{}-01", p.s("month")))?
            } else if !p.s("from").is_empty() {
                domain::date(p.s("from"))?
            } else {
                domain::month_start(domain::today())
                    .checked_sub_months(Months::new(if p.s("spending_view") == "cost_type" {
                        0
                    } else {
                        5
                    }))
                    .unwrap()
            };
            let to = if !p.s("month").is_empty() {
                domain::month_end(from).min(domain::today())
            } else if !p.s("to").is_empty() {
                domain::date(p.s("to"))?
            } else {
                domain::today()
            };
            if from > to || (to - from).num_days() > 7305 {
                bail!("Choose a date range of up to twenty years")
            };
            let mut filters = p.clone();
            filters["from"] = json!(from);
            filters["to"] = json!(to);
            filters["currency"] = json!(currency);
            filters.as_object_mut().unwrap().remove("flag");
            let filtered = l
                .search(&filters)?
                .iter()
                .map(|t| t.id("id"))
                .collect::<std::collections::HashSet<_>>();
            let mut report_ledger = l.clone();
            report_ledger
                .transactions
                .retain(|t| t.flag("is_split") || filtered.contains(&t.id("id")));
            context["report"] = report_ledger.report(from, to, currency);
            let mut history = l.net_worth_history(currency, from, to, true);
            if history
                .first()
                .is_some_and(|point| point.day("date") < from)
            {
                context["last_observation"] = history.pop().unwrap();
            }
            context["history"] = Value::Array(history);
            context["currency"] = json!(currency);
            context["from"] = json!(from);
            context["to"] = json!(to);
        }
        "imports" => {
            context["screen"] = json!("imports");
            context["title"] = json!("Import data");
            if let Some(id) = id {
                let mut batch = db::owned(&mut conn, "import_batches", user, id).await?;
                imports::open_preview(&mut batch, &state.encryption_key)?;
                if batch["imported_at"].is_null() {
                    let mut preview = if batch["settings"].s("format") == "tiller" {
                        imports::tiller_preview(&mut conn, &batch, &l).await?
                    } else {
                        imports::csv_preview(&batch, &l)?
                    };
                    paginate_preview(
                        &mut preview,
                        &mut context,
                        p,
                        batch["settings"].s("format") == "tiller",
                    );
                    context["preview"] = preview;
                }
                context["batch"] = actions::select(
                    &batch,
                    &["id", "imported_at", "settings", "preview_expires_at"],
                );
                context["title"] = json!(if batch["imported_at"].is_null() {
                    "Review import"
                } else {
                    "Import receipt"
                });
            } else {
                context["profiles"] = json!(db::rows(&mut conn, "import_profiles", user).await?);
                let recent: Vec<Value> = sqlx::query_scalar(
                    "SELECT jsonb_build_object('id', id, 'imported_at', imported_at, 'settings', settings)
                     FROM import_batches WHERE user_id = $1 AND imported_at IS NOT NULL
                     ORDER BY imported_at DESC, id DESC LIMIT 10"
                ).bind(user).fetch_all(&mut *conn).await?;
                context["recent_imports"] = Value::Array(recent);
                let pending: Vec<Value>=sqlx::query_scalar(
                   "SELECT jsonb_build_object('id',id,'name',settings->>'source_filename','expires',preview_expires_at)
                    FROM import_batches WHERE user_id=$1 AND imported_at IS NULL AND preview_expires_at>now()
                    ORDER BY preview_expires_at DESC, id DESC LIMIT 10")
                    .bind(user).fetch_all(&mut *conn).await?;
                context["pending_imports"] = json!(pending);
            }
        }
        "bank_connections" => {
            context["screen"] = json!("bank");
            context["title"] = json!("Connect a bank");
            context["plaid_configured"] = json!(
                std::env::var("PLAID_CLIENT_ID").is_ok() && std::env::var("PLAID_SECRET").is_ok()
            );
        }
        _ => {
            return Ok((
                StatusCode::NOT_FOUND,
                Html("<h1>Page not found · Worth</h1><a href='/'>Overview</a>"),
            )
                .into_response());
        }
    }
    context["error"] = json!(error);
    if error.is_some() && p.flag("_recover_form") {
        let form_key = match section {
            "transactions" => "transaction",
            "categories" => "category",
            "transaction_rules" => "transaction_rule",
            "budgets" => "budget",
            "my-assets" => "manual_asset",
            "recurring" => "recurring_item",
            _ => "",
        };
        let submitted = actions::fields(p, form_key);
        if let Some(map) = submitted.as_object() {
            for (key, value) in map {
                if [
                    "authenticity_token",
                    "password",
                    "password_confirmation",
                    "current_password",
                    "_recover_form",
                ]
                .contains(&key.as_str())
                {
                    continue;
                }
                let restored = if [
                    "hidden",
                    "duplicate",
                    "transfer",
                    "card_payment",
                    "month_end",
                    "rollover",
                    "category_locked",
                ]
                .contains(&key.as_str())
                {
                    json!(submitted.flag(key))
                } else {
                    value.clone()
                };
                context["draft"][key] = restored;
            }
        }
        if let Some(rows) = p["splits"].as_object()
            && (p.s("split_revision").is_empty()
                || p["split_revision"] == context["split_revision"])
        {
            context["splits"] = json!(rows.values().collect::<Vec<_>>());
        }
    }
    drop(conn);
    let html = state
        .templates
        .get_template("app.html")?
        .render(template_value(&context))
        .map_err(|e| {
            use std::error::Error;
            let mut text = e.to_string();
            let mut source = e.source();
            while let Some(cause) = source {
                text.push_str(&format!(": {cause}"));
                source = cause.source();
            }
            anyhow::anyhow!(text)
        })?;
    Ok(Html(html).into_response())
}
fn export(rows: &[Value]) -> Result<Response> {
    let mut writer = csv::Writer::from_writer(vec![]);
    let keys = [
        "date",
        "name",
        "amount",
        "iso_currency_code",
        "category_name",
        "account_name",
        "notes",
        "tags",
        "hidden",
        "duplicate",
        "transfer",
        "card_payment",
        "pending",
        "split_needs_review",
        "parent_id",
        "classification_origin",
        "classification_reason",
        "suggested_classification",
        "category_origin",
        "category_reason",
        "category_suggestion_reason",
        "expense_label",
    ];
    writer.write_record([
        "Date",
        "Description",
        "Amount",
        "Currency",
        "Category",
        "Account",
        "Notes",
        "Tags",
        "Hidden",
        "Duplicate",
        "Transfer",
        "CardPayment",
        "Pending",
        "SplitNeedsReview",
        "ParentID",
        "ClassificationOrigin",
        "ClassificationReason",
        "SuggestedClassification",
        "CategoryOrigin",
        "CategoryReason",
        "SuggestedCategory",
        "ExpenseType",
    ])?;
    for row in rows {
        writer.write_record(keys.iter().map(|k| {
            let v = &row[*k];
            let s = if v.is_null() {
                String::new()
            } else if let Some(s) = v.as_str() {
                s.to_string()
            } else {
                v.to_string()
            };
            if *k != "amount"
                && (s.starts_with(['\t', '\r', '\n'])
                    || s.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                        .starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠']))
            {
                format!("'{s}")
            } else {
                s
            }
        }))?
    }
    let bytes = writer.into_inner()?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"worth-transactions.csv\"",
            ),
        ],
        bytes,
    )
        .into_response())
}

// Preserve decimal strings while translating arbitrary-precision JSON numbers.
// Passing serde_json::Value directly to a non-JSON serializer encodes numbers
// as a private map rather than a numeric value.
fn template_value(value: &Value) -> minijinja::Value {
    match value {
        Value::Null => minijinja::Value::from(()),
        Value::Bool(v) => minijinja::Value::from(*v),
        Value::String(v) => minijinja::Value::from(v.clone()),
        Value::Number(v) => {
            if let Some(n) = v.as_i64() {
                minijinja::Value::from(n)
            } else {
                minijinja::Value::from(v.to_string())
            }
        }
        Value::Array(v) => v.iter().map(template_value).collect(),
        Value::Object(v) => v
            .iter()
            .map(|(k, v)| (k.clone(), template_value(v)))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shell_uses_the_current_frontend_assets() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/unused").unwrap();
        let state = AppState::new(pool, [0; 32], false).unwrap();
        let html = state
            .templates
            .get_template("app.html")
            .unwrap()
            .render(template_value(
                &json!({"screen":"auth","auth_kind":"sign_in","params":{},"draft":{}}),
            ))
            .unwrap();
        for name in ["app.js", "passkeys.js", "worth.css"] {
            let contents =
                std::fs::read_to_string(state.asset_root.join("static").join(name)).unwrap();
            let version = domain::hash(&contents);
            assert!(html.contains(&format!(
                r#"/assets/{name}?v={}" data-turbo-track="reload""#,
                &version[..16]
            )));
        }
    }

    #[tokio::test]
    async fn new_csv_previews_category_choices_before_any_mapping_is_saved() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/unused").unwrap();
        let state = AppState::new(pool, [0; 32], false).unwrap();
        let batch = json!({"id":1,"settings":{"currency":"USD"},
            "csv_text":include_str!("../tests/fixtures/mint.csv")});
        let preview = imports::csv_preview(&batch, &Ledger::default()).unwrap();
        let mut context = json!({"screen":"imports","params":{},"batch":batch,
            "categories":[{"id":7,"display_name":"Food"}],
            "currencies":["USD"],"preview":preview,"preview_page":1,"preview_pages":1});
        let template = state.templates.get_template("app.html").unwrap();
        let html = template.render(template_value(&context)).unwrap();
        assert!(html.contains(r#"name="categories[Groceries]""#));
        assert!(html.contains("Leave uncategorized"));
        context["batch"]["settings"]["categories"] = json!({"Groceries":"7"});
        let mapped = template.render(template_value(&context)).unwrap();
        assert!(mapped.contains(r#"<option value="7" selected>Food</option>"#));
    }

    #[tokio::test]
    async fn csv_export_includes_all_matching_rows_and_keeps_signed_amounts() {
        let rows = (0..115)
            .map(|i| {
                json!({
                    "name":format!("=Test, {i}"),"account_name":" \t+Example","tags":"\u{feff} @Example", "amount":"-2.1234", "notes":"line one\nline two"
                })
            })
            .collect::<Vec<_>>();
        for n in [0, rows.len()] {
            let response = export(&rows[..n]).unwrap();
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/csv; charset=utf-8"
            );
            assert!(
                response.headers()[header::CONTENT_DISPOSITION]
                    .to_str()
                    .unwrap()
                    .starts_with("attachment;")
            );
            let bytes = axum::body::to_bytes(response.into_body(), 100_000)
                .await
                .unwrap();
            let mut csv = csv::Reader::from_reader(bytes.as_ref());
            assert_eq!(&csv.headers().unwrap()[1], "Description");
            let records = csv.records().collect::<Result<Vec<_>, _>>().unwrap();
            assert_eq!(records.len(), n);
            for (i, record) in records.iter().enumerate() {
                assert_eq!(&record[1], format!("'=Test, {i}"));
                assert_eq!(&record[2], "-2.1234");
                assert_eq!(&record[5], "' \t+Example");
                assert_eq!(&record[7], "'\u{feff} @Example");
                assert_eq!(&record[6], "line one\nline two");
            }
        }
    }

    #[test]
    fn preview_pages_keep_counts_filters_and_end_rows() {
        let rows = (1..=103)
            .map(|i| json!({"row":i, "duplicate":i%2==1}))
            .collect::<Vec<_>>();
        let mut preview = json!({"rows":rows, "balances":rows,"summary":{"daily_balances":103}});
        let mut context = json!({});
        paginate_preview(
            &mut preview,
            &mut context,
            &json!({"review":"duplicates","page":"2","balance_page":"999"}),
            true,
        );
        assert_eq!(preview["rows"].as_array().unwrap().len(), 2);
        assert_eq!(preview["rows"][0]["row"], 101);
        assert_eq!(preview["balances"].as_array().unwrap().len(), 3);
        assert_eq!(preview["balances"][2]["row"], 103);
        assert_eq!(preview["summary"]["daily_balances"], 103);
        assert_eq!(context["balance_count"], 103);
        assert_eq!(context["balance_page"], 2);

        let mut csv = json!({"rows":rows});
        paginate_preview(&mut csv, &mut context, &json!({"page":"-1"}), false);
        assert_eq!(csv["rows"].as_array().unwrap().len(), 103);
        assert_eq!(context["preview_pages"], 1);
    }
}
