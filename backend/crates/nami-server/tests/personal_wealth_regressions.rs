//! Household wealth figures must survive real statements, partial edits, interrupted imports and
//! restored backups without losing, doubling or inventing amounts.

mod common;

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use common::{
    build_analysis_test_state, mcp_call, mint_admin_cookie, mint_oauth_token_with_scope,
    CountingNoCallGemini, SyntheticMarket, TEST_HOST,
};
use nami_core::calendar::latest_market_date;
use nami_core::personal_wealth::PersonalWealthCollection;
use nami_core::traits::PersistenceStore;
use nami_server::build_router;
use serde_json::{json, Value};
use tower::ServiceExt;

const PASSCODE: &str = "wealth-regressions-passcode";
const DATE: &str = "2026-12-22";
const VIEW: &str = "as_of_date=2026-12-22&reporting_currency=JPY";
const BALANCES: &str = "dated_account_balances";
const HOLDINGS: &str = "latest_named_holdings";
const TRANSACTIONS: &str = "dated_transactions";

struct Household {
    app: axum::Router,
    cookie: String,
    store: Arc<dyn PersistenceStore>,
}

impl Household {
    async fn new() -> Self {
        let gemini = Arc::new(CountingNoCallGemini {
            calls: Arc::new(AtomicUsize::new(0)),
        });
        let mut state = build_analysis_test_state(Arc::new(SyntheticMarket), gemini, PASSCODE);
        state.config.personal_wealth_enabled = true;
        let store = state.store.clone();
        let app = build_router(state);
        let cookie = mint_admin_cookie(&app, PASSCODE).await;
        Self { app, cookie, store }
    }

    async fn send(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/{path}"))
            .header(header::HOST, TEST_HOST)
            .header(header::ORIGIN, format!("https://{TEST_HOST}"))
            .header(header::COOKIE, &self.cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes))),
        )
    }

    async fn ok(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, value) = self
            .send(method, &format!("personal-wealth/{path}"), body)
            .await;
        assert_eq!(status, StatusCode::OK, "{path}: {value}");
        value
    }

    async fn get(&self, path: &str) -> Value {
        self.ok(Method::GET, path, json!({})).await
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        self.ok(Method::POST, path, body).await
    }

    async fn refused(&self, method: Method, path: &str, body: Value) -> (StatusCode, String) {
        let (status, value) = self
            .send(method, &format!("personal-wealth/{path}"), body)
            .await;
        assert!(status.is_client_error(), "{path}: {status} {value}");
        (status, value.to_string())
    }

    /// Book-keeping account with a dated JPY value unless `extra` says otherwise.
    async fn account(&self, id: &str, kind: &str, value: f64, extra: Value) -> Value {
        let mut body = json!({
            "account_id": id, "name": id, "account_kind": kind, "currency": "JPY",
            "reported_value": value, "valuation_as_of": DATE,
        });
        for (key, value) in extra.as_object().into_iter().flatten() {
            body[key] = value.clone();
        }
        self.post("accounts", body).await
    }

    async fn preview(&self, shape: &str, text: &str, extra: Value) -> Value {
        let mut body = json!({
            "source_kind": "csv", "data_shape": shape, "source_label": "Statement",
            "balance_as_of_date": DATE, "raw_text": text,
        });
        for (key, value) in extra.as_object().into_iter().flatten() {
            body[key] = value.clone();
        }
        self.post("imports/preview", body).await
    }

    async fn apply(&self, preview: &Value) -> Value {
        let id = preview["preview_id"].as_str().unwrap();
        let body = json!({ "preview_id": id, "confirm_apply": true });
        self.post(&format!("imports/{id}/apply"), body).await
    }

    async fn import(&self, shape: &str, text: &str) -> Value {
        let preview = self.preview(shape, text, json!({})).await;
        self.apply(&preview).await;
        preview
    }

    async fn balance_sheet(&self) -> Value {
        self.get(&format!("balance-sheet?{VIEW}")).await
    }

    /// `(month, field)` of the cash-flow analysis.
    async fn month(&self, month: &str, field: &str) -> f64 {
        let analysis = self.get(&format!("cashflows/analyze?{VIEW}")).await;
        let months = analysis["months"].as_array().unwrap();
        months
            .iter()
            .find(|m| m["month"] == month)
            .map_or(0.0, |m| m[field].as_f64().unwrap())
    }
}

/// `name -> native value` of everything the balance sheet counts; debts are negative.
fn lines(balance_sheet: &Value) -> Vec<(String, f64)> {
    let mut lines: Vec<(String, f64)> = balance_sheet["inclusions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            let sign = if i["is_liability"] == true { -1.0 } else { 1.0 };
            (
                i["name"].as_str().unwrap().to_string(),
                sign * i["native_value"].as_f64().unwrap_or(f64::NAN),
            )
        })
        .collect();
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    lines
}

fn expected(rows: &[(&str, f64)]) -> Vec<(String, f64)> {
    let mut rows: Vec<(String, f64)> = rows.iter().map(|(n, v)| (n.to_string(), *v)).collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

fn issue_codes(preview: &Value) -> Vec<&str> {
    preview["diff"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .chain(preview["diff"]["warnings"].as_array().unwrap())
        .filter_map(|i| i["code"].as_str())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn imported_balance_files_keep_every_row_with_its_amount_and_side() {
    type Case<'a> = (&'a str, &'a str, &'a str, &'a [(&'a str, f64)]);
    let cases: [Case; 7] = [
        (
            "Japanese account names stay separate",
            BALANCES,
            "account,category,currency,balance\n生活口座,預金,JPY,100000\n貯蓄口座,預金,JPY,200000",
            &[("生活口座", 100_000.0), ("貯蓄口座", 200_000.0)],
        ),
        (
            "several holdings in one account",
            HOLDINGS,
            "date,account_id,name,kind,currency,amount\n2026-12-22,broker_a,Fund One,equity,JPY,100000\n2026-12-22,broker_a,Fund Two,equity,JPY,200000\n2026-12-22,broker_a,Cash part,bank_cash,JPY,1000",
            &[("Cash part", 1_000.0), ("Fund One", 100_000.0), ("Fund Two", 200_000.0)],
        ),
        (
            "number formats",
            BALANCES,
            "name,kind,currency,balance\nOverdraft,credit_card,JPY,\"(1,234)\"\nKanji,bank_cash,JPY,\"100,000円\"\nWide,bank_cash,JPY,￥100000\nTriangle,bank_cash,JPY,▲5000\nMinus,bank_cash,JPY,−6000",
            &[
                ("Overdraft", -1_234.0),
                ("Kanji", 100_000.0),
                ("Wide", 100_000.0),
                ("Triangle", -5_000.0),
                ("Minus", -6_000.0),
            ],
        ),
        (
            "debts and cash kinds",
            BALANCES,
            "name,kind,currency,balance\nStudent debt,manual_liability,JPY,1000000\nCar debt,Liability,JPY,2000000\nCard,credit_card,JPY,50000\nBroker cash,brokerage_cash,JPY,300000",
            &[
                ("Student debt", -1_000_000.0),
                ("Car debt", -2_000_000.0),
                ("Card", -50_000.0),
                ("Broker cash", 300_000.0),
            ],
        ),
        (
            "tab-separated file with an empty first cell",
            BALANCES,
            "institution\tname\tkind\tcurrency\tbalance\nA Bank\tSavings\tbank_cash\tJPY\t1000\n\tWallet\tbank_cash\tJPY\t50000",
            &[("Savings", 1_000.0), ("Wallet", 50_000.0)],
        ),
        (
            "semicolon file with decimal commas",
            BALANCES,
            "name;kind;currency;balance\nSavings;bank_cash;EUR;1.234,56",
            &[("Savings", 1_234.56)],
        ),
        (
            "line break inside a quoted name",
            BALANCES,
            "name,kind,currency,balance\n\"Joint\naccount\",bank_cash,JPY,1000\nOther,bank_cash,JPY,2000",
            &[("Joint account", 1_000.0), ("Other", 2_000.0)],
        ),
    ];
    for (case, shape, text, rows) in cases {
        let hh = Household::new().await;
        let preview = hh.import(shape, text).await;
        assert_eq!(
            lines(&hh.balance_sheet().await),
            expected(rows),
            "{case}: {}",
            preview["diff"]
        );
    }
}

#[tokio::test]
async fn rows_the_import_cannot_read_are_refused_and_named_instead_of_guessed() {
    let hh = Household::new().await;
    let preview = hh
        .import(
            BALANCES,
            "name,kind,currency,balance\nGood,bank_cash,JPY,1000\nUnreadable,bank_cash,JPY,about 5k\nForeign,bank_cash,KRW,500000",
        )
        .await;
    assert_eq!(
        issue_codes(&preview),
        ["unreadable_amount", "unsupported_currency"]
    );
    assert_eq!(preview["diff"]["skipped_rows"], 2);
    let sheet = hh.balance_sheet().await;
    assert_eq!(lines(&sheet), expected(&[("Good", 1_000.0)]));
    assert_eq!(sheet["unknown_value_count"], 0);

    let hh = Household::new().await;
    let preview = hh
        .import(
            TRANSACTIONS,
            "date,description,category,amount,currency\n2026/10/05,A,Food,-10000,JPY\n2026年11月2日,B,Food,-30000,JPY\nlast Tuesday,C,Food,-50000,JPY\n2026-11-03,D,Travel,-500000,KRW",
        )
        .await;
    assert_eq!(
        issue_codes(&preview),
        ["unrecognized_date", "unsupported_currency"]
    );
    assert_eq!(hh.month("2026-10", "actual_spending").await, 10_000.0);
    assert_eq!(hh.month("2026-11", "actual_spending").await, 30_000.0);
    assert_eq!(hh.month("2026-12", "actual_spending").await, 0.0);
}

#[tokio::test]
async fn a_new_statement_updates_the_saved_account_without_resetting_it() {
    for text in [
        "account_id,name,balance\nloan,Home Loan,29900000",
        "name,balance\nHome Loan,29900000",
        "name,kind,balance\nHome Loan,mortgage,29900000",
    ] {
        let hh = Household::new().await;
        hh.account(
            "loan",
            "mortgage",
            30_000_000.0,
            json!({
                "name": "Home Loan", "tags": ["home"], "notes": "keep",
                "valuation_as_of": "2026-11-30",
                "mortgage_terms": {"interest_rate_apr": 0.01, "monthly_payment": 90000, "remaining_months": 360},
            }),
        )
        .await;
        hh.import(BALANCES, text).await;
        assert_eq!(
            lines(&hh.balance_sheet().await),
            expected(&[("Home Loan", -29_900_000.0)]),
            "{text}"
        );
        let saved = hh.get("accounts/loan").await;
        assert_eq!(saved["account_kind"], "mortgage", "{text}");
        assert_eq!(saved["mortgage_terms"]["monthly_payment"], 90000.0);
        assert_eq!(saved["tags"], json!(["home"]));
        assert_eq!(saved["notes"], "keep");
    }
}

#[tokio::test]
async fn transactions_are_classified_by_sign_and_whole_words() {
    let hh = Household::new().await;
    hh.import(
        TRANSACTIONS,
        "date,description,category,amount,currency\n2026-11-01,,Income tax,-100000,JPY\n2026-11-01,,Interest income,5000,JPY\n2026-11-01,,Taxi,-3000,JPY\n2026-11-01,,Coffee,-500,JPY\n2026-11-01,,Bonus,800000,JPY\n2026-11-01,,Dividends,20000,JPY\n2026-11-01,PAYROLL,,400000,JPY",
    )
    .await;
    assert_eq!(hh.month("2026-11", "income").await, 1_225_000.0);
    assert_eq!(hh.month("2026-11", "actual_spending").await, 103_500.0);
}

#[tokio::test]
async fn an_account_matched_by_name_is_updated_and_never_proposed_for_removal() {
    let hh = Household::new().await;
    hh.account(
        "bank1",
        "bank_cash",
        1_000_000.0,
        json!({"name": "Main Bank"}),
    )
    .await;
    hh.account("old", "bank_cash", 5.0, json!({"name": "Closed account"}))
        .await;
    let preview = hh
        .preview(
            BALANCES,
            "name,kind,balance\nMain Bank,bank_cash,1200000",
            json!({"allow_removals_proposal": true}),
        )
        .await;
    assert_eq!(preview["proposed_removal_ids"], json!(["old"]));
    let id = preview["preview_id"].as_str().unwrap();
    let applied = hh
        .post(
            &format!("imports/{id}/apply"),
            json!({"preview_id": id, "confirm_apply": true, "allow_removals": true, "confirm_removals": true}),
        )
        .await;
    assert_eq!(
        lines(&hh.balance_sheet().await),
        expected(&[("Main Bank", 1_200_000.0)])
    );
    let audit = applied["audit_id"].as_str().unwrap();
    hh.post(&format!("imports/{audit}/revert"), json!({})).await;
    assert_eq!(
        lines(&hh.balance_sheet().await),
        expected(&[("Main Bank", 1_000_000.0), ("Closed account", 5.0)])
    );
}

#[tokio::test]
async fn overlapping_statements_count_each_transaction_once() {
    let hh = Household::new().await;
    hh.import(
        TRANSACTIONS,
        "date,description,category,amount\n2026-11-01,Rent,Housing,-100000\n2026-11-10,Food,Food,-20000",
    )
    .await;
    let second = "date,description,category,amount\n2026-11-01,Rent,Housing,-100000\n2026-11-10,Food,Food,-20000\n2026-11-20,Gas,Utilities,-5000";
    let preview = hh.import(TRANSACTIONS, second).await;
    assert!(issue_codes(&preview).contains(&"probable_duplicate"));
    assert_eq!(hh.month("2026-11", "actual_spending").await, 125_000.0);

    // Two equal purchases on one day are real when the user says so.
    let preview = hh
        .preview(
            TRANSACTIONS,
            "date,description,category,amount\n2026-11-10,Food,Food,-20000",
            json!({"include_probable_duplicates": true}),
        )
        .await;
    hh.apply(&preview).await;
    assert_eq!(hh.month("2026-11", "actual_spending").await, 145_000.0);
}

#[tokio::test]
async fn oversized_imports_are_refused_with_the_limit_and_the_largest_allowed_one_works() {
    let file = |rows: usize| {
        let mut text = String::from("date,description,category,amount\n");
        for i in 0..rows {
            text.push_str(&format!("2026-11-{:02},Shop {i},Food,-1000\n", 1 + i % 28));
        }
        text
    };
    let hh = Household::new().await;
    let preview = hh.preview(TRANSACTIONS, &file(1_000), json!({})).await;
    assert_eq!(hh.apply(&preview).await["writes_performed"], 1_000);
    assert_eq!(hh.month("2026-11", "actual_spending").await, 1_000_000.0);

    let body = json!({"source_kind": "csv", "data_shape": TRANSACTIONS, "raw_text": file(1_001)});
    let (status, message) = hh.refused(Method::POST, "imports/preview", body).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        message.contains("1000") || message.contains("1,000"),
        "{message}"
    );
}

#[tokio::test]
async fn reverting_an_import_refuses_to_undo_later_edits_and_allows_a_fresh_import() {
    let hh = Household::new().await;
    let text = "account_id,name,kind,balance\nbank1,Main Bank,bank_cash,1200000";
    hh.account(
        "bank1",
        "bank_cash",
        1_000_000.0,
        json!({"name": "Main Bank"}),
    )
    .await;
    let applied = hh.apply(&hh.preview(BALANCES, text, json!({})).await).await;
    let revert = format!("imports/{}/revert", applied["audit_id"].as_str().unwrap());

    let edited = json!({"account_id": "bank1", "reported_value": 1500000.0});
    hh.post("accounts", edited).await;
    let (status, message) = hh.refused(Method::POST, &revert, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(message.contains("Main Bank"), "{message}");
    assert_eq!(
        hh.get("accounts/bank1").await["reported_value"],
        1_500_000.0
    );

    let hh = Household::new().await;
    let applied = hh.apply(&hh.preview(BALANCES, text, json!({})).await).await;
    let revert = format!("imports/{}/revert", applied["audit_id"].as_str().unwrap());
    hh.post(&revert, json!({})).await;
    assert_eq!(lines(&hh.balance_sheet().await), []);
    hh.import(BALANCES, text).await;
    assert_eq!(
        lines(&hh.balance_sheet().await),
        expected(&[("Main Bank", 1_200_000.0)])
    );
}

#[tokio::test]
async fn an_interrupted_import_can_be_finished_or_undone() {
    for household_changed in [false, true] {
        let hh = Household::new().await;
        hh.account("a", "bank_cash", 1.0, json!({})).await;
        let preview = hh
            .preview(
                BALANCES,
                "account_id,name,kind,balance\na,a,bank_cash,100\nb,b,bank_cash,200",
                json!({}),
            )
            .await;
        let id = preview["preview_id"].as_str().unwrap();
        let audit_id = id.replace("pwimp_", "pwaud_");

        // The state a crash leaves behind: prior state recorded, first account written.
        let accounts = hh
            .store
            .pw_list_docs(PersonalWealthCollection::Accounts, "admin", "default", 10)
            .await
            .unwrap();
        let audit = json!({
            "audit_id": audit_id, "preview_id": id, "owner_id": "admin", "household_id": "default",
            "normalized_input_digest": preview["normalized_input_digest"],
            "idempotency_key": format!("apply_{id}"), "applied_at": "2026-12-22T00:00:00Z",
            "created_doc_refs": [["accounts", preview["proposed_accounts"][1]["account_id"]], ["snapshots", preview["proposed_snapshot"]["snapshot_id"]]],
            "prior_docs": accounts, "completed": false, "summary": "Import started.",
        });
        for (collection, doc_id, doc) in [
            (PersonalWealthCollection::Imports, audit_id.as_str(), &audit),
            (
                PersonalWealthCollection::Accounts,
                "a",
                &preview["proposed_accounts"][0],
            ),
        ] {
            hh.store
                .pw_upsert_doc(collection, doc_id, "admin", "default", None, doc)
                .await
                .unwrap();
        }

        if household_changed {
            hh.account("c", "bank_cash", 3.0, json!({})).await;
            let body = json!({"preview_id": id, "confirm_apply": true});
            let (status, message) = hh
                .refused(Method::POST, &format!("imports/{id}/apply"), body)
                .await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert!(message.contains(&audit_id), "{message}");
            hh.post(&format!("imports/{audit_id}/revert"), json!({}))
                .await;
            assert_eq!(
                lines(&hh.balance_sheet().await),
                expected(&[("a", 1.0), ("c", 3.0)])
            );
        } else {
            hh.apply(&preview).await;
            assert_eq!(
                lines(&hh.balance_sheet().await),
                expected(&[("a", 100.0), ("b", 200.0)])
            );
            hh.post(&format!("imports/{audit_id}/revert"), json!({}))
                .await;
            assert_eq!(lines(&hh.balance_sheet().await), expected(&[("a", 1.0)]));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Saving, backup and restore
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn more_than_two_thousand_records_are_all_counted_and_backed_up() {
    let hh = Household::new().await;
    hh.post(
        "reserves",
        json!({"reserve_id": "res1", "name": "Emergency", "currency": "JPY", "target_amount": 3000000}),
    )
    .await;
    for i in 0..2_100 {
        let entry = json!({
            "record_type": "entry", "entry_id": format!("e{i}"), "owner_id": "admin",
            "household_id": "default", "date": "2026-11-05", "kind": "expense", "amount": 1000.0,
            "currency": "JPY", "category": "Food", "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-01T00:00:00Z",
        });
        hh.store
            .pw_upsert_doc(
                PersonalWealthCollection::Cashflows,
                &format!("e{i}"),
                "admin",
                "default",
                None,
                &entry,
            )
            .await
            .unwrap();
    }
    assert_eq!(hh.month("2026-11", "actual_spending").await, 2_100_000.0);
    assert_eq!(hh.balance_sheet().await["protected_reserves"], 3_000_000.0);
    let backup = hh.get("export?format=backup").await;
    let cashflows = backup["collections"]["pw_cashflows"].as_array().unwrap();
    assert_eq!(cashflows.len(), 2_101);
}

#[tokio::test]
async fn a_malformed_backup_is_refused_before_anything_changes() {
    let hh = Household::new().await;
    hh.account("bank", "bank_cash", 1_000.0, json!({})).await;
    let backup = hh.get("export?format=backup").await;
    let mut broken = backup.clone();
    broken["collections"]["pw_accounts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"doc_id": "bad", "payload": {"foo": 1}}));
    broken["collections"]["pw_accounts"][0]["payload"]["name"] = json!("changed");
    let (status, message) = hh.refused(Method::POST, "restore", broken).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(message.contains("bad"), "{message}");
    assert_eq!(
        lines(&hh.balance_sheet().await),
        expected(&[("bank", 1_000.0)])
    );
    hh.post("restore", backup).await;
    assert_eq!(
        lines(&hh.balance_sheet().await),
        expected(&[("bank", 1_000.0)])
    );
}

#[tokio::test]
async fn a_partial_update_keeps_every_field_it_does_not_mention() {
    let hh = Household::new().await;
    let records: [(&str, &str, Value, Value); 6] = [
        (
            "accounts",
            "account_id",
            json!({
                "account_id": "r1", "name": "Loan", "account_kind": "mortgage", "currency": "USD",
                "reported_value": 30000.0, "tags": ["home"], "notes": "keep",
                "mortgage_terms": {"interest_rate_apr": 0.01, "monthly_payment": 900.0, "remaining_months": 360},
            }),
            json!({"name": "Home loan"}),
        ),
        (
            "goals",
            "goal_id",
            json!({
                "goal_id": "r1", "name": "Edu", "goal_kind": "education", "target_amount": 5000.0,
                "currency": "SGD", "deadline_date": "2030-01-01", "priority": 3, "inflation_indexed": true,
                "contribution_rule": {"monthly_amount": 100.0, "source_currency": "JPY", "allow_fx_conversion": true},
            }),
            json!({"target_amount": 6000.0}),
        ),
        (
            "plans",
            "plan_id",
            json!({
                "plan_id": "r1", "name": "Base", "is_active": true, "reporting_currency": "USD",
                "monthly_income_by_currency": {"JPY": 500000.0},
                "events": [{"event_id": "e", "date": "2027-03-01", "kind": "bonus", "label": "B", "amount": 5.0, "currency": "JPY"}],
            }),
            json!({"name": "Renamed"}),
        ),
        (
            "cashflows",
            "entry_id",
            json!({
                "entry_id": "r1", "date": "2026-11-02", "kind": "take_home_income", "amount": 10.0,
                "currency": "USD", "category": "Salary", "entity_scope": "business",
            }),
            json!({"amount": 20.0}),
        ),
        (
            "commitments",
            "commitment_id",
            json!({
                "commitment_id": "r2", "name": "Rent", "kind": "expense", "amount": 10.0,
                "currency": "USD", "cadence": "quarterly", "day_of_month": 3, "start_date": "2026-01-01",
                "essential": false,
            }),
            json!({"amount": 20.0}),
        ),
        (
            "reserves",
            "reserve_id",
            json!({
                "reserve_id": "r3", "name": "Emergency", "currency": "USD", "target_amount": 100.0,
                "protected_from_investing": false,
            }),
            json!({"target_amount": 200.0}),
        ),
    ];
    for (path, id_field, full, change) in records {
        let before = hh.post(path, full.clone()).await;
        let mut update = change.clone();
        update[id_field] = full[id_field].clone();
        let after = hh.post(path, update).await;
        let mut wanted = before.clone();
        for (key, value) in change.as_object().unwrap() {
            wanted[key] = value.clone();
        }
        for server_set in ["revision", "updated_at", "version"] {
            if let Some(value) = after.get(server_set) {
                wanted[server_set] = value.clone();
            }
        }
        assert_eq!(after, wanted, "{path}");
    }

    // An explicit null still clears a field, and the tool interface behaves the same.
    let cleared = hh
        .ok(Method::PUT, "accounts/r1", json!({"notes": null}))
        .await;
    assert_eq!(cleared["notes"], Value::Null);
    assert_eq!(cleared["mortgage_terms"]["monthly_payment"], 900.0);
    let token = mint_oauth_token_with_scope(
        &hh.app,
        PASSCODE,
        "portfolio:read portfolio:write portfolio:admin",
    )
    .await;
    let result = mcp_call(
        &hh.app,
        &token,
        "manage_wealth_accounts",
        json!({"action": "upsert", "account_id": "r1", "account": {"reported_value": 29000.0}}),
    )
    .await;
    let saved = &result["structuredContent"];
    assert_eq!(saved["account_id"], "r1", "{result}");
    assert_eq!(saved["reported_value"], 29000.0);
    assert_eq!(saved["account_kind"], "mortgage");
    assert_eq!(saved["currency"], "USD");
}

#[tokio::test]
async fn a_partial_value_update_replaces_the_old_price_and_date() {
    let hh = Household::new().await;
    let units = json!({"units": 10.0, "unit_price": 50.0, "reported_value": null, "valuation_as_of": "2026-01-05"});
    hh.account("fund", "equity", 0.0, units).await;
    let saved = hh
        .ok(
            Method::PUT,
            "accounts/fund",
            json!({"reported_value": 800.0}),
        )
        .await;
    assert_eq!(saved["unit_price"], Value::Null);
    assert_eq!(saved["valuation_as_of"], json!(latest_market_date()));
    let sheet = hh.get("balance-sheet?reporting_currency=JPY").await;
    assert_eq!(lines(&sheet), expected(&[("fund", 800.0)]));

    let card = hh
        .ok(
            Method::PUT,
            "accounts/fund",
            json!({"account_kind": "credit_card"}),
        )
        .await;
    assert_eq!(card["is_liability"], true);
    assert_eq!(card["risk_modeled"], false);
}

#[tokio::test]
async fn saving_the_same_new_reserve_twice_is_refused() {
    let hh = Household::new().await;
    let reserve =
        json!({"name": "Emergency Reserve", "currency": "JPY", "target_amount": 3000000.0});
    let saved = hh.post("reserves", reserve.clone()).await;
    let (status, message) = hh.refused(Method::POST, "reserves", reserve).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let id = saved["reserve_id"].as_str().unwrap();
    assert!(message.contains(id), "{message}");
    hh.post(
        "reserves",
        json!({"reserve_id": id, "target_amount": 2000000.0}),
    )
    .await;
    assert_eq!(hh.balance_sheet().await["protected_reserves"], 2_000_000.0);
}

/// Saving anything also advances the household record, which must not put back settings that
/// another request has just changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_save_never_undoes_a_settings_change_made_at_the_same_time() {
    const ROUNDS: u64 = 25;
    // Several households, because one session may only send so many requests a minute.
    for _ in 0..10 {
        let hh = Arc::new(Household::new().await);
        let before = hh.get("household").await["revision"].as_u64().unwrap();
        for round in 0..ROUNDS {
            let name = format!("Household {round}");
            let settings = {
                let (hh, body) = (hh.clone(), json!({ "name": name }));
                tokio::spawn(async move { hh.ok(Method::PUT, "household", body).await })
            };
            let save = {
                let hh = hh.clone();
                tokio::spawn(async move { hh.account("a", "bank_cash", 1.0, json!({})).await })
            };
            settings.await.unwrap();
            save.await.unwrap();
            assert_eq!(hh.get("household").await["name"], json!(name));
        }
        let after = hh.get("household").await["revision"].as_u64().unwrap();
        assert_eq!(after, before + 2 * ROUNDS);
    }
}

#[tokio::test]
async fn one_missing_linked_portfolio_leaves_the_others_and_marks_the_total_incomplete() {
    let hh = Household::new().await;
    let mut ids = Vec::new();
    for (name, position) in [("Kept", "p1"), ("Copy", "p1"), ("Gone", "p2")] {
        let body = json!({
            "name": name, "holdings_mode": "shares", "reporting_currency": "USD",
            "positions": [{
                "position_id": position, "instrument_name": "Example", "ticker": "SPY",
                "asset_class": "us_equity", "input_mode": "shares", "quantity": 100.0,
                "currency": "USD", "account": name,
            }],
        });
        let (status, saved) = hh.send(Method::POST, "portfolios", body).await;
        assert!(status.is_success(), "{status} {saved}");
        ids.push(saved["id"].as_str().unwrap().to_string());
    }
    let links = json!({"base_reporting_currency": "USD", "linked_portfolio_ids": ids});
    hh.ok(Method::PUT, "household", links).await;
    let path = format!(
        "balance-sheet?as_of_date={}&reporting_currency=USD",
        latest_market_date()
    );
    let both = hh.get(&path).await;
    // The copy holds the same position, which counts once.
    let total = both["gross_assets"].as_f64().unwrap();
    assert!(total > 0.0, "{both}");
    assert_eq!(both["data_complete"], true);

    let (status, _) = hh
        .send(Method::DELETE, &format!("portfolios/{}", ids[2]), json!({}))
        .await;
    assert!(status.is_success(), "{status}");
    let one = hh.get(&path).await;
    assert_eq!(one["gross_assets"], total / 2.0, "{one}");
    assert_eq!(one["data_complete"], false);
    assert_eq!(one["unknown_value_count"], 1);
    assert!(one["warnings"].to_string().contains(&ids[2]));
    let history = hh.get("history?reporting_currency=USD").await;
    assert!(history["warnings"].to_string().contains(&ids[2]));
}

#[tokio::test]
async fn imported_balances_keep_their_exchange_rates_and_are_not_orphaned() {
    let hh = Household::new().await;
    let rates = |jpy: f64| json!({"manual_fx_per_usd": {"JPY": jpy}});
    hh.ok(Method::PUT, "household", rates(140.0)).await;
    hh.import(
        BALANCES,
        "name,type,currency,balance\nDollar account,bank_cash,USD,100\n",
    )
    .await;
    let snapshot = &hh.get("snapshots").await[0];
    assert_eq!(snapshot["fx_rates_per_usd"]["JPY"], 140.0, "{snapshot}");
    hh.ok(Method::PUT, "household", rates(150.0)).await;
    let history = hh.get("history?reporting_currency=JPY").await;
    assert_eq!(history["points"][0]["net_worth"], 14_000.0, "{history}");

    // The dated balance would outlive the account, so only archiving removes it.
    let id = hh.get("accounts").await[0]["account_id"]
        .as_str()
        .unwrap()
        .to_string();
    let path = format!("accounts/{id}?confirm=true");
    let (status, message) = hh.refused(Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(message.contains("Archive"), "{message}");
    hh.post(&format!("accounts/{id}/archive"), json!({})).await;
    assert_eq!(hh.balance_sheet().await["gross_assets"], 0.0);
}

#[tokio::test]
async fn an_allocation_proposal_does_not_invent_goal_progress() {
    let hh = Household::new().await;
    hh.account("bank", "bank_cash", 1_000_000.0, json!({}))
        .await;
    let goal = json!({"name": "House", "target_amount": 9_000_000.0, "currency": "JPY", "deadline_date": "2030-01-01"});
    hh.post("goals", goal).await;
    let proposal: Value = hh
        .post("optimize-allocation", json!({"reporting_currency": "JPY"}))
        .await["result"]
        .take();
    let baseline = &proposal["baseline_candidate"]["goal_shortfall_reporting"];
    assert_eq!(*baseline, 8_000_000.0);
    for candidate in proposal["proposed_candidates"].as_array().unwrap() {
        assert_eq!(
            candidate["goal_shortfall_reporting"], *baseline,
            "{candidate}"
        );
    }
    assert!(proposal["warnings"].to_string().contains("rule-of-thumb"));
}

#[tokio::test]
async fn an_allocation_proposal_does_not_depend_on_how_the_portfolio_is_chosen() {
    let hh = Household::new().await;
    hh.account("bank", "bank_cash", 90_000_000.0, json!({}))
        .await;
    let book = json!({"name": "Mine", "holdings_mode": "shares", "reporting_currency": "USD",
        "position_quantities": {"SPY": 30.0, "MSFT": 30.0, "SHY": 30.0}});
    let (status, saved) = hh.send(Method::POST, "portfolios", book).await;
    assert!(status.is_success(), "{status} {saved}");
    let id = saved["id"].as_str().unwrap();
    let mut proposals = Vec::new();
    for selector in [
        json!({"portfolio_id": id}),
        json!({"portfolio_name": "mine"}),
        json!({"portfolio_key": format!("saved:{id}")}),
    ] {
        let body = json!({"reporting_currency": "JPY", "selector": selector, "save_run": false});
        let result = hh.post("optimize-allocation", body).await["result"].take();
        assert_eq!(result["upstream_optimizer_used"], true, "{result}");
        proposals.push(result["proposed_candidates"].clone());
    }
    assert_eq!(proposals[1], proposals[0]);
    assert_eq!(proposals[2], proposals[0]);
}

#[tokio::test]
async fn household_tools_refuse_fields_views_and_actions_they_do_not_know() {
    let home = Household::new().await;
    let token = mint_oauth_token_with_scope(&home.app, PASSCODE, "nami:admin").await;
    let run = |tool: &'static str, args: Value| {
        let (app, token) = (home.app.clone(), token.clone());
        async move {
            let call = json!({"tool": tool, "arguments": args});
            let reply = mcp_call(&app, &token, "nami_execute", call).await;
            let failed = reply["isError"] == json!(true);
            (failed, reply["content"][0]["text"].to_string())
        }
    };
    for (tool, args, named) in [
        ("get_net_worth", json!({"as_of": DATE}), "as_of_date"),
        (
            "get_balance_sheet",
            json!({"entity_view": "business"}),
            "business_only",
        ),
        (
            "manage_wealth_accounts",
            json!({"action": "remove"}),
            "archive",
        ),
        (
            "import_wealth_snapshot",
            json!({"action": "apply", "dry_run": true, "preview_id": "x", "confirm_apply": true}),
            "Nothing was applied",
        ),
    ] {
        let (failed, text) = run(tool, args).await;
        assert!(failed && text.contains(named), "{tool}: {text}");
    }
    // A skipped row is named in the text, not only counted.
    let rows = "date,description,amount,currency\n2026-12-02,Shop,abc,JPY";
    let preview = json!({"data_shape": TRANSACTIONS, "source_kind": "csv", "raw_text": rows});
    let reply = mcp_call(&home.app, &token, "import_wealth_snapshot", preview).await;
    let text = reply["content"][0]["text"].to_string();
    assert!(text.contains("Row 2: Not imported"), "{text}");
    for (tool, args) in [
        ("get_net_worth", json!({"entity_view": "combined"})),
        (
            "create_financial_goal",
            json!({"name": "Trip", "target_amount": 1000.0, "notes": "2028", "currency": "JPY"}),
        ),
        (
            "simulate_wealth_paths",
            json!({"num_paths": 100, "horizon_months": 12, "as_of_date": DATE}),
        ),
    ] {
        let (failed, text) = run(tool, args).await;
        assert!(!failed, "{tool}: {text}");
    }
}

#[test]
fn a_tool_that_can_restore_a_backup_is_not_marked_read_only() {
    let tools = nami_server::mcp_personal_wealth::personal_wealth_tool_definitions(true);
    let export = tools
        .iter()
        .find(|t| t["name"] == "export_wealth_report")
        .unwrap();
    assert_eq!(export["annotations"]["readOnlyHint"], false);
    assert_eq!(export["annotations"]["destructiveHint"], true);
}
