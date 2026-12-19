use crate::{
    db,
    domain::{self, Ledger, Record},
    ledger_math::should_import,
    web::{self, AppState, Input},
};
use anyhow::{Result, bail};
use axum::response::Response;
use chrono::{Duration, NaiveDate};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Cursor, Read},
    str::FromStr,
};

pub fn rails_json(v: &Value) -> String {
    v.to_string()
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}
pub fn fixed(n: Decimal) -> String {
    let s = n.normalize().to_string();
    if s.contains('.') { s } else { format!("{s}.0") }
}
pub fn money(raw: &str) -> Result<Decimal> {
    // Only strip punctuation after checking its position. A decimal comma
    // mistaken for a grouping separator can change the amount by 100x.
    static NUMBER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"^(?:[+-]?\s*\$?|\$\s*[+-]?)\s*",
            r"(?:(?:[0-9]+|[0-9]{1,3}(?:,[0-9]{3})+|[0-9]{1,3}(?: [0-9]{3})+)(?:\.[0-9]*)?|\.[0-9]+)",
            r"(?:[Ee][+-]?[0-9]+)?$"
        )).unwrap()
    });
    let text = raw
        .trim()
        .replace('−', "-")
        .replace(['\u{a0}', '\u{202f}'], " ");
    let accounting = text.strip_prefix('(').and_then(|s| s.strip_suffix(')'));
    let number = accounting.unwrap_or(&text).trim();
    if !NUMBER.is_match(number) {
        bail!("Invalid amount. Use a decimal point and groups of three digits for thousands.")
    }
    let clean = number
        .replace([',', '$'], "")
        .replace(char::is_whitespace, "");
    if accounting.is_some() && clean.starts_with(['+', '-']) {
        bail!("Use either parentheses or a sign for a negative amount")
    }
    let amount = domain::amount(&clean)?;
    Ok(if accounting.is_some() {
        -amount
    } else {
        amount
    })
}
fn hidden(s: &str) -> bool {
    ["hide", "hidden", "true", "yes", "1"].contains(&s.to_lowercase().as_str())
}
fn parse_date(s: &str, epoch: NaiveDate) -> Result<NaiveDate> {
    let date = if let Ok(n) = Decimal::from_str(s) {
        n.floor()
            .to_i64()
            .and_then(Duration::try_days)
            .and_then(|offset| epoch.checked_add_signed(offset))
            .ok_or_else(|| anyhow::anyhow!("Invalid Excel date"))?
    } else {
        NaiveDate::parse_from_str(s, "%m/%d/%Y")
            .or_else(|_| NaiveDate::parse_from_str(s, "%Y-%m-%d"))?
    };
    if date < domain::date("1900-01-01")? || date > domain::today() {
        bail!("Date must be between 1900 and today")
    }
    Ok(date)
}
// Limit decoded values too. A worksheet may repeatedly reference a single shared string.
const MAX_COLUMNS: usize = 512;
const MAX_CELL_BYTES: usize = 128 * 1024;
const MAX_ROWS: usize = 60_000;
fn parse_xml(xml: &str) -> Result<roxmltree::Document<'_>> {
    Ok(roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 3_000_000,
            allow_dtd: false,
            ..Default::default()
        },
    )?)
}
struct Workbook {
    remaining_text: usize,
    remaining_cells: usize,
    archive: zip::ZipArchive<Cursor<Vec<u8>>>,
    sheets: HashMap<String, String>,
    strings: Vec<String>,
    epoch: NaiveDate,
}
impl Workbook {
    fn xml(&mut self, path: &str) -> Result<String> {
        let mut entry = self.archive.by_name(path)?;
        if entry.size() > 60 * 1024 * 1024 {
            bail!("Workbook XML is too large")
        };
        let mut xml = String::new();
        entry
            .by_ref()
            .take(60 * 1024 * 1024 + 1)
            .read_to_string(&mut xml)?;
        if xml.len() > 60 * 1024 * 1024 || xml.contains("<!DOCTYPE") {
            bail!("Workbook XML is too large or contains a document type")
        }
        Ok(xml)
    }
    fn open(bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() > 25 * 1024 * 1024 {
            bail!("Use an XLSX workbook under 25 MB")
        };
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
        if archive.len() > 1000 {
            bail!("Workbook has too many archive entries")
        };
        let mut total = 0u64;
        for i in 0..archive.len() {
            total = total
                .checked_add(archive.by_index(i)?.size())
                .ok_or_else(|| anyhow::anyhow!("Workbook is too large"))?;
        }
        if total > 150 * 1024 * 1024 {
            bail!("Workbook is too large when expanded")
        }
        let mut book = Self {
            remaining_text: 96 * 1024 * 1024,
            remaining_cells: 1_500_000,
            archive,
            sheets: HashMap::new(),
            strings: vec![],
            epoch: domain::date("1899-12-30")?,
        };
        let xml = book.xml("xl/workbook.xml")?;
        let doc = parse_xml(&xml)?;
        if doc
            .descendants()
            .find(|n| n.has_tag_name("workbookPr"))
            .and_then(|n| n.attribute("date1904"))
            .is_some_and(|s| s == "1" || s == "true")
        {
            book.epoch = domain::date("1904-01-01")?
        }
        let rels = book.xml("xl/_rels/workbook.xml.rels")?;
        let rels = parse_xml(&rels)?;
        for sheet in doc.descendants().filter(|n| n.has_tag_name("sheet")) {
            let id = sheet
                .attributes()
                .find(|a| a.name() == "id")
                .map(|a| a.value())
                .ok_or_else(|| anyhow::anyhow!("Worksheet reference missing"))?;
            let rel = rels
                .descendants()
                .find(|n| n.has_tag_name("Relationship") && n.attribute("Id") == Some(id))
                .ok_or_else(|| anyhow::anyhow!("Worksheet reference invalid"))?;
            if rel.attribute("TargetMode") == Some("External") {
                bail!("External worksheet links are unsupported")
            };
            let target = rel
                .attribute("Target")
                .ok_or_else(|| anyhow::anyhow!("Missing worksheet target"))?;
            let path = if target.starts_with('/') {
                target.trim_start_matches('/').to_string()
            } else {
                format!("xl/{target}")
            };
            let mut components = vec![];
            for part in path.split('/') {
                match part {
                    ".." => {
                        components.pop();
                    }
                    "." | "" => {}
                    _ => components.push(part),
                }
            }
            let path = components.join("/");
            if !path.starts_with("xl/") {
                bail!("Invalid worksheet path")
            };
            book.sheets
                .insert(sheet.attribute("name").unwrap_or("").to_string(), path);
        }
        if book.archive.by_name("xl/sharedStrings.xml").is_ok() {
            let xml = book.xml("xl/sharedStrings.xml")?;
            let doc = parse_xml(&xml)?;
            book.strings = doc
                .descendants()
                .filter(|n| n.has_tag_name("si"))
                .map(|n| {
                    n.descendants()
                        .filter(|n| n.has_tag_name("t"))
                        .filter_map(|n| n.text())
                        .collect::<String>()
                })
                .collect();
        }
        Ok(book)
    }
    fn table(&mut self, name: &str, required: &[&str]) -> Result<Vec<Value>> {
        let path = self
            .sheets
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("Workbook is missing the {name} sheet"))?
            .clone();
        let xml = self.xml(&path)?;
        let doc = parse_xml(&xml)?;
        let rows = doc
            .descendants()
            .filter(|n| {
                n.has_tag_name("row") && n.parent().is_some_and(|p| p.has_tag_name("sheetData"))
            })
            .collect::<Vec<_>>();
        if rows.len() > MAX_ROWS {
            bail!("{name} has too many rows")
        };
        let mut headers = vec![];
        let mut output = vec![];
        for row in rows {
            let mut cells = BTreeMap::new();
            for cell in row.children().filter(|n| n.has_tag_name("c")) {
                let address = cell.attribute("r").unwrap_or("");
                let column = address
                    .chars()
                    .take_while(|c| c.is_ascii_uppercase())
                    .collect::<String>();
                if column.is_empty() || column.len() > 3 || cells.len() >= MAX_COLUMNS {
                    bail!("Invalid cell address in {name}")
                };
                let cached = cell
                    .children()
                    .find(|n| n.has_tag_name("v"))
                    .and_then(|n| match cell.attribute("t") {
                        // Excel stores a formula returning "" as a string with
                        // an empty <v/>. A missing cache is still an error.
                        Some("str") => Some(n.text().unwrap_or("")),
                        _ => n.text(),
                    });
                if cell.children().any(|n| n.has_tag_name("f")) && cached.is_none() {
                    bail!(
                        "{name}!{address} has no saved formula result. Recalculate and export again."
                    )
                };
                let value = match cell.attribute("t") {
                    Some("e") => bail!("{name}!{address} contains a spreadsheet error"),
                    Some("s") => self
                        .strings
                        .get(cached.unwrap_or("").parse::<usize>()?)
                        .ok_or_else(|| anyhow::anyhow!("Invalid shared text"))?
                        .clone(),
                    Some("inlineStr") => cell
                        .descendants()
                        .filter(|n| n.has_tag_name("t"))
                        .filter_map(|n| n.text())
                        .collect::<String>(),
                    _ => cached.unwrap_or("").to_string(),
                };
                if value.len() > MAX_CELL_BYTES {
                    bail!("A cell in {name} is too long")
                }
                self.remaining_text = self
                    .remaining_text
                    .checked_sub(value.len())
                    .ok_or_else(|| anyhow::anyhow!("Workbook text is too large"))?;
                cells.insert(column, value.trim().to_string());
            }
            if cells.values().all(|v| v.is_empty()) {
                continue;
            }
            if headers.is_empty() {
                let mut counts = HashMap::<String, usize>::new();
                for (column, name) in cells {
                    if name.is_empty() {
                        continue;
                    }
                    let count = counts.entry(name.clone()).or_default();
                    *count += 1;
                    headers.push((
                        column,
                        if *count == 1 {
                            name
                        } else {
                            format!("{name} {count}")
                        },
                    ));
                }
                if headers.iter().any(|(_, h)| h.len() > 1024) {
                    bail!("A header in {name} is too long")
                }
                for r in required {
                    if !headers.iter().any(|(_, name)| name == r) {
                        bail!("{name} is missing column {r}")
                    }
                }
                continue;
            }
            self.remaining_cells = self
                .remaining_cells
                .checked_sub(headers.len())
                .ok_or_else(|| anyhow::anyhow!("Workbook has too many cells"))?;
            self.remaining_text = self
                .remaining_text
                .checked_sub(headers.iter().map(|(_, h)| h.len()).sum::<usize>())
                .ok_or_else(|| anyhow::anyhow!("Workbook text is too large"))?;
            let mut record =
                json!({"_row":row.attribute("r").unwrap_or("0").parse::<i64>().unwrap_or(0)});
            let mut nonblank = false;
            for (column, label) in &headers {
                let value = cells.get(column).cloned().unwrap_or_default();
                nonblank |= !value.is_empty();
                record[label] = json!(value)
            }
            if nonblank {
                output.push(record)
            }
        }
        if headers.is_empty() {
            bail!("{name} has no header row")
        };
        Ok(output)
    }
    fn optional(&mut self, name: &str, required: &[&str]) -> Result<Vec<Value>> {
        if self.sheets.contains_key(name) {
            self.table(name, required)
        } else {
            Ok(vec![])
        }
    }
}
fn source_account(
    accounts: &mut BTreeMap<String, Value>,
    id: &str,
    name: &str,
    institution: &str,
    mask: &str,
) -> String {
    let key = if id.is_empty() {
        format!(
            "legacy:{}",
            domain::hash(&rails_json(&json!([name, institution, mask])))
        )
    } else {
        id.to_string()
    };
    accounts.entry(key.clone()).or_insert_with(||json!({"key":key,"name":if name.is_empty(){"Imported account"}else{name},"institution":institution,"mask":mask,"hidden":false}));
    key
}
pub fn read_tiller(bytes: Vec<u8>) -> Result<Value> {
    let mut reader = Workbook::open(bytes)?;
    let mut accounts = BTreeMap::<String, Value>::new();
    let mut categories = vec![];
    let mut balances = vec![];
    let mut transactions = vec![];
    let mut errors = vec![];
    let mut warnings=vec!["Workbook charts are rebuilt from imported history in Worth. Choose the workbook currency; there is no exchange-rate conversion.".to_string()];
    let category_rows = reader.optional("Categories", &["Category", "Group", "Type"])?;
    for r in &category_rows {
        if !r.s("Category").is_empty() {
            categories.push(json!({"name":r.s("Category"),"group":r.s("Group"),"type":r.s("Type"),"hidden":hidden(r.s("Hide From Reports"))}))
        }
    }
    if categories
        .iter()
        .map(|c| c.s("name"))
        .collect::<HashSet<_>>()
        .len()
        != categories.len()
    {
        errors.push("Categories contains repeated category names".to_string())
    }
    let has_budgets = category_rows.iter().any(|r| {
        r.as_object().unwrap().iter().any(|(k, v)| {
            k.parse::<f64>().is_ok()
                && !v.as_str().unwrap_or("").is_empty()
                && money(v.as_str().unwrap_or("")).is_ok_and(|v| v != Decimal::ZERO)
        })
    });
    warnings.push(if has_budgets{"Monthly budget amounts need manual setup. Worth uses a single recurring amount per category."}else{"No nonzero monthly budgets were found. No budgets will be created."}.into());
    let rows = reader.optional("Accounts", &["Unique Account Identifier", "Account Id"])?;
    for r in &rows {
        if r.s("Account Id").is_empty() {
            continue;
        }
        let settings = rows
            .iter()
            .find(|o| o.s("Account") == r.s("Unique Account Identifier"))
            .unwrap_or(&Value::Null);
        let key = source_account(
            &mut accounts,
            r.s("Account Id"),
            if r.s("Account 2").is_empty() {
                r.s("Unique Account Identifier")
            } else {
                r.s("Account 2")
            },
            r.s("Institution"),
            r.s("Account #"),
        );
        let a = accounts.get_mut(&key).unwrap();
        for (dest, candidates) in [
            (
                "class",
                vec![
                    settings.s("Class Override"),
                    r.s("Class"),
                    r.s("Class (BH)"),
                ],
            ),
            ("group", vec![settings.s("Group"), r.s("Group 2")]),
        ] {
            a[dest] = json!(candidates.into_iter().find(|s| !s.is_empty()).unwrap_or(""))
        }
        a["type"] = json!(r.s("Type"));
        a["hidden"] = json!(hidden(if settings.s("Hide").is_empty() {
            r.s("Hide 2")
        } else {
            settings.s("Hide")
        }));
    }
    for r in reader.optional(
        "Balance History",
        &["Date", "Account", "Account ID", "Balance", "Class"],
    )? {
        let result: Result<Value> = (|| {
            if r.s("Account ID").is_empty() {
                bail!("Account ID is required")
            };
            let day = parse_date(r.s("Date"), reader.epoch)?;
            let mut stamp = Decimal::from_str(r.s("Date"))
                .unwrap_or_else(|_| Decimal::from((day - reader.epoch).num_days()));
            if stamp.fract() == Decimal::ZERO && !r.s("Time").is_empty() {
                stamp += Decimal::from_str(r.s("Time"))?.fract()
            };
            let key = source_account(
                &mut accounts,
                r.s("Account ID"),
                r.s("Account"),
                r.s("Institution"),
                r.s("Account #"),
            );
            let a = accounts.get_mut(&key).unwrap();
            if a.s("latest_at").is_empty() || stamp > a.dec("latest_at") {
                if a.s("class").is_empty() {
                    a["class"] = json!(r.s("Class"))
                }
                if a.s("type").is_empty() {
                    a["type"] = json!(r.s("Type"))
                }
                a["latest_at"] = json!(fixed(stamp));
            }
            if !["Asset", "Liability"].contains(&a.s("class")) {
                bail!("Class must be Asset or Liability")
            };
            Ok(
                json!({"account_key":key,"date":day,"timestamp":fixed(stamp),"balance":fixed(money(r.s("Balance"))?),"id":r.s("Balance ID"),"row":r["_row"]}),
            )
        })();
        match result {
            Ok(v) => balances.push(v),
            Err(e) => errors.push(format!("Balance History row {}: {e}", r.id("_row"))),
        }
    }
    let mut occurrences = HashMap::<String, usize>::new();
    let mut missing = 0;
    for r in reader.table(
        "Transactions",
        &["Date", "Description", "Amount", "Account"],
    )? {
        let result: Result<Value> = (|| {
            if r.s("Description").is_empty() {
                bail!("Description is required")
            };
            let day = parse_date(r.s("Date"), reader.epoch)?;
            let value = -money(r.s("Amount"))?;
            let key = source_account(
                &mut accounts,
                r.s("Account ID"),
                r.s("Account"),
                r.s("Institution"),
                r.s("Account #"),
            );
            if !r.s("Category").is_empty()
                && !categories.iter().any(|c| c.s("name") == r.s("Category"))
            {
                categories.push(json!({"name":r.s("Category"),"group":"","type":"","hidden":false}))
            }
            let category = categories.iter().find(|c| c.s("name") == r.s("Category"));
            let fingerprint = domain::hash(&rails_json(&json!([
                day,
                r.s("Description"),
                fixed(value),
                key
            ])));
            let id = r.s("Transaction ID");
            let identity = if id.is_empty() {
                missing += 1;
                format!("row:{fingerprint}")
            } else {
                format!(
                    "id:{id}:{}",
                    domain::hash(&rails_json(&json!([day, fixed(value), key])))
                )
            };
            let count = occurrences.entry(identity.clone()).or_default();
            *count += 1;
            let source_id = format!("tiller:{identity}:{count}");
            let mut metadata = r.clone();
            metadata.as_object_mut().unwrap().remove("_row");
            metadata.as_object_mut().unwrap().retain(|_, v| v != "");
            Ok(
                json!({"row":r["_row"],"date":day,"name":r.s("Description"),"amount":fixed(value),"account_key":key,"source_account_name":r.s("Account"),"category":r.s("Category"),"source_transaction_id":source_id,"original_description":r["Full Description"],"notes":r["Notes"],"tags":r["Tags"],"hidden":category.is_some_and(|c|c.flag("hidden")),"transfer":category.is_some_and(|c|c.s("type")=="Transfer"),"file_duplicate":*count>1,"metadata":metadata}),
            )
        })();
        match result {
            Ok(v) => transactions.push(v),
            Err(e) => errors.push(format!("Transactions row {}: {e}", r.id("_row"))),
        }
    }
    if missing > 0 {
        let subject = if missing == 1 {
            "transaction has"
        } else {
            "transactions have"
        };
        warnings.push(format!(
            "{missing} older {subject} no Tiller ID. Unchanged rows will be recognized on reimport."
        ))
    }
    let rules = reader.optional("AutoCat", &["Category", "Description Contains"])?;
    if !rules.is_empty() {
        warnings.push(format!(
            "{} AutoCat {} retained for reference. Recreate desired rules in Worth.",
            rules.len(),
            if rules.len() == 1 { "rule" } else { "rules" }
        ))
    }
    Ok(
        json!({"transactions":transactions,"accounts":accounts.into_values().collect::<Vec<_>>(),"balances":balances,"categories":categories,"rules":rules,"errors":errors,"warnings":warnings}),
    )
}
pub fn csv_preview(batch: &Value, l: &Ledger) -> Result<Value> {
    let mut reader = csv::Reader::from_reader(
        batch
            .s("csv_text")
            .trim_start_matches('\u{feff}')
            .as_bytes(),
    );
    if reader.headers()?.len() > MAX_COLUMNS || reader.headers()?.iter().any(|h| h.len() > 1024) {
        bail!("CSV has too many columns or an overly long header")
    }
    let headers = reader
        .headers()?
        .iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    if headers.is_empty()
        || headers.iter().any(|v| v.trim().is_empty())
        || headers.iter().collect::<HashSet<_>>().len() != headers.len()
    {
        bail!("CSV must have unique, nonblank headers")
    }
    let aliases = [
        ("date", vec!["date", "transaction date", "posted date"]),
        (
            "description",
            vec!["description", "merchant", "payee", "name"],
        ),
        ("amount", vec!["amount"]),
        ("category", vec!["category", "category name", "categories"]),
        ("account", vec!["account", "account name"]),
        ("type", vec!["transaction type", "type"]),
        ("notes", vec!["notes", "memo"]),
    ];
    let settings = &batch["settings"];
    let currency = if settings.s("currency").is_empty() {
        "USD"
    } else {
        settings.s("currency")
    };
    if !domain::CURRENCIES.contains(&currency) {
        bail!("Choose a supported currency")
    };
    let mut mapping = json!({});
    for (k, names) in aliases {
        mapping[k] = if settings["headers"].get(k).is_some() {
            settings["headers"][k].clone()
        } else {
            json!(
                headers
                    .iter()
                    .find(|h| names.contains(&h.trim().to_lowercase().as_str()))
            )
        };
    }
    let mut errors = vec![];
    for k in ["date", "description", "amount"] {
        if !headers.iter().any(|h| h == mapping.s(k)) {
            errors.push(format!("Map the required {k} column"))
        }
    }
    if !errors.is_empty() {
        return Ok(
            json!({"headers":headers,"mapping":mapping,"rows":[],"errors":errors,"source_categories":[]}),
        );
    }
    let mut rows = vec![];
    let mut occurrences = HashMap::<String, usize>::new();
    let mut source_categories = HashSet::new();
    let mut imported = HashSet::new();
    let mut posted = HashSet::new();
    for t in &l.transactions {
        if t.s("source") == "import" {
            imported.insert(t.s("source_transaction_id"));
        }
        if t.id("parent_id") == 0 && t.s("iso_currency_code") == currency {
            posted.insert((t.s("date"), t.dec("amount")));
        }
    }
    for (index, r) in reader.records().enumerate() {
        let r = r?;
        if index >= MAX_ROWS || r.iter().any(|cell| cell.len() > MAX_CELL_BYTES) {
            bail!("CSV exceeds 60,000 rows or contains a field over 128 KiB")
        }
        if r.iter().all(|s| s.trim().is_empty()) {
            continue;
        }
        let result: Result<Value> = (|| {
            let value = |k: &str| {
                headers
                    .iter()
                    .position(|h| h == mapping.s(k))
                    .and_then(|i| r.get(i))
                    .unwrap_or("")
                    .trim()
            };
            let day = NaiveDate::parse_from_str(value("date"), "%m/%d/%Y")
                .or_else(|_| NaiveDate::parse_from_str(value("date"), "%Y-%m-%d"))?;
            let name = value("description");
            if name.is_empty() {
                bail!("Description is required")
            };
            let mut amount = money(value("amount"))?;
            match value("type").to_lowercase().as_str() {
                "credit" => amount = -amount.abs(),
                "debit" => amount = amount.abs(),
                _ => {}
            }
            if settings.s("reverse_sign") == "1" {
                amount = -amount
            }
            let identity = format!(
                "{day}|{name}|{}|{}|{currency}",
                fixed(amount),
                value("account")
            );
            let count = occurrences.entry(identity.clone()).or_default();
            *count += 1;
            let source_id = domain::hash(&format!("{identity}|{count}"));
            let existing = imported.contains(source_id.as_str());
            let duplicate = *count > 1 || posted.contains(&(day.to_string().as_str(), amount));
            source_categories.insert(value("category").to_string());
            Ok(
                json!({"number":index+2,"date":day,"name":name,"amount":fixed(amount),"source_account_name":if value("account").is_empty(){None}else{Some(value("account"))},"source_category":value("category"),"notes":value("notes"),"iso_currency_code":currency,"source_transaction_id":source_id,"existing":existing,"duplicate":duplicate}),
            )
        })();
        match result {
            Ok(row) => rows.push(row),
            Err(e) => {
                errors.push(format!("Row {}: {e}", index + 2));
                rows.push(json!({"number":index+2,"error":e.to_string()}));
            }
        }
    }
    if rows.is_empty() {
        errors.push("CSV has no transaction rows".to_string());
    }
    let mut source_categories = source_categories
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    source_categories.sort();
    Ok(
        json!({"headers":headers,"mapping":mapping,"rows":rows,"errors":errors,"source_categories":source_categories}),
    )
}
fn array(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}
pub async fn tiller_preview(conn: &mut PgConnection, batch: &Value, l: &Ledger) -> Result<Value> {
    let data: Value = serde_json::from_str(batch.s("csv_text"))?;
    let settings = &batch["settings"];
    let currency = if settings.s("currency").is_empty() {
        "USD"
    } else {
        settings.s("currency")
    };
    if !domain::CURRENCIES.contains(&currency) {
        bail!("Choose a supported currency")
    }
    let previous: Vec<Value> = sqlx::query_scalar(
        "SELECT settings FROM import_batches
         WHERE user_id = $1 AND imported_at IS NOT NULL AND settings->>'format' = 'tiller'
         ORDER BY imported_at, id",
    )
    .bind(l.user)
    .fetch_all(&mut *conn)
    .await?;
    let institutions: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('account_id',a.id,'institution',i.name)
         FROM accounts a JOIN plaid_items p ON p.id=a.plaid_item_id
         JOIN institutions i ON i.id=p.institution_id WHERE a.user_id=$1",
    )
    .bind(l.user)
    .fetch_all(&mut *conn)
    .await?;
    preview_workbook(&data, settings, currency, l, &previous, &institutions)
}

fn preview_workbook(
    data: &Value,
    settings: &Value,
    currency: &str,
    l: &Ledger,
    previous: &[Value],
    institutions: &[Value],
) -> Result<Value> {
    let mut saved = json!({});
    let mut category_mapping = json!({});
    for b in previous {
        for (k, v) in b["accounts"].as_object().into_iter().flatten() {
            if v != "new" {
                saved[k] = v.clone()
            }
        }
        for (k, v) in b["manual_asset_mapping"].as_object().into_iter().flatten() {
            saved[k] = json!(format!(
                "asset:{}",
                v.as_i64()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| v.as_str().unwrap_or("").to_string())
            ))
        }
        for (k, v) in b["category_mapping"].as_object().into_iter().flatten() {
            category_mapping[k] = v.clone()
        }
    }
    // Build the lookup tables once per workbook. Keep ledger order for duplicate reasons.
    let mut by_source = HashMap::new();
    let mut provider_ids = HashSet::new();
    let mut by_amount = HashMap::<Decimal, Vec<&Value>>::new();
    let mut category_ids = HashMap::<&str, HashSet<i64>>::new();
    for t in &l.transactions {
        if t.id("parent_id") == 0 && t.s("iso_currency_code") == currency {
            by_amount.entry(t.dec("amount")).or_default().push(t);
        }
        if t.s("source") != "import" {
            continue;
        }
        by_source.entry(t.s("source_transaction_id")).or_insert(t);
        provider_ids.insert(t["raw_payload"]["tiller"].s("Transaction ID"));
        let name = t["raw_payload"].s("import_category");
        if t.s("category_origin") == "import"
            && t.id("category_id") != 0
            && !name.is_empty()
            && category_mapping[name].is_null()
        {
            category_ids
                .entry(name)
                .or_default()
                .insert(t.id("category_id"));
        }
    }
    for (name, ids) in category_ids {
        if ids.len() == 1 {
            category_mapping[name] = json!(ids.iter().next().unwrap().to_string());
        }
    }
    let mut sources = array(&data["accounts"]);
    let mut errors = array(&data["errors"]);
    let mut previous_currencies = std::collections::BTreeSet::new();
    let mut selections = json!({});
    for source in &mut sources {
        let key = source.s("key").to_string();
        let known = l
            .accounts
            .iter()
            .find(|a| a.s("import_source_key") == format!("tiller:{key}"))
            .map(|a| a.id("id").to_string())
            .or_else(|| {
                let s = saved.s(&key);
                if s.starts_with("asset:")
                    && l.assets
                        .iter()
                        .any(|a| s == format!("asset:{}", a.id("id")))
                {
                    Some(s.to_string())
                } else {
                    None
                }
            });
        let old = saved.s(&key);
        let available_old = old == "transactions_only"
            || l.accounts.iter().any(|a| a.id("id").to_string() == old)
            || l.assets
                .iter()
                .any(|a| format!("asset:{}", a.id("id")) == old);
        let mut suggestion = None;
        if key.starts_with("manual:") && source.s("class") == "Asset" && !source.flag("hidden") {
            let matches = l
                .assets
                .iter()
                .filter(|a| {
                    a.s("currency") == currency
                        && domain::normalize(a.s("name")) == domain::normalize(source.s("name"))
                })
                .collect::<Vec<_>>();
            if matches.len() == 1 {
                suggestion = Some(format!("asset:{}", matches[0].id("id")))
            }
        }
        if suggestion.is_none() {
            let name = domain::normalize(source.s("name"));
            let mask = source
                .s("mask")
                .chars()
                .rev()
                .take(4)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>();
            let eligible = l
                .accounts
                .iter()
                .filter(|a| {
                    a.id("plaid_item_id") != 0
                        && a.s("iso_currency_code") == currency
                        && (source.s("class").is_empty()
                            || (["credit", "loan"].contains(&a.s("account_type"))
                                == (source.s("class") == "Liability")))
                        && (key.starts_with("legacy:")
                            || a.s("import_source_key").is_empty()
                            || a.s("import_source_key") == format!("tiller:{key}"))
                })
                .filter(|a| {
                    if key.starts_with("legacy:") {
                        ![
                            "checking",
                            "savings",
                            "credit card",
                            "mortgage loan",
                            "imported account",
                        ]
                        .contains(&name.as_str())
                            && [a.s("name"), a.s("official_name")]
                                .iter()
                                .any(|s| domain::normalize(s) == name)
                    } else {
                        mask.len() == 4
                            && mask.chars().all(|c| c.is_ascii_digit())
                            && a.s("mask") == mask
                            && !source.s("institution").is_empty()
                            && institutions.iter().any(|i| {
                                i.id("account_id") == a.id("id")
                                    && domain::normalize(i.s("institution"))
                                        == domain::normalize(source.s("institution"))
                            })
                    }
                })
                .collect::<Vec<_>>();
            if eligible.len() == 1 {
                suggestion = Some(eligible[0].id("id").to_string())
            }
        }
        let requested = settings["accounts"].s(&key);
        let selection = if requested == "new" && known.is_some() {
            known.clone().unwrap()
        } else if !requested.is_empty() {
            requested.to_string()
        } else if let Some(known) = &known {
            known.clone()
        } else if available_old {
            old.to_string()
        } else if let Some(s) = suggestion {
            s
        } else if !source.s("latest_at").is_empty() {
            "new".to_string()
        } else {
            "transactions_only".to_string()
        };
        if known.as_ref().is_some_and(|k| k != &selection) {
            errors.push(json!(format!(
                "{} was previously imported. Keep its existing account mapping.",
                source.s("name")
            )))
        }
        if !["new", "transactions_only"].contains(&selection.as_str()) {
            if let Some(asset) = l
                .assets
                .iter()
                .find(|a| format!("asset:{}", a.id("id")) == selection)
            {
                if asset.s("currency") != currency
                    || source.s("class") != "Asset"
                    || source.flag("hidden")
                {
                    errors.push(json!(format!(
                        "{} must be a visible asset in {currency} to map to {}.",
                        source.s("name"),
                        asset.s("name")
                    )))
                }
            } else if let Some(account) = l
                .accounts
                .iter()
                .find(|a| a.id("id").to_string() == selection)
            {
                let wrong_currency = account.s("iso_currency_code") != currency;
                if wrong_currency && known.is_some() {
                    previous_currencies.insert(account.s("iso_currency_code"));
                }
                if (wrong_currency && known.is_none())
                    || (!source.s("class").is_empty()
                        && (["credit", "loan"].contains(&account.s("account_type"))
                            != (source.s("class") == "Liability")))
                {
                    errors.push(json!(format!(
                        "{} has a different currency or asset/liability classification.",
                        account.s("name")
                    )))
                }
                if !account.s("import_source_key").is_empty()
                    && account.s("import_source_key") != format!("tiller:{key}")
                    && !key.starts_with("legacy:")
                {
                    errors.push(json!(format!(
                        "{} is mapped to another Tiller account.",
                        account.s("name")
                    )))
                }
            } else {
                errors.push(json!(format!(
                    "Choose an available destination for {}.",
                    source.s("name")
                )))
            }
        }
        selections[&key] = json!(selection);
        source["selection"] = selections[&key].clone();
        source["mapping_note"] = json!(if known.is_some() || available_old {
            "Saved account choice"
        } else {
            "Review suggested destination"
        });
    }
    let mut daily = BTreeMap::<(String, String), Value>::new();
    for b in array(&data["balances"]) {
        let key = (b.s("account_key").to_string(), b.s("date").to_string());
        if daily.get(&key).is_none_or(|old| {
            (b.dec("timestamp"), b.id("row")) > (old.dec("timestamp"), old.id("row"))
        }) {
            daily.insert(key, b);
        }
    }
    let snapshots = l
        .snapshots
        .iter()
        .map(|s| (s.id("account_id"), s.s("as_of_date")))
        .collect::<HashSet<_>>();
    let valuations = l
        .valuations
        .iter()
        .map(|v| (v.id("manual_asset_id"), v.s("valued_on")))
        .collect::<HashSet<_>>();
    let mut targets = HashMap::<String, HashSet<String>>::new();
    let mut balance_rows = vec![];
    for b in daily.values() {
        let selection = selections.s(b.s("account_key"));
        if !["new", "transactions_only"].contains(&selection) {
            targets
                .entry(selection.to_string())
                .or_default()
                .insert(b.s("account_key").to_string());
        }
        let status = if let Some(id) = selection
            .strip_prefix("asset:")
            .and_then(|s| s.parse::<i64>().ok())
        {
            let amount = b.dec("balance");
            if amount < Decimal::ZERO || amount.round_dp(2) != amount {
                errors.push(json!(format!("Asset valuation on {} requires a nonnegative amount with at most two decimal places.",b.s("date"))))
            }
            if valuations.contains(&(id, b.s("date"))) {
                "existing_asset_valuations_preserved"
            } else {
                "new_asset_valuations"
            }
        } else if selection == "transactions_only" {
            "skipped_balances"
        } else if selection
            .parse::<i64>()
            .is_ok_and(|id| snapshots.contains(&(id, b.s("date"))))
        {
            "existing_daily_balances_preserved"
        } else {
            "new_balances"
        };
        let mut row = b.clone();
        row["status"] = json!(status);
        balance_rows.push(row);
    }
    if targets.values().any(|s| s.len() > 1) {
        errors.push(json!(
            "Two balance histories cannot share the same destination."
        ))
    }
    let mut rows = vec![];
    for mut row in array(&data["transactions"]) {
        let existing = by_source.get(row.s("source_transaction_id"));
        if let Some(t) = existing.filter(|t| t.s("iso_currency_code") != currency) {
            previous_currencies.insert(t.s("iso_currency_code"));
        }
        let provider_id = row["metadata"].s("Transaction ID");
        let conflict =
            existing.is_none() && !provider_id.is_empty() && provider_ids.contains(provider_id);
        let mapped = selections
            .s(row.s("account_key"))
            .parse::<i64>()
            .unwrap_or(0);
        let mut reason = None;
        for t in by_amount.get(&row.dec("amount")).into_iter().flatten() {
            if t.s("source_transaction_id") == row.s("source_transaction_id") {
                continue;
            }
            if mapped != 0
                && t.s("source") == "plaid"
                && t.id("account_id") == mapped
                && t.s("date") == row.s("date")
            {
                reason =
                    Some("Bank transaction has the same account, date and amount.".to_string());
                break;
            }
            let same = [t.s("name"), t.s("merchant_name")]
                .iter()
                .any(|name| domain::normalize(name) == domain::normalize(row.s("name")));
            if same
                && (t.s("date") == row.s("date")
                    || (t.s("source") == "plaid"
                        && (t.day("date") - row.day("date")).num_days().abs() <= 14))
            {
                reason = Some(format!(
                    "Existing transaction has the same amount and description ({}).",
                    t.s("date")
                ))
            }
        }
        if row.flag("file_duplicate") && reason.is_none() {
            reason = Some("Repeated source row in this workbook.".into())
        }
        if conflict {
            reason=Some("This Tiller ID has changed date, amount or account. Existing transaction kept; changed source row skipped.".into())
        }
        row["existing"] = json!(existing.is_some());
        row["conflict"] = json!(conflict);
        row["duplicate"] = json!(!conflict && reason.is_some());
        row["reason"] = json!(reason);
        rows.push(row);
    }
    if !previous_currencies.is_empty() {
        let expected = previous_currencies
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        errors.push(json!(format!(
            "Workbook currency ({currency}) differs from previously imported data ({expected}). Check the currency and update the preview."
        )));
    }
    let mut summary = json!({"transactions":rows.len(),"ready":rows.iter().filter(|r|!r.flag("existing")&&!r.flag("duplicate")&&!r.flag("conflict")).count(),"already_imported":rows.iter().filter(|r|r.flag("existing")).count(),"duplicates":rows.iter().filter(|r|r.flag("duplicate")&&!r.flag("existing")).count(),"changed_transactions":rows.iter().filter(|r|r.flag("conflict")).count(),"daily_balances":balance_rows.len(),"balance_observations":array(&data["balances"]).len(),"accounts":sources.len(),"categories":array(&data["categories"]).len()});
    for b in &balance_rows {
        let key = b.s("status");
        let count = summary[key].as_u64().unwrap_or(0);
        summary[key] = json!(count + 1)
    }
    Ok(
        json!({"rows":rows,"accounts":sources,"balances":balance_rows,"selections":selections,"errors":errors,"warnings":data["warnings"],"rules":data["rules"],"categories":data["categories"],"summary":summary,"category_mapping":category_mapping,"first_import":previous.is_empty()}),
    )
}
async fn commit_csv(
    conn: &mut PgConnection,
    batch: &Value,
    l: &Ledger,
    p: &Value,
) -> Result<Value> {
    let preview = csv_preview(batch, l)?;
    if !array(&preview["errors"]).is_empty() {
        bail!("Fix invalid rows and header mappings before importing")
    };
    let selected = array(&p["include_duplicates"])
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string())
        })
        .collect::<HashSet<_>>();
    let mut count = 0;
    let mut duplicate_count = 0;
    for row in array(&preview["rows"]) {
        if !should_import(
            row.flag("existing"),
            false, // CSV identities are derived from the row, not a provider ID.
            row.flag("duplicate"),
            selected.contains(&row.id("number").to_string()),
        ) {
            continue;
        }
        let category = batch["settings"]["categories"][row.s("source_category")]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok());
        if category.is_some_and(|id| l.category(id).is_none()) {
            bail!("Category mapping is unavailable")
        };
        let mut attrs = crate::actions::select(
            &row,
            &[
                "date",
                "name",
                "amount",
                "source_account_name",
                "notes",
                "iso_currency_code",
                "source_transaction_id",
            ],
        );
        attrs["source"] = json!("import");
        attrs["tags"] = json!(row.s("tags"));
        attrs["user_id"] = json!(l.user);
        attrs["duplicate"] = json!(row.flag("duplicate"));
        attrs["raw_payload"] = json!({"import_category":row["source_category"]});
        if let Some(category) = category {
            attrs["category_id"] = json!(category);
            attrs["category_locked"] = json!(true);
            attrs["category_origin"] = json!("import");
            attrs["category_reason"] = json!("Your CSV category mapping")
        };
        for rule in &l.rules {
            domain::apply_rule(rule, &mut attrs)
        }
        db::save(conn, "transactions", l.user, None, attrs).await?;
        count += 1;
        if row.flag("duplicate") {
            duplicate_count += 1
        }
    }
    if !p.s("profile_name").trim().is_empty() {
        let existing = db::rows(conn, "import_profiles", l.user)
            .await?
            .iter()
            .find(|v| v.s("name") == p.s("profile_name"))
            .map(|v| v.id("id"));
        let mut settings = batch["settings"].clone();
        if let Some(map) = settings.as_object_mut() {
            map.remove("source_filename");
            map.remove("encrypted_source");
        }
        settings["headers"] = preview["mapping"].clone();
        db::save(
            conn,
            "import_profiles",
            l.user,
            existing,
            json!({"name":p.s("profile_name"),"settings":settings}),
        )
        .await?;
    }
    domain::refresh(conn, l.user).await?;
    Ok(json!({"transactions":count,"duplicates":duplicate_count,"balances":0}))
}
fn increment(result: &mut Value, k: &str) {
    result[k] = json!(result[k].as_u64().unwrap_or(0) + 1)
}
async fn commit_tiller(conn: &mut PgConnection, batch: &Value, l: &Ledger) -> Result<Value> {
    let preview = tiller_preview(conn, batch, l).await?;
    if let Some(error) = array(&preview["errors"]).first() {
        bail!("{}", error.as_str().unwrap_or("Fix import errors"))
    };
    let rows = array(&preview["rows"]);
    let balances = array(&preview["balances"]);
    if rows.is_empty() && balances.is_empty() {
        bail!("Workbook has no transactions or balances")
    };
    let settings = &batch["settings"];
    let currency = settings.s("currency");
    let mut result = json!({"transactions":0,"balances":0,"accounts":0,"categories":0,"duplicates":0,"skipped":0,"changed_transactions":0,"already_imported":0,"skipped_duplicates":0,"asset_valuations":0,"existing_daily_balances_preserved":0,"existing_asset_valuations_preserved":0,"skipped_balances":0});
    let mut selections = preview["selections"].clone();
    let mut account_map = HashMap::<String, Option<i64>>::new();
    for source in array(&preview["accounts"]) {
        let selection = selections.s(source.s("key")).to_string();
        let id = if selection == "new" {
            let typ = if source.s("class") == "Liability" {
                if source.s("type").to_uppercase() == "CREDIT" {
                    "credit"
                } else {
                    "loan"
                }
            } else {
                match source.s("type").to_uppercase().as_str() {
                    "INDIVIDUAL" | "INVESTMENT" | "BROKERAGE_CASH" => "investment",
                    "CHECKING" | "SAVINGS" | "MONEY_MARKET" | "DIGITAL_WALLET" => "depository",
                    _ => "other",
                }
            };
            let a=db::save(conn,"accounts",l.user,None,json!({"import_source_key":format!("tiller:{}",source.s("key")),"name":source["name"],"mask":source.s("mask").chars().rev().take(4).collect::<String>().chars().rev().collect::<String>(),"account_type":typ,"iso_currency_code":currency,"net_worth_excluded":source.flag("hidden"),"import_metadata":source})).await?;
            increment(&mut result, "accounts");
            Some(a.id("id"))
        } else if selection == "transactions_only" || selection.starts_with("asset:") {
            None
        } else {
            let id = selection.parse::<i64>()?;
            let a = l
                .account(id)
                .ok_or_else(|| anyhow::anyhow!("Account is unavailable"))?;
            if a.s("import_source_key").is_empty() && !source.s("key").starts_with("legacy:") {
                db::save(conn,"accounts",l.user,Some(id),json!({"import_source_key":format!("tiller:{}",source.s("key")),"import_metadata":source})).await?;
            }
            Some(id)
        };
        if let Some(id) = id {
            selections[source.s("key")] = json!(id.to_string())
        }
        account_map.insert(source.s("key").to_string(), id);
    }
    let importable = |r: &Value| {
        should_import(
            r.flag("existing"),
            r.flag("conflict"),
            r.flag("duplicate"),
            settings.s("include_duplicates") == "1",
        )
    };
    let needed = rows
        .iter()
        .filter(|r| importable(r))
        .map(|r| r.s("category"))
        .collect::<HashSet<_>>();
    let mut mapping = preview["category_mapping"].clone();
    let mut categories = l.categories.clone();
    for source in array(&preview["categories"]) {
        if !preview.flag("first_import") && !needed.contains(source.s("name")) {
            continue;
        }
        let existing_id = mapping.s(source.s("name")).parse::<i64>().unwrap_or(0);
        if categories
            .iter()
            .any(|c| c.id("id") == existing_id && c.id("user_id") == l.user)
        {
            continue;
        }
        let parent = if !source.s("group").is_empty() && source.s("group") != source.s("name") {
            let found = categories
                .iter()
                .find(|c| {
                    c.id("user_id") == l.user
                        && c.s("name") == source.s("group")
                        && c.id("parent_id") == 0
                })
                .map(|c| c.id("id"));
            Some(if let Some(id) = found {
                id
            } else {
                let c = db::save(
                    conn,
                    "categories",
                    l.user,
                    None,
                    json!({"name":source.s("group")}),
                )
                .await?;
                let id = c.id("id");
                categories.push(c);
                increment(&mut result, "categories");
                id
            })
        } else {
            None
        };
        let found = categories
            .iter()
            .find(|c| {
                c.id("user_id") == l.user
                    && c.s("name") == source.s("name")
                    && c.id("parent_id") == parent.unwrap_or(0)
            })
            .map(|c| c.id("id"));
        let id = if let Some(id) = found {
            id
        } else {
            let c = db::save(
                conn,
                "categories",
                l.user,
                None,
                json!({"name":source.s("name"),"parent_id":parent}),
            )
            .await?;
            let id = c.id("id");
            categories.push(c);
            increment(&mut result, "categories");
            id
        };
        mapping[source.s("name")] = json!(id.to_string());
    }
    for row in &rows {
        if !importable(row) {
            increment(&mut result, "skipped");
            increment(
                &mut result,
                if row.flag("existing") {
                    "already_imported"
                } else if row.flag("conflict") {
                    "changed_transactions"
                } else {
                    "skipped_duplicates"
                },
            );
            continue;
        }
        let mut attrs = crate::actions::select(
            row,
            &[
                "date",
                "name",
                "amount",
                "source_account_name",
                "source_transaction_id",
                "original_description",
                "notes",
                "tags",
                "hidden",
                "transfer",
            ],
        );
        attrs["source"] = json!("import");
        attrs["tags"] = json!(row.s("tags"));
        attrs["account_id"] = json!(account_map[row.s("account_key")]);
        attrs["iso_currency_code"] = json!(currency);
        attrs["category_id"] = json!(mapping.s(row.s("category")).parse::<i64>().ok());
        attrs["category_locked"] = json!(true);
        attrs["category_origin"] = json!("import");
        attrs["category_reason"] = json!("Your Tiller category");
        attrs["duplicate"] = json!(row.flag("duplicate"));
        attrs["classification_override"] = json!(true);
        attrs["classification_origin"] = json!("import");
        attrs["classification_reason"] = json!("Your Tiller category type");
        attrs["raw_payload"] = json!({"import_category":row["category"],"tiller":row["metadata"],"import_duplicate_reason":row["reason"]});
        db::save(conn, "transactions", l.user, None, attrs).await?;
        increment(&mut result, "transactions");
        if row.flag("duplicate") {
            increment(&mut result, "duplicates")
        }
    }
    let mut changed_accounts = HashSet::new();
    let mut changed_assets = HashSet::new();
    for b in balances {
        let selection = selections.s(b.s("account_key"));
        if let Some(asset) = selection
            .strip_prefix("asset:")
            .and_then(|s| s.parse::<i64>().ok())
        {
            let count=sqlx::query("INSERT INTO asset_valuations(manual_asset_id,value,valued_on) VALUES($1,$2,$3) ON CONFLICT(manual_asset_id,valued_on) DO NOTHING").bind(asset).bind(b.dec("balance")).bind(b.day("date")).execute(&mut *conn).await?.rows_affected();
            increment(
                &mut result,
                if count > 0 {
                    "asset_valuations"
                } else {
                    "existing_asset_valuations_preserved"
                },
            );
            changed_assets.insert(asset);
        } else if let Some(account) = account_map[b.s("account_key")] {
            // commit_tiller rebuilds the preview against this transaction's ledger.
            if b.s("status") == "existing_daily_balances_preserved" {
                increment(&mut result, "existing_daily_balances_preserved")
            } else {
                db::save(conn,"balance_snapshots",l.user,None,json!({"account_id":account,"as_of_date":b["date"],"current_balance":b["balance"],"iso_currency_code":currency,"import_metadata":b})).await?;
                increment(&mut result, "balances");
                changed_accounts.insert(account);
            }
        } else {
            increment(&mut result, "skipped_balances")
        }
    }
    for id in changed_accounts {
        let account = db::owned(conn, "accounts", l.user, id).await?;
        if account.id("plaid_item_id") != 0 {
            continue;
        }
        let latest:Value=sqlx::query_scalar("SELECT to_jsonb(s) FROM balance_snapshots s WHERE user_id=$1 AND account_id=$2 ORDER BY as_of_date DESC LIMIT 1").bind(l.user).bind(id).fetch_one(&mut *conn).await?;
        let mut metadata = account["import_metadata"].clone();
        metadata["as_of_date"] = latest["as_of_date"].clone();
        db::save(
            conn,
            "accounts",
            l.user,
            Some(id),
            json!({"current_balance":latest["current_balance"],"import_metadata":metadata}),
        )
        .await?;
    }
    for id in changed_assets {
        let asset = db::owned(conn, "manual_assets", l.user, id).await?;
        let latest:Value=sqlx::query_scalar("SELECT to_jsonb(v) FROM asset_valuations v WHERE manual_asset_id=$1 ORDER BY valued_on DESC LIMIT 1").bind(id).fetch_one(&mut *conn).await?;
        if latest.s("valued_on") > asset.s("valued_on") {
            db::save(
                conn,
                "manual_assets",
                l.user,
                Some(id),
                json!({"value":latest["value"],"valued_on":latest["valued_on"]}),
            )
            .await?;
        }
    }
    Ok(
        json!({"result":result,"accounts":selections,"category_mapping":mapping,"summary":preview["summary"],"warnings":preview["warnings"],"autocat_reference":preview["rules"],"changed_source_rows":rows.iter().filter(|r|r.flag("conflict")).map(|r|crate::actions::select(r,&["row","name","date","reason"])).collect::<Vec<_>>()}),
    )
}
fn source_aad(user: i64, id: i64) -> String {
    format!("worth:import:{user}:{id}")
}

pub(crate) fn open_preview(batch: &mut Value, key: &[u8; 32]) -> Result<()> {
    // Older previews from the Rails transfer have no encryption marker.
    if batch["imported_at"].is_null() && batch["settings"].flag("encrypted_source") {
        let text = crate::protected::decrypt(
            key,
            batch.s("csv_text"),
            &source_aad(batch.id("user_id"), batch.id("id")),
        )
        .map_err(|_| {
            anyhow::anyhow!("This preview could not be opened. Upload the original file again.")
        })?;
        batch["csv_text"] = Value::String(text);
    }
    Ok(())
}

pub async fn handle(state: &AppState, user: i64, path: &str, input: Input) -> Result<Response> {
    let p = &input.params;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    if path == "/imports" {
        let (name, bytes) = input
            .uploads
            .get("file")
            .ok_or_else(|| anyhow::anyhow!("Choose a CSV or XLSX file"))?;
        let (text, mut settings) = if name.to_lowercase().ends_with(".xlsx") {
            let bytes = bytes.clone();
            static WORKBOOK_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
            let slot = WORKBOOK_SLOT.try_acquire().map_err(|_| {
                anyhow::anyhow!("Another workbook is processing. Try again shortly.")
            })?;
            let data = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                read_tiller(bytes)
            })
            .await??;
            (
                data.to_string(),
                json!({"format":"tiller","currency":"USD","include_duplicates":"1"}),
            )
        } else {
            if !name.to_ascii_lowercase().ends_with(".csv") {
                bail!("Choose a CSV or XLSX file")
            }
            if bytes.len() > 5 * 1024 * 1024 {
                bail!("Use a UTF-8 CSV under 5 MB")
            };
            let text = String::from_utf8(bytes.clone())?;
            if text.contains('\0') {
                bail!("Choose a UTF-8 CSV file")
            }
            let settings = if p.id("profile_id") != 0 {
                db::owned(&mut tx, "import_profiles", user, p.id("profile_id")).await?["settings"]
                    .clone()
            } else {
                json!({"currency":"USD"})
            };
            (text, settings)
        };
        let filename: String = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(name)
            .chars()
            .filter(|c| !c.is_control())
            .take(255)
            .collect();
        settings["source_filename"] = json!(filename);
        settings["encrypted_source"] = json!(true);
        // Allocate the row first to bind the ciphertext to this exact preview.
        let batch = db::save(
            &mut tx,
            "import_batches",
            user,
            None,
            json!({"csv_text":"","settings":settings}),
        )
        .await?;
        let encrypted = crate::protected::encrypt(
            &state.encryption_key,
            &text,
            &source_aad(user, batch.id("id")),
        )?;
        sqlx::query("UPDATE import_batches SET csv_text=$1 WHERE id=$2 AND user_id=$3")
            .bind(encrypted)
            .bind(batch.id("id"))
            .bind(user)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(web::redirect(
            &format!("/imports/{}", batch.id("id")),
            "Review your import before saving.",
        ));
    }
    if let Some(source) = path.strip_suffix("/discard") {
        let id = source
            .strip_prefix("/imports/")
            .unwrap_or("")
            .parse::<i64>()?;
        let deleted = sqlx::query(
            "DELETE FROM import_batches WHERE user_id=$1 AND id=$2
            AND imported_at IS NULL AND preview_expires_at>now()",
        )
        .bind(user)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if deleted.rows_affected() != 1 {
            bail!("That preview is no longer available.")
        }
        tx.commit().await?;
        return Ok(web::redirect(
            "/imports/new",
            "Preview discarded. Your ledger is unchanged.",
        ));
    }
    let id = path
        .strip_prefix("/imports/")
        .unwrap_or("")
        .parse::<i64>()?;
    let mut batch = db::owned(&mut tx, "import_batches", user, id).await?;
    if !batch["imported_at"].is_null() {
        if p.get("commit_import").is_some() {
            return Ok(web::redirect(
                &format!("/imports/{id}"),
                "Already imported. No additional entries were created.",
            ));
        }
        bail!("This batch was already imported")
    };
    let tiller = batch["settings"].s("format") == "tiller";
    for key in if tiller {
        vec!["currency", "include_duplicates", "accounts"]
    } else {
        vec!["currency", "reverse_sign", "headers", "categories"]
    } {
        if !p[key].is_null() {
            batch["settings"][key] = p[key].clone()
        }
    }
    if !domain::CURRENCIES.contains(&batch["settings"].s("currency")) {
        bail!("Choose a supported currency")
    };
    if p.get("commit_import").is_some() {
        open_preview(&mut batch, &state.encryption_key)?;
        let l = Ledger::load(&mut tx, user).await?;
        if tiller {
            let receipt = commit_tiller(&mut tx, &batch, &l).await?;
            for (k, v) in receipt.as_object().unwrap() {
                batch["settings"][k] = v.clone()
            }
        } else {
            // A draft name belongs only to this preview. A later upload using the
            // saved mapping must not default to overwriting that profile.
            if let Some(settings) = batch["settings"].as_object_mut() {
                settings.remove("profile_name");
            }
            batch["settings"]["result"] = commit_csv(&mut tx, &batch, &l, p).await?;
        }
        if let Some(settings) = batch["settings"].as_object_mut() {
            settings.remove("encrypted_source");
        }
        batch["csv_text"] = json!("Imported (source file cleared)");
        batch["imported_at"] = json!(chrono::Utc::now().naive_utc());
    } else if !tiller && p["profile_name"].is_string() {
        batch["settings"]["profile_name"] = p["profile_name"].clone();
    }
    db::save(&mut tx, "import_batches", user, Some(id), batch).await?;
    tx.commit().await?;
    Ok(web::redirect(
        &format!("/imports/{id}"),
        if p.get("commit_import").is_some() {
            "Import completed."
        } else {
            "Import preview updated."
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_workbook_and_csv_limits() -> Result<()> {
        let mut book = Workbook::open(include_bytes!("../tests/fixtures/tiller.xlsx").to_vec())?;
        book.remaining_text = 1;
        assert!(book.table("Transactions", &[]).is_err());
        let mut book = Workbook::open(include_bytes!("../tests/fixtures/tiller.xlsx").to_vec())?;
        book.remaining_cells = 1;
        assert!(book.table("Transactions", &[]).is_err());
        let csv = format!(
            "Date,Description,Amount\n2026-01-01,{},1.00",
            "a".repeat(MAX_CELL_BYTES + 1)
        );
        assert!(csv_preview(&json!({"csv_text":csv}), &Ledger::default()).is_err());
        Ok(())
    }
    #[test]
    fn money_validates_grouping_before_removing_separators() {
        for (raw, expected) in [
            (" $1,234.5678 ", "1234.5678"),
            ("($1,234.56)", "-1234.56"),
            ("-$ 12.34", "-12.34"),
            ("$-12.34", "-12.34"),
            ("1 234.50", "1234.50"),
            (".50", "0.50"),
            ("−0.0012", "-0.0012"),
            ("1E-4", "0.0001"),
        ] {
            assert_eq!(
                money(raw).unwrap(),
                domain::amount(expected).unwrap(),
                "{raw}"
            );
        }
        for raw in [
            "12,34", "1,23.45", "1,234,56", "1 2", "3$4", "4.1,2", "(-5)", "1_2", "12.00001",
        ] {
            assert!(money(raw).is_err(), "accepted {raw}");
        }
    }

    #[test]
    fn invalid_excel_serials_return_row_errors_instead_of_panicking() {
        let epoch = domain::date("1899-12-30").unwrap();
        for serial in ["9223372036854775807", "-9223372036854775808", "1000000000"] {
            assert!(parse_date(serial, epoch).is_err());
        }
        assert_eq!(
            parse_date("45292.75", epoch).unwrap(),
            domain::date("2024-01-01").unwrap()
        );
    }

    #[test]
    fn csv_does_not_allow_empty_files_or_ambiguous_amounts() {
        for csv in [
            "Date,Description,Amount\n",
            "Date,Description,Amount\n2025-01-01,Store,\"12,34\"\n",
        ] {
            let preview = csv_preview(&json!({"csv_text":csv}), &Ledger::default()).unwrap();
            assert!(!preview["errors"].as_array().unwrap().is_empty());
        }
    }

    #[test]
    fn replay_recognizes_imports_and_preserves_existing_balances() {
        let data = json!({
            "accounts":[{"key":"checking","class":"Asset"}],
            "transactions":[
                {"source_transaction_id":"known","amount":"1","name":"Edited"},
                {"source_transaction_id":"changed","amount":"2","metadata":{"Transaction ID":"bank-1"}},
                {"source_transaction_id":"other","amount":"3.00","date":"2026-01-10","name":"Store"},
                {"source_transaction_id":"new","amount":"4","date":"2026-01-11","name":"Store"}
            ],
            "balances":[
                {"account_key":"checking","date":"2026-01-01","timestamp":"1","row":1,"balance":"110"},
                {"account_key":"checking","date":"2026-01-01","timestamp":"1","row":2,"balance":"120"},
                {"account_key":"checking","date":"2026-01-02","timestamp":"2","row":3,"balance":"100"}
            ]
        });
        let ledger = Ledger {
            accounts: vec![
                json!({"id":1,"import_source_key":"tiller:checking","iso_currency_code":"USD"}),
            ],
            snapshots: vec![
                json!({"account_id":1,"as_of_date":"2026-01-01","current_balance":"90"}),
            ],
            transactions: vec![
                json!({"source":"import","source_transaction_id":"known","iso_currency_code":"USD",
                       "raw_payload":{"tiller":{"Transaction ID":"bank-1"}}}),
                json!({"source":"plaid","iso_currency_code":"USD","amount":"3","date":"2026-01-03","name":"Store"}),
                json!({"source":"manual","iso_currency_code":"EUR","amount":"4","date":"2026-01-11","name":"Store"}),
                json!({"source":"manual","iso_currency_code":"USD","amount":"4","date":"2026-01-11","name":"Store","parent_id":7}),
            ],
            ..Default::default()
        };
        let preview = preview_workbook(&data, &json!({}), "USD", &ledger, &[], &[]).unwrap();
        assert_eq!(preview["errors"], json!([]));
        let summary = &preview["summary"];
        for key in [
            "already_imported",
            "changed_transactions",
            "duplicates",
            "ready",
            "existing_daily_balances_preserved",
            "new_balances",
        ] {
            assert_eq!(summary[key], 1, "{key}");
        }
        assert_eq!(preview["balances"][0]["balance"], "120");
        assert_eq!(preview["rows"][1]["conflict"], true);
        assert_eq!(preview["rows"][2]["duplicate"], true);

        let wrong_currency = preview_workbook(&data, &json!({}), "EUR", &ledger, &[], &[]).unwrap();
        let errors = wrong_currency["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].as_str().unwrap().contains("USD"));
        assert!(errors[0].as_str().unwrap().contains("EUR"));
    }
}
