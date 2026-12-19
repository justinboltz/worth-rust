use anyhow::Result;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt;
use worth::{
    db,
    domain::{self, Ledger, Record},
    imports, plaid,
    web::{self, AppState},
};
struct Browser {
    app: Router,
    cookie: String,
    csrf: String,
}
impl Browser {
    async fn request(
        &mut self,
        method: &str,
        path: &str,
        body: String,
        content_type: &str,
    ) -> (StatusCode, String, String) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost:3001")
            .header("content-type", content_type);
        if !self.cookie.is_empty() {
            request = request.header("cookie", &self.cookie)
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status();
        if let Some(cookie) = response.headers().get("set-cookie") {
            self.cookie = cookie
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_string()
        }
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).to_string();
        if let Some(capture) = regex::Regex::new(r#"name="csrf-token" content="([^"]+)""#)
            .unwrap()
            .captures(&text)
        {
            self.csrf = capture[1].to_string()
        }
        (status, text, location)
    }
    async fn get(&mut self, path: &str) -> String {
        let (status, body, _) = self
            .request(
                "GET",
                path,
                String::new(),
                "application/x-www-form-urlencoded",
            )
            .await;
        assert_eq!(status, StatusCode::OK, "GET {path}: {body}");
        body
    }
    async fn post(&mut self, path: &str, values: &[(&str, &str)]) -> (StatusCode, String, String) {
        let mut pairs = values.to_vec();
        pairs.push(("authenticity_token", &self.csrf));
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        self.request("POST", path, body, "application/x-www-form-urlencoded")
            .await
    }
    async fn save(&mut self, path: &str, values: &[(&str, &str)]) -> String {
        let (status, body, location) = self.post(path, values).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "POST {path}: {body}");
        location
    }
    async fn signup(&mut self, email: &str) {
        self.get("/sign_up").await;
        self.save(
            "/sign_up",
            &[
                ("email", email),
                ("password", "correct-horse-battery"),
                ("password_confirmation", "correct-horse-battery"),
            ],
        )
        .await;
        self.get("/").await;
    }
}
#[tokio::test]
async fn complete_workflows_and_user_isolation() -> Result<()> {
    let admin_url = std::env::var("WORTH_TEST_ADMIN_URL")
        .unwrap_or_else(|_| "postgresql://localhost/postgres".into());
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&admin_url)
        .await?;
    let name = format!("worth_rust_test_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await?;
    let mut url: url::Url = admin_url.parse()?;
    url.set_path(&name);
    let pool = PgPool::connect(url.as_str()).await?;
    db::initialize(&pool).await?;
    db::check_schema(&pool).await?;
    let state = AppState::new(pool.clone(), [42; 32], false)?;
    let app = web::router(state.clone());
    let mut a = Browser {
        app: app.clone(),
        cookie: String::new(),
        csrf: String::new(),
    };
    a.signup("first@example.test").await;
    let mut b = Browser {
        app: app.clone(),
        cookie: String::new(),
        csrf: String::new(),
    };
    b.signup("second@example.test").await;
    let user: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email='first@example.test'")
        .fetch_one(&pool)
        .await?;
    let second: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email='second@example.test'")
        .fetch_one(&pool)
        .await?;
    for invalid in [
        "/transactions/new/split",
        "/categories/new/expense_type",
        "/budgets",
        "/transaction_rules",
        "/recurring",
    ] {
        let (status, _, _) = b.post(invalid, &[("_method", "delete")]).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{invalid}");
    }
    let old_cookie = a.cookie.clone();
    let (status, _, _) = a
        .request(
            "POST",
            "/transactions",
            "name=Forbidden&amount=5&date=2026-11-01".into(),
            "application/x-www-form-urlencoded",
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    a.save("/categories", &[("name", "Living")]).await;
    let category: i64 =
        sqlx::query_scalar("SELECT id FROM categories WHERE user_id=$1 AND name='Living'")
            .bind(user)
            .fetch_one(&pool)
            .await?;
    let choice_path = format!("/categories/{category}/expense_type");
    a.save(&choice_path, &[("expense_type", "fixed")]).await;
    let categories = a.get("/categories").await;
    let choice = categories
        .split_once("Expense type for Living")
        .unwrap()
        .1
        .split_once("</select>")
        .unwrap()
        .0;
    assert!(choice.contains(r#"<option value="fixed" selected>"#));
    assert_eq!(
        b.post(&choice_path, &[("expense_type", "variable")])
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    a.save(&choice_path, &[("expense_type", "automatic")]).await;
    let categories = a.get("/categories").await;
    let choice = categories
        .split_once("Expense type for Living")
        .unwrap()
        .1
        .split_once("</select>")
        .unwrap()
        .0;
    assert!(!choice.contains("selected"));
    let (status, rejected_create, _) = b
        .post(
            "/transactions",
            &[
                ("name", "Cross user"),
                ("date", "2026-11-01"),
                ("amount", "5"),
                ("category_id", &category.to_string()),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(rejected_create.contains("value=\"Cross user\""));
    assert!(rejected_create.contains("role=\"alert\""));
    let location = a
        .save(
            "/transactions",
            &[
                ("name", "Market"),
                ("date", "2026-11-01"),
                ("amount", "100.25"),
                ("category_id", &category.to_string()),
                ("notes", "<script>alert(1)</script>"),
                ("tags", "food, groceries"),
            ],
        )
        .await;
    let transaction: i64 = location
        .split('?')
        .next()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .parse()?;
    let selected = transaction.to_string();
    let (status, review, _) = a
        .post(
            "/transactions/bulk_update",
            &[("ids[]", &selected), ("duplicate_review", "1")],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(review.contains("<h1>Review duplicates</h1>"));
    let (status, bulk_error, _) = a
        .post("/transactions/bulk_update", &[("ids[]", &selected)])
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!bulk_error.contains("authenticity_token="));
    assert!(bulk_error.contains(r#"aria-label="Select Market" checked"#));
    let (status, conflict, _) = a
        .post(
            "/transactions/bulk_update?q=Market&source=manual&page=1",
            &[
                ("ids[]", &selected),
                ("bulk[transfer]", "1"),
                ("bulk[card_payment]", "1"),
                ("bulk[hidden]", "0"),
                ("bulk[expense_type]", "fixed"),
                ("bulk[tags]", "Trial group"),
                ("bulk[category_id]", "uncategorized"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(conflict.contains(r#"bulk_update?q=Market&amp;source=manual&amp;page=1"#));
    assert!(conflict.contains(r#"class="bulk-editor" open"#));
    assert!(conflict.contains(r#"aria-label="Select Market" checked"#));
    assert!(conflict.contains(r#"value="Trial group""#));
    assert!(conflict.contains(r#"value="uncategorized" selected"#));
    assert!(conflict.contains("<option selected>fixed</option>"));
    assert_eq!(conflict.matches(r#"value="1" selected>Yes"#).count(), 2);
    assert!(conflict.contains(r#"value="0" selected>No"#));
    assert!(!conflict.contains("authenticity_token="));
    assert!(!conflict.contains("Trial+group"));
    let location = a
        .save(
            "/transactions/bulk_update?q=Market&source=manual&page=2",
            &[("ids[]", &selected), ("bulk[hidden]", "0")],
        )
        .await;
    assert!(location.starts_with("/transactions?q=Market&source=manual&page=2&notice="));
    let single = a.get("/transactions?q=Market&source=manual&tag=food&min_amount=100&max_amount=125&reportable=1").await;
    assert!(single.contains("<h2>1 transaction</h2>"));
    assert!(single.contains(r#"/transactions.csv?q=Market&amp;source=manual&amp;tag=food&amp;min_amount=100&amp;max_amount=125&amp;reportable=1"#));
    let html = a.get(&format!("/transactions/{transaction}")).await;
    assert!(html.contains("&lt;script&gt;alert(1)&lt;"), "{}", html);
    assert!(!html.contains("<script>alert(1)</script>"));
    let (status, _, _) = b
        .request(
            "GET",
            &format!("/transactions/{transaction}"),
            String::new(),
            "",
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, invalid_split, _) = a
        .post(
            &format!("/transactions/{transaction}/split"),
            &[
                ("splits[0][name]", "Food"),
                ("splits[0][amount]", "50"),
                ("splits[1][name]", "Household"),
                ("splits[1][amount]", "50.2499"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(invalid_split.contains("role=\"alert\""));
    assert!(invalid_split.contains("value=\"Food\""));
    assert!(invalid_split.contains("value=\"Household\""));
    assert!(invalid_split.contains("value=\"50\""));
    a.save(
        &format!("/transactions/{transaction}/split"),
        &[
            ("splits[0][name]", "Food"),
            ("splits[0][amount]", "60.2501"),
            ("splits[0][category_id]", &category.to_string()),
            ("splits[1][name]", "Household"),
            ("splits[1][amount]", "39.9999"),
        ],
    )
    .await;
    let mut conn = pool.acquire().await?;
    let l = Ledger::load(&mut conn, user).await?;
    let children = l
        .transactions
        .iter()
        .filter(|row| row.id("parent_id") == transaction)
        .map(|row| row.dec("amount"))
        .collect::<Vec<_>>();
    assert_eq!(
        children,
        [domain::amount("60.2501")?, domain::amount("39.9999")?]
    );
    let statement = a.get("/transactions").await;
    assert!(statement.contains("$60.2501") && statement.contains("$39.9999"));
    assert_eq!(
        l.report(
            domain::date("2026-11-01")?,
            domain::date("2026-11-30")?,
            "USD"
        )
        .dec("spending"),
        domain::amount("100.25")?
    );
    drop(conn);
    let split_path = format!("/transactions/{transaction}/split");
    let before = l.split_revision(transaction);
    let ids = l
        .transactions
        .iter()
        .filter(|row| row.id("parent_id") == transaction)
        .map(|row| row.id("id").to_string())
        .collect::<Vec<_>>();
    a.save(
        "/transactions/bulk_update",
        &[
            ("ids[]", &ids[1]),
            ("bulk[hidden]", "1"),
            ("bulk[expense_type]", "fixed"),
            ("bulk[tags]", "stored"),
        ],
    )
    .await;
    let mut conn = pool.acquire().await?;
    let current = Ledger::load(&mut conn, user)
        .await?
        .split_revision(transaction);
    drop(conn);
    let form = a.get(&format!("/transactions/{transaction}")).await;
    assert!(form.contains(&format!(r#"name="split_revision" value="{current}""#)));
    assert!(form.contains(&format!(r#"name="splits[1][id]" value="{}""#, ids[1])));
    let category_id = category.to_string();
    let mut edits = [
        ("split_revision", before.as_str()),
        ("splits[0][id]", ids[0].as_str()),
        ("splits[0][name]", "Food edited"),
        ("splits[0][category_id]", category_id.as_str()),
        ("splits[0][amount]", "60.2501"),
        ("splits[1][id]", ids[1].as_str()),
        ("splits[1][name]", "Household"),
        ("splits[1][amount]", "39.9999"),
    ];
    let (status, stale, _) = a.post(&split_path, &edits).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(stale.contains("This transaction changed"));
    edits[0].1 = &current;
    edits[5].1 = &ids[0];
    assert_eq!(
        a.post(&split_path, &edits).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    edits[5].1 = &ids[1];
    a.save(&split_path, &edits).await;
    let mut conn = pool.acquire().await?;
    let edited = Ledger::load(&mut conn, user).await?;
    drop(conn);
    let retained = edited.transaction(ids[1].parse()?).unwrap();
    assert!(retained.flag("hidden"));
    assert_eq!(retained.s("tags"), "stored");
    assert_eq!(retained.s("expense_type"), "fixed");
    assert_eq!(
        edited.transaction(ids[0].parse()?).unwrap().s("name"),
        "Food edited"
    );
    assert_eq!(
        edited
            .report(
                domain::date("2026-11-01")?,
                domain::date("2026-11-30")?,
                "USD"
            )
            .dec("spending"),
        domain::amount("60.2501")?
    );
    a.save(
        "/transactions/bulk_update",
        &[("ids[]", &ids[1]), ("bulk[hidden]", "0")],
    )
    .await;
    a.save(
        &format!("/transactions/{transaction}"),
        &[("hidden", "1"), ("amount", "999")],
    )
    .await;
    let mut conn = pool.acquire().await?;
    let l = Ledger::load(&mut conn, user).await?;
    assert_eq!(
        l.transaction(transaction).unwrap().dec("amount"),
        domain::amount("100.25")?
    );
    assert_eq!(
        l.report(
            domain::date("2026-11-01")?,
            domain::date("2026-11-30")?,
            "USD"
        )
        .dec("spending"),
        Decimal::ZERO
    );
    drop(conn);
    a.save(&format!("/transactions/{transaction}"), &[("hidden", "0")])
        .await;
    let budget_page = "/budgets?month=2026-11";
    assert!(
        a.get(budget_page)
            .await
            .contains(r#"budgets?month=2026-11" method="post""#)
    );
    let location = a
        .save(
            budget_page,
            &[
                ("category_id", &category.to_string()),
                ("amount", "200"),
                ("currency", "USD"),
                ("starts_on", "2026-11-01"),
                ("rollover", "1"),
            ],
        )
        .await;
    assert!(location.starts_with("/budgets?month=2026-11&notice="));
    let page = a.get(&location).await;
    assert!(page.contains(r#"?month=2026-11" method="post" class="inline-form""#));
    let (status, _, _) = a
        .post(
            "/budgets",
            &[
                ("category_id", &category.to_string()),
                ("amount", "200"),
                ("currency", "USD"),
                ("starts_on", "2026-11-01"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    a.save(
        "/my-assets",
        &[
            ("name", "Home"),
            ("asset_type", "property"),
            ("value", "250000.25"),
            ("currency", "USD"),
            ("valued_on", "2026-11-01"),
        ],
    )
    .await;
    let asset: i64 = sqlx::query_scalar("SELECT id FROM manual_assets WHERE user_id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await?;
    let (status, _, _) = b
        .post(
            &format!("/my-assets/{asset}"),
            &[("value", "100"), ("valued_on", "2026-11-02")],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    a.save(
        &format!("/my-assets/{asset}"),
        &[("value", "260000"), ("valued_on", "2026-11-02")],
    )
    .await;
    let quiet_month = a
        .get("/trends?from=2026-12-01&to=2026-12-31&spending_view=cost_type")
        .await;
    assert!(quiet_month.contains("Last known net worth was $260,000.00 on 2026-11-02"));
    assert!(quiet_month.contains("All accounts") && quiet_month.contains("Uncategorized"));
    let early = a.get("/trends?from=2026-08-01&to=2026-08-31").await;
    assert!(!early.contains("Last known net worth"));
    assert!(
        a.get("/budgets?month=2026-10")
            .await
            .contains("Starts 2026-11-01")
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM asset_valuations WHERE manual_asset_id=$1"
        )
        .bind(asset)
        .fetch_one(&pool)
        .await?,
        2
    );
    a.save(
        "/recurring",
        &[
            ("name", "Internet"),
            ("amount", "50"),
            ("currency", "USD"),
            ("direction", "expense"),
            ("frequency", "monthly"),
            ("next_on", "2026-11-30"),
            ("month_end", "1"),
        ],
    )
    .await;
    let recurring: i64 = sqlx::query_scalar("SELECT id FROM recurring_items WHERE user_id=$1")
        .bind(user)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        b.post(&format!("/recurring/{recurring}"), &[("_method", "DELETE")])
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    a.save(&format!("/recurring/{recurring}"), &[("status", "paused")])
        .await;
    a.save(
        "/transaction_rules",
        &[
            ("match_text", "Coffee"),
            ("description_operator", "contains"),
            ("category_id", &category.to_string()),
            ("kind", "regular"),
            ("tags", "coffee"),
        ],
    )
    .await;
    a.save(
        "/transactions",
        &[
            ("name", "Coffee shop"),
            ("amount", "5.25"),
            ("date", "2026-11-02"),
        ],
    )
    .await;
    let coffee: Value = sqlx::query_scalar(
        "SELECT to_jsonb(t) FROM transactions t WHERE user_id=$1 AND name='Coffee shop'",
    )
    .bind(user)
    .fetch_one(&pool)
    .await?;
    assert_eq!(coffee.id("category_id"), category);
    assert_eq!(coffee.s("tags"), "coffee");
    let coffee_id = coffee.id("id").to_string();
    let linked = a
        .get(&format!(
            "/recurring/new?transaction_id={coffee_id}&frequency=monthly"
        ))
        .await;
    assert!(linked.contains("From linked transactions") && !linked.contains(r#"name="direction""#));
    a.save(
        "/recurring",
        &[
            ("transaction_id", &coffee_id),
            ("name", "Weekly coffee"),
            ("amount", "5.25"),
            ("next_on", "2026-12-01"),
            ("frequency", "weekly"),
        ],
    )
    .await;
    let linked_id: i64 = sqlx::query_scalar(
        "SELECT id FROM recurring_items WHERE user_id=$1 AND name='Weekly coffee'",
    )
    .bind(user)
    .fetch_one(&pool)
    .await?;
    let linked = a.get(&format!("/recurring/{linked_id}/edit")).await;
    assert!(linked.contains("From linked transactions") && !linked.contains(r#"name="currency""#));
    let (status, error, _) = a
        .post(
            &format!("/recurring/{linked_id}"),
            &[("currency", "EUR"), ("direction", "income")],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(error.contains("come from the linked transactions"));
    a.save(&format!("/recurring/{linked_id}"), &[("status", "paused")])
        .await;
    // CSV previews are committed atomically, with reimports skipped.
    let mut conn = pool.acquire().await?;
    let batch = db::save(
        &mut conn,
        "import_batches",
        user,
        None,
        json!({"csv_text":include_str!("fixtures/mint.csv"),"settings":{"currency":"USD"}}),
    )
    .await?;
    let expired = db::save(
        &mut conn,
        "import_batches",
        user,
        None,
        json!({"csv_text":"synthetic","settings":{},"preview_expires_at":"2020-01-01T00:00:00Z"}),
    )
    .await?;
    assert!(
        db::owned(&mut conn, "import_batches", user, expired.id("id"))
            .await
            .is_err()
    );
    db::cleanup_expired(&pool).await?;
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT FROM import_batches WHERE id=$1)")
            .bind(expired.id("id"))
            .fetch_one(&pool)
            .await?
    );
    drop(conn);
    let import_path = format!("/imports/{}", batch.id("id"));
    let (status, other, _) = b.request("GET", &import_path, String::new(), "").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!other.contains("weekly") && !other.contains("Payroll"));
    assert_eq!(
        b.post(&import_path, &[("commit_import", "1")]).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let export = b.get("/transactions.csv").await;
    assert!(!export.contains("Coffee shop"));
    for name in ["Mint draft", "", "Mint"] {
        a.save(&import_path, &[("preview", "1"), ("profile_name", name)])
            .await;
        let form = a.get(&import_path).await;
        assert!(form.contains(&format!(
            r#"name="profile_name" type="text" value="{name}""#
        )));
    }
    a.save(
        &format!("/imports/{}", batch.id("id")),
        &[
            ("currency", "USD"),
            ("commit_import", "1"),
            ("profile_name", "Mint"),
        ],
    )
    .await;
    let mut conn = pool.acquire().await?;
    let l = Ledger::load(&mut conn, user).await?;
    let profiles = db::rows(&mut conn, "import_profiles", user).await?;
    let mint = profiles
        .iter()
        .find(|profile| profile.s("name") == "Mint")
        .unwrap();
    assert!(mint["settings"].get("profile_name").is_none());
    let preview = imports::csv_preview(
        &json!({"csv_text":include_str!("fixtures/mint.csv"),"settings":{"currency":"USD"}}),
        &l,
    )?;
    assert!(
        preview["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.flag("existing"))
    );
    let replay = db::save(
        &mut conn,
        "import_batches",
        user,
        None,
        json!({"csv_text":include_str!("fixtures/mint.csv"),"settings":{"currency":"USD"}}),
    )
    .await?;
    drop(conn);
    a.save(
        &format!("/imports/{}", replay.id("id")),
        &[
            ("commit_import", "1"),
            ("include_duplicates[]", "2"),
            ("include_duplicates[]", "3"),
        ],
    )
    .await;
    let receipt = db::owned(
        &mut *pool.acquire().await?,
        "import_batches",
        user,
        replay.id("id"),
    )
    .await?;
    assert_eq!(receipt["settings"]["result"]["transactions"], json!(0));
    // Workbook import preserves source categories, latest daily observations and account overrides.
    let workbook = imports::read_tiller(include_bytes!("fixtures/tiller.xlsx").to_vec())?;
    let mut conn = pool.acquire().await?;
    let batch=db::save(&mut conn,"import_batches",user,None,json!({"csv_text":workbook.to_string(),"settings":{"format":"tiller","currency":"USD","include_duplicates":"1"}})).await?;
    drop(conn);
    a.get(&format!("/imports/{}", batch.id("id"))).await;
    a.save(
        &format!("/imports/{}", batch.id("id")),
        &[
            ("currency", "USD"),
            ("include_duplicates", "1"),
            ("commit_import", "1"),
        ],
    )
    .await;
    let receipt = a.get(&format!("/imports/{}", batch.id("id"))).await;
    assert!(receipt.contains("<h1>Import receipt</h1>") && !receipt.contains("previews expire"));
    let review = a.get("/transactions/duplicates").await;
    assert!(review.contains(r#"href="/transactions?flag=duplicate""#));
    let mut conn = pool.acquire().await?;
    let l = Ledger::load(&mut conn, user).await?;
    let checking = l
        .accounts
        .iter()
        .find(|r| r.s("import_source_key") == "tiller:checking")
        .unwrap();
    assert_eq!(checking.dec("current_balance"), Decimal::from(150));
    let snapshot = l
        .snapshots
        .iter()
        .find(|s| s.id("account_id") == checking.id("id") && s.s("as_of_date") == "2026-01-02")
        .unwrap();
    assert_eq!(snapshot.dec("current_balance"), Decimal::from(110));
    let debt = l
        .accounts
        .iter()
        .find(|r| r.s("import_source_key") == "tiller:debt")
        .unwrap();
    assert!(debt.flag("net_worth_excluded"));
    assert_eq!(debt.s("account_type"), "loan");
    let imported = l
        .transactions
        .iter()
        .find(|t| {
            t.s("source") == "import"
                && t.s("classification_origin") == "import"
                && t.flag("transfer")
        })
        .unwrap();
    let path = format!("/transactions/{}", imported.id("id"));
    a.save(
        &path,
        &[
            ("notes", "Keep original source"),
            ("classification_choice", "transfer"),
        ],
    )
    .await;
    let edited = db::owned(&mut conn, "transactions", user, imported.id("id")).await?;
    assert_eq!(edited.s("classification_origin"), "import");
    assert_eq!(
        edited.s("classification_reason"),
        imported.s("classification_reason")
    );
    a.save(&path, &[("classification_choice", "regular")]).await;
    let edited = db::owned(&mut conn, "transactions", user, imported.id("id")).await?;
    assert_eq!(edited.s("classification_origin"), "manual");
    assert!(!edited.flag("transfer"));
    let row_id = imported.id("id").to_string();
    for flag in ["transfer", "card_payment"] {
        a.save(
            "/transactions/bulk_update",
            &[("ids[]", &row_id), (&format!("bulk[{flag}]"), "1")],
        )
        .await;
    }
    let (status, _, _) = a
        .post(
            "/transactions/bulk_update",
            &[
                ("ids[]", &row_id),
                ("bulk[transfer]", "1"),
                ("bulk[card_payment]", "1"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let edited = db::owned(&mut conn, "transactions", user, imported.id("id")).await?;
    assert!(edited.flag("card_payment") && !edited.flag("transfer"));
    let batch=db::save(&mut conn,"import_batches",user,None,json!({"csv_text":workbook.to_string(),"settings":{"format":"tiller","currency":"USD","include_duplicates":"1"}})).await?;
    let preview = imports::tiller_preview(&mut conn, &batch, &l).await?;
    assert_eq!(preview["summary"].id("already_imported"), 4);
    assert_eq!(preview["errors"], json!([]));
    drop(conn);
    a.save(
        &format!("/imports/{}", batch.id("id")),
        &[
            ("currency", "USD"),
            ("commit_import", "1"),
            ("include_duplicates", "1"),
        ],
    )
    .await;
    let receipt = db::owned(
        &mut *pool.acquire().await?,
        "import_batches",
        user,
        batch.id("id"),
    )
    .await?;
    assert_eq!(receipt["settings"]["result"]["transactions"], json!(0));
    assert_eq!(receipt["settings"]["result"]["already_imported"], json!(4));
    // Plaid upserts preserve manual choices, tracking and splits when amounts change.
    let mut conn = pool.acquire().await?;
    let institution:i64=sqlx::query_scalar("INSERT INTO institutions(name,plaid_institution_id) VALUES('Test Bank','test') RETURNING id").fetch_one(&mut *conn).await?;
    let item=db::save(&mut conn,"plaid_items",user,None,json!({"institution_id":institution,"plaid_item_id":"item-test","access_token":plaid::encrypt(&[42;32],"test-token",&format!("worth:plaid:{user}:item-test"))?,"status":"active"})).await?;
    plaid::upsert_accounts(&mut conn,user,item.id("id"),&[json!({"account_id":"bank-checking","name":"Checking","type":"depository","balances":{"current":"500","iso_currency_code":"USD"}})]).await?;
    let account: i64 = sqlx::query_scalar(
        "SELECT id FROM accounts WHERE user_id=$1 AND plaid_account_id='bank-checking'",
    )
    .bind(user)
    .fetch_one(&mut *conn)
    .await?;
    plaid::upsert_transactions(&mut conn,user,item.id("id"),&[json!({"transaction_id":"pending1","account_id":"bank-checking","name":"Test bank purchase","date":"2026-11-01","amount":"20","iso_currency_code":"USD","pending":true})]).await?;
    let bank_id: i64 = sqlx::query_scalar(
        "SELECT id FROM transactions WHERE user_id=$1 AND plaid_transaction_id='pending1'",
    )
    .bind(user)
    .fetch_one(&mut *conn)
    .await?;
    drop(conn);
    a.save(
        &format!("/transactions/{bank_id}/split"),
        &[("splits[0][amount]", "10"), ("splits[1][amount]", "10")],
    )
    .await;
    let mut conn = pool.acquire().await?;
    plaid::upsert_transactions(&mut conn,user,item.id("id"),&[json!({"transaction_id":"posted1","pending_transaction_id":"pending1","account_id":"bank-checking","name":"Test bank purchase","date":"2026-11-02","amount":"21","iso_currency_code":"USD","pending":false})]).await?;
    let updated = db::owned(&mut conn, "transactions", user, bank_id).await?;
    assert!(updated.flag("split_needs_review"));
    assert_eq!(updated.s("plaid_transaction_id"), "posted1");
    // A separate connection to the same institution cannot take over an existing
    // account or carry a manual split across items through a reused provider ID.
    let other=db::save(&mut conn,"plaid_items",user,None,json!({"institution_id":institution,"plaid_item_id":"item-other","access_token":plaid::encrypt(&[42;32],"test-token",&format!("worth:plaid:{user}:item-other"))?,"status":"active"})).await?;
    let mut other_account = json!({"account_id":"bank-checking","name":"Second","type":"depository","balances":{"current":20,"iso_currency_code":"USD"}});
    assert!(
        plaid::upsert_accounts(&mut conn, user, other.id("id"), &[other_account.clone()])
            .await
            .is_err()
    );
    other_account["account_id"] = json!("another");
    plaid::upsert_accounts(&mut conn, user, other.id("id"), &[other_account]).await?;
    let conflict = json!({"transaction_id":"posted1","account_id":"another","name":"Unrelated","date":"2026-11-03","amount":"12","iso_currency_code":"USD","pending":false});
    assert!(
        plaid::upsert_transactions(&mut conn, user, other.id("id"), &[conflict])
            .await
            .is_err()
    );
    assert_eq!(
        db::owned(&mut conn, "accounts", user, account)
            .await?
            .id("plaid_item_id"),
        item.id("id")
    );
    assert_eq!(
        db::owned(&mut conn, "transactions", user, bank_id).await?,
        updated
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM transactions WHERE parent_id=$1")
            .bind(bank_id)
            .fetch_one(&mut *conn)
            .await?,
        2
    );
    drop(conn);
    a.save(&format!("/plaid_items/{}/tracking", item.id("id")), &[])
        .await;
    let mut conn = pool.acquire().await?;
    let account_row = db::owned(&mut conn, "accounts", user, account).await?;
    assert!(!account_row.flag("tracked"));
    plaid::upsert_accounts(&mut conn,user,item.id("id"),&[json!({"account_id":"bank-checking","name":"Checking renamed","type":"depository","balances":{"current":"600","iso_currency_code":"USD"}})]).await?;
    assert!(
        !db::owned(&mut conn, "accounts", user, account)
            .await?
            .flag("tracked")
    );
    drop(conn);
    let refresh = || plaid::enqueue(&state, user, item.id("id"));
    let (one, two, three, four) = tokio::join!(refresh(), refresh(), refresh(), refresh());
    assert_eq!(
        [one?, two?, three?, four?]
            .into_iter()
            .filter(|v| *v)
            .count(),
        1
    );
    assert!(!plaid::enqueue(&state, user, item.id("id")).await?);
    assert!(plaid::enqueue(&state, second, item.id("id")).await.is_err());
    for path in [
        "/",
        "/transactions",
        "/transactions/new",
        "/transactions/duplicates",
        "/categories",
        "/transaction_rules",
        "/budgets",
        "/my-assets",
        "/recurring",
        "/trends",
        "/imports/new",
        "/bank_connections/new",
        "/password/edit",
    ] {
        let html = a.get(path).await;
        assert!(html.contains("Worth"), "{path}");
        if path == "/imports/new" {
            // Android requires a MIME type first and may identify CSV with its legacy alias.
            assert!(html.contains(r#"accept="text/csv,text/comma-separated-values,application/vnd.openxmlformats-officedocument.spreadsheetml.sheet,.csv,.xlsx""#));
        }
        assert!(!html.contains("test-token"));
        assert!(!html.contains("password_digest"));
    }
    let csv = a.get("/transactions.csv").await;
    assert!(csv.starts_with("Date,Description,Amount"));
    assert!(csv.contains("Coffee shop"));
    let (status, _, _) = a
        .request("GET", "/transactions?from=bad-date", String::new(), "")
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    a.save(
        "/password",
        &[
            ("current_password", "correct-horse-battery"),
            ("password", "different-correct-horse"),
            ("password_confirmation", "different-correct-horse"),
        ],
    )
    .await;
    let mut stale = Browser {
        app: app.clone(),
        cookie: old_cookie,
        csrf: String::new(),
    };
    let (status, _, location) = stale
        .request("GET", "/transactions", String::new(), "")
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location, "/sign_in");
    session_controls(&pool).await?;
    passkey_workflow(&pool).await?;
    security_activity(&pool).await?;
    legacy_sign_in(&pool).await?;
    private_previews(&pool).await?;
    // This test only ever destroys the randomly named database it created above.
    drop(a);
    drop(b);
    drop(stale);
    drop(app);
    drop(state);
    pool.close().await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await?;
    admin.close().await;
    Ok(())
}
use rust_decimal::Decimal;

impl Browser {
    fn fresh(app: &Router) -> Self {
        Self {
            app: app.clone(),
            cookie: String::new(),
            csrf: String::new(),
        }
    }
    async fn api(&mut self, action: &str, mut params: Value, expected: StatusCode) -> Value {
        params["authenticity_token"] = json!(self.csrf);
        let (status, body, _) = self
            .request(
                "POST",
                &format!("/api/passkeys/{action}"),
                params.to_string(),
                "application/json",
            )
            .await;
        assert_eq!(status, expected, "{action}: {body}");
        serde_json::from_str(&body).unwrap()
    }
    async fn denied(&mut self) {
        let (status, _, target) = self.request("GET", "/", String::new(), "").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(target, "/sign_in");
    }
}

async fn passkey_workflow(pool: &PgPool) -> Result<()> {
    use webauthn_authenticator_rs::{prelude::WebauthnAuthenticator, softpasskey::SoftPasskey};
    let origin = url::Url::parse("https://localhost:3001")?;
    let state = AppState::new(pool.clone(), [42; 32], true)?;
    let app = web::router(state.clone().with_origin(origin.as_str())?);
    let mut owner = Browser::fresh(&app);
    let email = "passkeys@example.test";
    let login = [("email", email), ("password", "correct-horse-battery")];
    let current = json!({"current_password":login[1].1});
    owner.signup(email).await;
    let mut other_device = Browser::fresh(&app);
    other_device.get("/sign_in").await;
    assert_eq!(other_device.save("/sign_in", &login).await, "/");
    assert!(
        owner
            .get("/password/edit")
            .await
            .contains("Enable with a passkey")
    );
    owner
        .api(
            "register/start",
            json!({"current_password":"incorrect"}),
            StatusCode::FORBIDDEN,
        )
        .await;
    let mut device = WebauthnAuthenticator::new(SoftPasskey::new(true));
    let options = owner
        .api("register/start", current.clone(), StatusCode::OK)
        .await;
    assert_eq!(
        options["publicKey"]["authenticatorSelection"]["userVerification"],
        "required"
    );
    let credential = device
        .do_registration(origin.clone(), serde_json::from_value(options)?)
        .unwrap();
    let reg = json!({"credential":credential,"label":"Primary phone"});
    owner
        .api("register/finish", reg.clone(), StatusCode::OK)
        .await;
    assert!(owner.get("/password/edit").await.contains("Primary phone"));
    state
        .clone()
        .with_origin(origin.as_str())?
        .preflight()
        .await?;
    assert!(state.preflight().await.is_err());
    assert!(
        state
            .clone()
            .with_origin("https://elsewhere.example.test")?
            .preflight()
            .await
            .is_err()
    );
    assert!(
        AppState::new(pool.clone(), [77; 32], true)?
            .with_origin(origin.as_str())?
            .preflight()
            .await
            .unwrap_err()
            .to_string()
            .contains("bank credential")
    );
    owner
        .api("register/finish", reg, StatusCode::UNPROCESSABLE_ENTITY)
        .await;
    other_device.denied().await;
    let first_id: i64 = sqlx::query_scalar("SELECT id FROM passkeys")
        .fetch_one(pool)
        .await?;
    let mut remove = current.clone();
    remove["id"] = json!(first_id);
    owner
        .api("remove", remove.clone(), StatusCode::CONFLICT)
        .await;
    sqlx::query(
        "UPDATE web_sessions SET verified_at=now()-interval '6 minutes' WHERE token_hash=$1",
    )
    .bind(domain::hash(owner.cookie.split_once('=').unwrap().1))
    .execute(pool)
    .await?;
    owner
        .api("register/start", current.clone(), StatusCode::FORBIDDEN)
        .await;
    owner.save("/sign_out", &[]).await;

    let mut unconfigured = Browser::fresh(&web::router(state));
    unconfigured.get("/sign_in").await;
    assert_eq!(
        unconfigured.post("/sign_in", &login).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    unconfigured.denied().await;

    owner.get("/sign_in").await;
    assert_eq!(owner.save("/sign_in", &login).await, "/sign_in/passkey");
    assert!(
        owner
            .get("/sign_in/passkey")
            .await
            .contains("Use a passkey")
    );
    owner.denied().await;
    let (status, _, location) = other_device
        .request("GET", "/sign_in/passkey", String::new(), "")
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location, "/sign_in");
    other_device.get("/sign_in").await;
    other_device
        .api("login/start", json!({}), StatusCode::UNPROCESSABLE_ENTITY)
        .await;
    let options = owner.api("login/start", json!({}), StatusCode::OK).await;
    assert_eq!(options["publicKey"]["userVerification"], "required");
    let assertion = device
        .do_authentication(origin.clone(), serde_json::from_value(options)?)
        .unwrap();
    let proof = json!({"credential":assertion});
    other_device
        .api(
            "login/finish",
            proof.clone(),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    let pending = owner.cookie.clone();
    owner
        .api("login/finish", proof.clone(), StatusCode::OK)
        .await;
    assert_ne!(pending, owner.cookie);
    owner.get("/").await;
    owner
        .api("login/finish", proof, StatusCode::FORBIDDEN)
        .await;

    let options = owner
        .api("register/start", current.clone(), StatusCode::OK)
        .await;
    let mut backup = WebauthnAuthenticator::new(SoftPasskey::new(true));
    let credential = backup
        .do_registration(origin.clone(), serde_json::from_value(options)?)
        .unwrap();
    owner
        .api(
            "register/finish",
            json!({"credential":credential}),
            StatusCode::OK,
        )
        .await;
    let after_register = owner.get("/password/edit").await;
    assert!(after_register.contains("Passkey 2"));
    assert!(!after_register.contains("Remove Primary phone"));
    owner
        .api("remove", remove.clone(), StatusCode::FORBIDDEN)
        .await;
    sqlx::query(
        "UPDATE web_sessions SET verified_at=now()-interval '6 minutes' WHERE token_hash=$1",
    )
    .bind(domain::hash(owner.cookie.split_once('=').unwrap().1))
    .execute(pool)
    .await?;
    owner
        .api("remove", remove.clone(), StatusCode::FORBIDDEN)
        .await;
    owner.save("/sign_out", &[]).await;
    owner.get("/sign_in").await;
    assert_eq!(owner.save("/sign_in", &login).await, "/sign_in/passkey");
    owner.get("/sign_in/passkey").await;
    let options = owner.api("login/start", json!({}), StatusCode::OK).await;
    let assertion = backup
        .do_authentication(origin.clone(), serde_json::from_value(options)?)
        .unwrap();
    owner
        .api(
            "login/finish",
            json!({"credential":assertion}),
            StatusCode::OK,
        )
        .await;
    let security = owner.get("/password/edit").await;
    assert!(security.contains("Remove Primary phone"));
    assert!(security.contains("Used to sign in"));
    let keep_id: i64 = sqlx::query_scalar("SELECT id FROM passkeys WHERE id<>$1")
        .bind(first_id)
        .fetch_one(pool)
        .await?;
    let mut keep = current.clone();
    keep["id"] = json!(keep_id);
    owner.api("remove", keep, StatusCode::FORBIDDEN).await;
    owner.api("remove", remove, StatusCode::OK).await;
    owner.denied().await;
    owner.get("/sign_in").await;
    assert_eq!(owner.save("/sign_in", &login).await, "/sign_in/passkey");
    owner.get("/sign_in/passkey").await;
    let options = owner.api("login/start", json!({}), StatusCode::OK).await;
    assert_eq!(
        options["publicKey"]["allowCredentials"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let assertion = backup
        .do_authentication(origin, serde_json::from_value(options)?)
        .unwrap();
    owner
        .api(
            "login/finish",
            json!({"credential":assertion}),
            StatusCode::OK,
        )
        .await;
    owner.get("/").await;
    owner
        .save(
            "/password",
            &[
                ("current_password", login[1].1),
                ("password", "a new synthetic password"),
                ("password_confirmation", "a new synthetic password"),
            ],
        )
        .await;
    owner.get("/password/edit").await;
    owner
        .api(
            "register/start",
            json!({"current_password":"a new synthetic password"}),
            StatusCode::FORBIDDEN,
        )
        .await;
    owner.save("/sign_out", &[]).await;
    owner.get("/sign_in").await;
    assert_eq!(
        owner
            .save(
                "/sign_in",
                &[("email", email), ("password", "a new synthetic password")]
            )
            .await,
        "/sign_in/passkey"
    );
    owner.denied().await;
    owner.get("/sign_in/passkey").await;
    sqlx::query(
        "UPDATE passkey_challenges SET expires_at=now()-interval '1 minute' WHERE session_hash=$1",
    )
    .bind(domain::hash(owner.cookie.split_once('=').unwrap().1))
    .execute(pool)
    .await?;
    owner
        .api("login/start", json!({}), StatusCode::UNPROCESSABLE_ENTITY)
        .await;
    owner
        .api("login/finish", json!({}), StatusCode::UNPROCESSABLE_ENTITY)
        .await;
    owner.denied().await;
    owner.save("/sign_out", &[]).await;
    owner.get("/sign_in").await;
    let new_login = [("email", email), ("password", "a new synthetic password")];
    assert_eq!(owner.save("/sign_in", &new_login).await, "/sign_in/passkey");
    owner.get("/sign_in/passkey").await;
    owner.api("login/start", json!({}), StatusCode::OK).await;
    // Cancellation must destroy the pending challenge as well as rotating the cookie.
    let cancelled = domain::hash(owner.cookie.split_once('=').unwrap().1);
    owner.save("/sign_out", &[]).await;
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM passkey_challenges WHERE session_hash=$1)"
        )
        .bind(cancelled)
        .fetch_one(pool)
        .await?
    );
    owner.denied().await;
    Ok(())
}

async fn session_controls(pool: &PgPool) -> Result<()> {
    let state =
        AppState::new(pool.clone(), [42; 32], true)?.with_origin("https://localhost:3001")?;
    let mut private = state.clone();
    private.allow_signup = false;
    let private = web::router(private);
    let mut blocked = Browser::fresh(&private);
    assert!(!blocked.get("/sign_in").await.contains("Create an account"));
    assert_eq!(
        blocked
            .request("GET", "/sign_up", String::new(), "")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(blocked.post("/sign_up", &[]).await.0, StatusCode::NOT_FOUND);
    let code = "1234567890abcdef1234567890abcdef";
    let email = "invitee@example.test";
    let mut limited = state.clone();
    limited.allow_signup = false;
    let invites = serde_json::json!({
        worth::domain::hash(&format!("{email}\n{code}")): chrono::Utc::now().timestamp() + 600,
        worth::domain::hash(&format!("expired@example.test\n{code}")): 1
    });
    assert!(
        state
            .clone()
            .with_invitations(&invites.to_string())
            .is_err()
    );
    let limited = web::router(limited.with_invitations(&invites.to_string())?);
    let mut guest = Browser::fresh(&limited);
    assert!(guest.get("/sign_up").await.contains("Invitation code"));
    for (address, supplied) in [
        (email, ""),
        (email, "bad"),
        ("other@example.test", code),
        ("expired@example.test", code),
        ("Invitee@Example.Test", code),
    ] {
        let (status, body, location) = guest
            .post(
                "/sign_up",
                &[
                    ("email", address),
                    ("invitation", supplied),
                    ("password", "correct-horse-battery"),
                    ("password_confirmation", "correct-horse-battery"),
                ],
            )
            .await;
        assert!(!body.contains(code));
        if address == "Invitee@Example.Test" {
            assert_eq!(status, StatusCode::SEE_OTHER);
            assert_eq!(location, "/");
        } else {
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(body.contains("Check the email and invitation code"));
        }
    }
    let mut replay = Browser::fresh(&limited);
    replay.get("/sign_up").await;
    assert_eq!(
        replay
            .post(
                "/sign_up",
                &[
                    ("email", email),
                    ("invitation", code),
                    ("password", "a-different-test-password"),
                    ("password_confirmation", "a-different-test-password")
                ]
            )
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    replay.denied().await;
    for path in ["/up", "/ready"] {
        let response = private
            .clone()
            .oneshot(Request::get(path).body(Body::empty())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key("set-cookie"));
    }
    let wrong = private
        .oneshot(
            Request::get("/sign_in")
                .header("host", "other.test")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
    assert!(!wrong.headers().contains_key("set-cookie"));
    assert_eq!(wrong.headers()["cache-control"], "no-store");
    assert_eq!(
        wrong.headers()["strict-transport-security"],
        "max-age=31536000"
    );
    let app = web::router(state);
    let mut browser = Browser::fresh(&app);
    let response = app
        .clone()
        .oneshot(
            Request::get("/sign_in")
                .header("host", "localhost:3001")
                .body(Body::empty())?,
        )
        .await?;
    let cookie = response.headers()["set-cookie"].to_str()?;
    assert!(cookie.starts_with("__Host-worth_session="));
    for flag in ["Secure", "HttpOnly", "SameSite=Lax", "Max-Age=86400"] {
        assert!(cookie.contains(flag));
    }
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["referrer-policy"], "same-origin");
    browser.signup("control@example.test").await;
    for origin in ["http://localhost:3001", "https://other.example", "null"] {
        let response = app
            .clone()
            .oneshot(
                Request::post("/sign_out")
                    .header("host", "localhost:3001")
                    .header("origin", origin)
                    .header("cookie", &browser.cookie)
                    .header("x-csrf-token", &browser.csrf)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    browser.get("/").await;
    sqlx::query(
        "UPDATE web_sessions SET last_seen_at=now()-interval '61 minutes' WHERE token_hash=$1",
    )
    .bind(domain::hash(browser.cookie.split_once('=').unwrap().1))
    .execute(pool)
    .await?;
    browser.denied().await;
    browser.get("/sign_in").await;
    let form = [("email", "CONTROL@example.test"), ("password", "incorrect")];
    for _ in 0..10 {
        let (status, html, _) = browser.post("/sign_in", &form).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!html.contains("value=\"incorrect\""));
    }
    let mut fresh = Browser::fresh(&app);
    fresh.get("/sign_in").await;
    assert_eq!(
        fresh.post("/sign_in", &form).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    fresh.denied().await;
    Ok(())
}

async fn legacy_sign_in(pool: &PgPool) -> Result<()> {
    let app = web::router(AppState::new(pool.clone(), [42; 32], false)?);
    let email = "legacy@fixture.test";
    let password = "cafe\u{301} on the bridge";
    let original = bcrypt::hash(password, 4)?;
    sqlx::query("INSERT INTO users(email,password_digest,session_token) VALUES($1,$2,$3)")
        .bind(email)
        .bind(&original)
        .bind(web::random_token())
        .execute(pool)
        .await?;
    let mut browser = Browser::fresh(&app);
    browser.get("/sign_in").await;
    let login = [("email", email), ("password", password)];
    let composed = [("email", email), ("password", "café on the bridge")];
    let stored = || {
        sqlx::query_scalar::<_, String>("SELECT password_digest FROM users WHERE email=$1")
            .bind(email)
            .fetch_one(pool)
    };
    assert_eq!(
        browser.post("/sign_in", &composed).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(stored().await?, original);
    assert_eq!(browser.save("/sign_in", &login).await, "/");
    assert!(stored().await?.starts_with("$argon2id$"));
    let mut second = Browser::fresh(&app);
    second.get("/sign_in").await;
    assert_eq!(
        second.post("/sign_in", &composed).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(second.save("/sign_in", &login).await, "/");
    second.get("/password/edit").await;
    second
        .save(
            "/password",
            &[
                ("current_password", password),
                ("password", "cafe\u{301} on a river bank"),
                ("password_confirmation", "café on a river bank"),
            ],
        )
        .await;
    let mut third = Browser::fresh(&app);
    third.get("/sign_in").await;
    assert_eq!(
        third
            .save(
                "/sign_in",
                &[("email", email), ("password", "café on a river bank")]
            )
            .await,
        "/"
    );
    Ok(())
}

async fn security_activity(pool: &PgPool) -> Result<()> {
    let app = web::router(AppState::new(pool.clone(), [42; 32], false)?);
    let mut owner = Browser::fresh(&app);
    let mut other = Browser::fresh(&app);
    let mut second = Browser::fresh(&app);
    let email = "sessions@example.test";
    owner.signup(email).await;
    other.signup("independent@example.test").await;
    let login = [("email", email), ("password", "correct-horse-battery")];
    second.get("/sign_in").await;
    second.save("/sign_in", &login).await;
    let page = owner.get("/password/edit").await;
    assert!(page.contains("2 active sessions"));
    assert!(page.contains("Signed in with password"));
    assert!(!page.contains("Passkey added"));
    assert!(!page.contains(owner.cookie.split_once('=').unwrap().1));
    let other_page = other.get("/password/edit").await;
    assert!(other_page.contains("1 active session"));
    assert!(!other_page.contains("Signed in with password"));
    assert_eq!(
        owner
            .request("GET", "/sessions/revoke", String::new(), "")
            .await
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        owner
            .request("POST", "/sessions/revoke", String::new(), "")
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    second.get("/").await;
    assert!(
        owner
            .save("/sessions/revoke", &[])
            .await
            .starts_with("/sign_in")
    );
    second.denied().await;
    owner.denied().await;
    other.get("/").await;
    owner.get("/sign_in").await;
    owner.save("/sign_in", &login).await;
    let page = owner.get("/password/edit").await;
    assert!(page.contains("Signed out everywhere"));
    assert!(page.contains("1 active session"));
    let history:Vec<String>=sqlx::query_scalar("SELECT kind FROM security_events WHERE user_id=(SELECT id FROM users WHERE email=$1) ORDER BY id")
        .bind(email).fetch_all(pool).await?;
    assert_eq!(
        history,
        [
            "account_created",
            "signed_in",
            "signed_out_everywhere",
            "signed_in"
        ]
    );
    sqlx::query("UPDATE security_events SET occurred_at=now()-interval '91 days' WHERE kind='signed_out_everywhere'")
        .execute(pool).await?;
    db::cleanup_expired(pool).await?;
    assert!(
        !owner
            .get("/password/edit")
            .await
            .contains("Signed out everywhere")
    );
    Ok(())
}

async fn private_previews(pool: &PgPool) -> Result<()> {
    let app = web::router(AppState::new(pool.clone(), [42; 32], false)?);
    let mut owner = Browser::fresh(&app);
    let mut other = Browser::fresh(&app);
    owner.signup("uploads@example.test").await;
    other.signup("other-uploads@example.test").await;
    let user: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email='uploads@example.test'")
        .fetch_one(pool)
        .await?;
    for discard in [true, false] {
        let body = format!(
            "--test\r\nContent-Disposition: form-data; name=\"authenticity_token\"\r\n\r\n{}\r\n--test\r\nContent-Disposition: form-data; name=\"file\"; filename=\"wallet.csv\"\r\nContent-Type: text/csv\r\n\r\n{}\r\n--test--\r\n",
            owner.csrf,
            include_str!("fixtures/mint.csv")
        );
        let (status, _, location) = owner
            .request(
                "POST",
                "/imports",
                body,
                "multipart/form-data; boundary=test",
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let path = location.split('?').next().unwrap();
        let id: i64 = path.rsplit('/').next().unwrap().parse()?;
        assert!(owner.get("/imports/new").await.contains("wallet.csv"));
        assert!(!other.get("/imports/new").await.contains("wallet.csv"));
        assert!(owner.get(path).await.contains("Payroll"));
        let drop_path = format!("{path}/discard");
        assert_eq!(
            other.post(&drop_path, &[]).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let stored: String =
            sqlx::query_scalar("SELECT csv_text FROM import_batches WHERE id=$1 AND user_id=$2")
                .bind(id)
                .bind(user)
                .fetch_one(pool)
                .await?;
        assert!(stored.starts_with("worth:v1:") && !stored.contains("Payroll"));
        owner
            .save(path, &[("profile_name", "Checking"), ("preview", "1")])
            .await;
        let after: String = sqlx::query_scalar("SELECT csv_text FROM import_batches WHERE id=$1")
            .bind(id)
            .fetch_one(pool)
            .await?;
        assert_eq!(after, stored);
        if discard {
            owner.save(&drop_path, &[]).await;
            assert!(!owner.get("/imports/new").await.contains("wallet.csv"));
            let left: i64 = sqlx::query_scalar("SELECT count(*) FROM import_batches WHERE id=$1")
                .bind(id)
                .fetch_one(pool)
                .await?;
            assert_eq!(left, 0);
            continue;
        }
        let mut second = Browser {
            app: app.clone(),
            cookie: owner.cookie.clone(),
            csrf: owner.csrf.clone(),
        };
        let values = [("commit_import", "1"), ("profile_name", "Checking")];
        let (one, two) = tokio::join!(owner.save(path, &values), second.save(path, &values));
        assert!(one.starts_with(path) && two.starts_with(path));
        assert!(owner.get(path).await.contains("Import receipt"));
        assert_eq!(
            owner.post(&drop_path, &[]).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM transactions WHERE user_id=$1")
            .bind(user)
            .fetch_one(pool)
            .await?;
        assert_eq!(count, 2);
        let source: String = sqlx::query_scalar("SELECT csv_text FROM import_batches WHERE id=$1")
            .bind(id)
            .fetch_one(pool)
            .await?;
        assert_eq!(source, "Imported (source file cleared)");
        let settings: Value =
            sqlx::query_scalar("SELECT settings FROM import_profiles WHERE user_id=$1")
                .bind(user)
                .fetch_one(pool)
                .await?;
        assert!(
            settings.get("source_filename").is_none() && settings.get("encrypted_source").is_none()
        );
    }
    Ok(())
}
