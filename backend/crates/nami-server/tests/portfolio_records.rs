//! Saved books, groups, tags and transactions must keep what was sent, reject what cannot be
//! used, and say so when a total leaves something out.

mod common;

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use common::{
    build_analysis_test_state, mcp_call, mint_admin_cookie, mint_oauth_token_with_scope,
    CountingNoCallGemini, SyntheticMarket, TEST_HOST,
};
use nami_server::build_router;
use nami_server::ratelimit::InMemoryRateLimiter;
use serde_json::{json, Value};
use tower::ServiceExt;

const PASSCODE: &str = "portfolio-records-passcode";

struct Client {
    app: axum::Router,
    cookie: String,
    token: String,
}

impl Client {
    async fn new() -> Self {
        Self::with_default_privacy(false).await
    }

    async fn with_default_privacy(private: bool) -> Self {
        let gemini = Arc::new(CountingNoCallGemini {
            calls: Arc::new(AtomicUsize::new(0)),
        });
        let mut state = build_analysis_test_state(Arc::new(SyntheticMarket), gemini, PASSCODE);
        state.config.default_privacy_mode = private;
        state.config.predictive_stress_enabled = true;
        state.llm_limiter = Arc::new(InMemoryRateLimiter::with_disabled(
            state.llm_limiter.spec(),
            true,
        ));
        let app = build_router(state);
        let cookie = mint_admin_cookie(&app, PASSCODE).await;
        let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
        Self { app, cookie, token }
    }

    async fn send(&self, method: Method, uri: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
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
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn post(&self, uri: &str, body: Value) -> Value {
        let (status, reply) = self.send(Method::POST, uri, body).await;
        assert!(status.is_success(), "{uri}: {status} {reply}");
        reply
    }

    /// Run one operation and return its structured result, or the error text.
    async fn tool(&self, name: &str, args: Value) -> Result<Value, String> {
        self.execute(json!({"tool": name, "arguments": args})).await
    }

    async fn execute(&self, call: Value) -> Result<Value, String> {
        let reply = mcp_call(&self.app, &self.token, "nami_execute", call).await;
        if reply["isError"] == json!(true) {
            return Err(reply["content"][0]["text"].to_string());
        }
        Ok(reply["structuredContent"].clone())
    }

    async fn save(&self, name: &str, positions: Value) -> String {
        let body = json!({"name": name, "holdings_mode": "shares", "positions": positions});
        self.post("/api/portfolios", body).await["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn value(&self, selector: Value) -> Value {
        self.post("/api/valuation/mtm", selector).await
    }

    /// The stored book with this name, if one was saved.
    async fn book(&self, name: &str) -> Option<Value> {
        let (_, listed) = self.send(Method::GET, "/api/portfolios", Value::Null).await;
        let books = listed.as_array().unwrap_or_else(|| panic!("{listed}"));
        books.iter().find(|b| b["name"] == json!(name)).cloned()
    }
}

fn close(a: &Value, b: f64) {
    let a = a.as_f64().unwrap_or_else(|| panic!("not a number: {a}"));
    assert!((a - b).abs() <= 1e-6 * b.abs().max(1.0), "{a} != {b}");
}

fn shares(id: &str, ticker: &str, quantity: f64) -> Value {
    json!({"position_id": id, "ticker": ticker, "quantity": quantity})
}

fn weight(id: &str, ticker: &str, weight: f64) -> Value {
    json!({"position_id": id, "ticker": ticker, "quantity": weight, "input_mode": "weight"})
}

#[tokio::test]
async fn a_book_sent_as_positions_lists_its_holdings() {
    let c = Client::new().await;
    let id = c
        .save(
            "Positions only",
            json!([shares("a", "AAPL", 10.0), shares("m", "MSFT", 4.0)]),
        )
        .await;
    let (_, listed) = c.send(Method::GET, "/api/portfolios", Value::Null).await;
    let book = listed
        .as_array()
        .or_else(|| listed["portfolios"].as_array())
        .or_else(|| listed["saved"].as_array())
        .and_then(|books| books.iter().find(|b| b["id"] == json!(id)))
        .unwrap_or_else(|| panic!("{listed}"));
    close(&book["position_quantities"]["AAPL"], 10.0);
    close(&book["position_quantities"]["MSFT"], 4.0);
}

#[tokio::test]
async fn share_counts_sent_without_a_mode_are_saved_as_shares() {
    let c = Client::new().await;
    let counts = json!({"AAPL": 10.0, "MSFT": 4.0});
    c.post(
        "/api/portfolios",
        json!({"name": "Web", "position_quantities": counts}),
    )
    .await;
    c.tool(
        "create_portfolio",
        json!({"name": "Tool", "position_quantities": counts}),
    )
    .await
    .unwrap();
    for name in ["Web", "Tool"] {
        let book = c.book(name).await.unwrap();
        assert_eq!(book["holdings_mode"], "shares", "{book}");
        assert_eq!(book["position_quantities"], counts, "{book}");
    }
}

#[tokio::test]
async fn share_counts_sent_to_a_weights_book_make_it_a_share_book() {
    let c = Client::new().await;
    let counts = json!({"AAPL": 10.0});
    let mut ids = Vec::new();
    for name in ["Web", "Tool"] {
        let body = json!({"name": name, "holdings": {"SPY": 1.0}});
        let saved = c.post("/api/portfolios", body).await;
        ids.push(saved["id"].as_str().unwrap().to_string());
    }
    let (status, reply) = c
        .send(
            Method::PATCH,
            &format!("/api/portfolios/{}", ids[0]),
            json!({"position_quantities": counts}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    c.tool(
        "update_portfolio",
        json!({"portfolio_id": ids[1], "position_quantities": counts}),
    )
    .await
    .unwrap();
    for name in ["Web", "Tool"] {
        let book = c.book(name).await.unwrap();
        assert_eq!(book["holdings_mode"], "shares", "{book}");
        assert_eq!(book["position_quantities"], counts, "{book}");
    }
}

#[tokio::test]
async fn share_counts_a_book_cannot_store_are_refused() {
    let c = Client::new().await;
    let sent = json!({
        "name": "Refused",
        "holdings_mode": "weights",
        "position_quantities": {"AAPL": 10.0}
    });
    let (status, reply) = c.send(Method::POST, "/api/portfolios", sent.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert!(reply.to_string().contains("position_quantities"), "{reply}");
    let error = c.tool("create_portfolio", sent).await.unwrap_err();
    assert!(error.contains("position_quantities"), "{error}");
    assert_eq!(c.book("Refused").await, None);

    let body = json!({"name": "Positions", "positions": [weight("a", "SPY", 1.0)]});
    let saved = c.post("/api/portfolios", body).await;
    let (status, reply) = c
        .send(
            Method::PATCH,
            &format!("/api/portfolios/{}", saved["id"].as_str().unwrap()),
            json!({"position_quantities": {"AAPL": 10.0}}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
}

#[tokio::test]
async fn a_share_book_keeps_its_counts_until_weights_are_sent() {
    let c = Client::new().await;
    let counts = json!({"AAPL": 10.0});
    let saved = c
        .post(
            "/api/portfolios",
            json!({"name": "Shares", "holdings_mode": "shares", "position_quantities": counts}),
        )
        .await;
    let uri = format!("/api/portfolios/{}", saved["id"].as_str().unwrap());
    for change in [
        json!({"holdings_mode": "weights"}),
        json!({"holdings_mode": "weights", "position_quantities": {"AAPL": 12.0}}),
        json!({"holdings_mode": "weights", "positions": []}),
    ] {
        let (status, reply) = c.send(Method::PATCH, &uri, change).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    }
    let book = c.book("Shares").await.unwrap();
    assert_eq!(book["holdings_mode"], "shares", "{book}");
    assert_eq!(book["position_quantities"], counts, "{book}");

    let (status, reply) = c
        .send(
            Method::PATCH,
            &uri,
            json!({"holdings_mode": "weights", "holdings": {"SPY": 1.0}, "position_quantities": null}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["holdings_mode"], "weights", "{reply}");
    assert_eq!(reply["holdings"], json!({"SPY": 1.0}), "{reply}");
}

#[tokio::test]
async fn weights_a_share_book_would_ignore_are_refused() {
    let c = Client::new().await;
    let counts = json!({"AAPL": 10.0, "MSFT": 5.0});
    let weights = json!({"AAPL": 0.2, "MSFT": 0.8});
    let saved = c
        .post(
            "/api/portfolios",
            json!({"name": "Shares", "position_quantities": counts}),
        )
        .await;
    let id = saved["id"].as_str().unwrap();
    for change in [
        json!({"holdings": weights}),
        json!({"holdings": weights, "holdings_mode": "shares"}),
        json!({"holdings": weights, "position_quantities": null}),
    ] {
        let uri = format!("/api/portfolios/{id}");
        let (status, reply) = c.send(Method::PATCH, &uri, change.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{change}: {reply}");
        assert!(reply.to_string().contains("position_quantities"), "{reply}");
        let mut args = change;
        args["portfolio_id"] = json!(id);
        let error = c.tool("update_portfolio", args).await.unwrap_err();
        assert!(error.contains("position_quantities"), "{error}");
    }
    let book = c.book("Shares").await.unwrap();
    assert_eq!(book["position_quantities"], counts, "{book}");
    assert_eq!(book["holdings"], saved["holdings"], "{book}");

    let new = json!({"name": "Ignored", "holdings_mode": "shares", "holdings": weights});
    let (status, reply) = c.send(Method::POST, "/api/portfolios", new.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    c.tool("create_portfolio", new).await.unwrap_err();
    assert_eq!(c.book("Ignored").await, None);
}

#[tokio::test]
async fn weight_positions_can_replace_a_share_book() {
    let c = Client::new().await;
    let id = c.save("Shares", json!([shares("a", "AAPL", 10.0)])).await;
    let (status, reply) = c
        .send(
            Method::PATCH,
            &format!("/api/portfolios/{id}"),
            json!({"holdings_mode": "weights", "positions": [weight("a", "SPY", 1.0)]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["positions"][0]["ticker"], "SPY", "{reply}");
    assert_eq!(reply["holdings_mode"], "weights", "{reply}");
    assert_eq!(reply["holdings"], json!({"SPY": 1.0}), "{reply}");
    assert_eq!(reply["position_quantities"], Value::Null, "{reply}");
}

/// The MCP stress and profile tools and the lists read the ticker maps, not the positions.
#[tokio::test]
async fn positions_sent_in_an_update_replace_the_listed_amounts() {
    let c = Client::new().await;
    let web = c.save("Web", json!([shares("a", "AAPL", 10.0)])).await;
    let tool = c.save("Tool", json!([shares("a", "AAPL", 10.0)])).await;
    let positions = json!([shares("b", "MSFT", 3.0)]);
    let (status, reply) = c
        .send(
            Method::PATCH,
            &format!("/api/portfolios/{web}"),
            json!({"positions": positions}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    c.tool(
        "update_portfolio",
        json!({"portfolio_id": tool, "positions": positions}),
    )
    .await
    .unwrap();
    for name in ["Web", "Tool"] {
        let book = c.book(name).await.unwrap();
        assert_eq!(book["positions"][0]["ticker"], "MSFT", "{book}");
        assert_eq!(book["position_quantities"], json!({"MSFT": 3.0}), "{book}");
        let pack = c
            .tool("run_stress_pack", json!({"portfolio_name": name}))
            .await
            .unwrap()
            .to_string();
        assert!(pack.contains("MSFT") && !pack.contains("AAPL"), "{pack}");
    }
}

#[tokio::test]
async fn requests_without_amounts_still_work() {
    let c = Client::new().await;
    for blank in [
        json!({"name": "Blank"}),
        json!({"name": "Blank", "holdings_mode": "weights", "holdings": {}, "position_quantities": null}),
        json!({"name": "Blank", "holdings_mode": "weights", "position_quantities": {}}),
    ] {
        let saved = c.post("/api/portfolios", blank).await;
        assert_eq!(saved["holdings_mode"], "weights", "{saved}");
        assert_eq!(saved["holdings"], json!({}), "{saved}");
    }
    let id = c.save("Shares", json!([shares("a", "AAPL", 10.0)])).await;
    for change in [json!({"is_default": true}), json!({"positions": []})] {
        let (status, reply) = c
            .send(Method::PATCH, &format!("/api/portfolios/{id}"), change)
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["holdings_mode"], "shares", "{reply}");
        close(&reply["position_quantities"]["AAPL"], 10.0);
    }
}

#[tokio::test]
async fn a_copy_counts_as_its_own_book() {
    let c = Client::new().await;
    let original = c.save("Original", json!([shares("a", "AAPL", 10.0)])).await;
    let nav = c.value(json!({"portfolio_id": original})).await["nav"]
        .as_f64()
        .unwrap();
    let copied = c
        .post(
            &format!("/api/portfolios/saved/{original}/duplicate"),
            json!({"name": "Copy"}),
        )
        .await;
    let copy = copied["id"]
        .as_str()
        .or(copied["portfolio"]["id"].as_str())
        .unwrap();
    let both = c
        .value(json!({"portfolio_ids": [original, copy], "reporting_currency": "USD"}))
        .await;
    close(&both["nav"], 2.0 * nav);
}

#[tokio::test]
async fn an_update_by_position_id_changes_that_position() {
    let c = Client::new().await;
    let id = c
        .save(
            "Two lots",
            json!([shares("lot1", "AAPL", 10.0), shares("lot2", "AAPL", 5.0)]),
        )
        .await;
    let unit = c.value(json!({"portfolio_id": id})).await["nav"]
        .as_f64()
        .unwrap()
        / 15.0;
    c.tool(
        "manage_positions",
        json!({"action": "update", "portfolio_id": id, "position_id": "lot2", "position": {"quantity": 8.0}}),
    )
    .await
    .unwrap();
    let valued = c.value(json!({"portfolio_id": id})).await;
    assert_eq!(valued["positions"].as_array().unwrap().len(), 2);
    close(&valued["nav"], 18.0 * unit);
}

#[tokio::test]
async fn a_group_says_when_a_member_was_deleted() {
    let c = Client::new().await;
    let keep = c.save("Keep", json!([shares("a", "AAPL", 10.0)])).await;
    let gone = c.save("Gone", json!([shares("m", "MSFT", 4.0)])).await;
    let made = c
        .post(
            "/api/groups",
            json!({"name": "Household", "member_portfolio_ids": [keep, gone], "reporting_currency": "USD"}),
        )
        .await;
    let group = made["id"]
        .as_str()
        .or(made["group"]["id"].as_str())
        .unwrap()
        .to_string();
    let whole = c.value(json!({"group_id": group})).await;
    assert!(!whole["warnings"].to_string().contains("no longer exist"));

    let (status, _) = c
        .send(
            Method::DELETE,
            &format!("/api/portfolios/{gone}"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    for selector in [
        json!({"group_id": group}),
        json!({"group_id": group, "tag_filter": {"op": "min_market_value", "amount": 1.0}}),
    ] {
        let rest = c.value(selector).await;
        assert_eq!(rest["data_complete"], json!(false));
        assert!(
            rest["warnings"].to_string().contains("no longer exist"),
            "{}",
            rest["warnings"]
        );
    }
}

#[tokio::test]
async fn transactions_without_an_amount_are_refused_before_anything_is_saved() {
    let c = Client::new().await;
    let id = c.save("Ledger", json!([shares("a", "AAPL", 10.0)])).await;
    let row = |fields: Value| {
        let mut row = json!({"trade_date": "2026-03-02", "ticker": "AAPL"});
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        row
    };
    let record = |tx: Value| {
        c.tool(
            "manage_transactions",
            json!({"action": "record", "portfolio_id": id, "transaction": tx}),
        )
    };
    for (bad, named) in [
        (json!({"kind": "buy", "quantity": 3.0}), "price"),
        (json!({"kind": "buy", "price": 100.0}), "quantity"),
        (json!({"kind": "deposit"}), "gross_amount"),
        (json!({"kind": "split"}), "quantity"),
    ] {
        let error = record(row(bad)).await.unwrap_err();
        assert!(error.contains(named), "{error}");
    }

    let good = row(json!({"kind": "buy", "quantity": 3.0, "price": 100.0, "idempotency_key": "k"}));
    let import = |rows: Value| {
        c.tool(
            "manage_transactions",
            json!({"action": "import", "portfolio_id": id, "transactions": rows}),
        )
    };
    let error = import(json!([good, row(json!({"kind": "deposit"}))]))
        .await
        .unwrap_err();
    assert!(error.contains("transactions[1]"), "{error}");
    let count = || async {
        let (_, listed) = c.send(Method::GET, "/api/transactions", Value::Null).await;
        listed
            .as_array()
            .or(listed["transactions"].as_array())
            .unwrap()
            .len()
    };
    assert_eq!(count().await, 0);

    // The same key twice in one file is one trade.
    import(json!([good, good])).await.unwrap();
    assert_eq!(count().await, 1);
}

#[tokio::test]
async fn updating_a_tag_keeps_the_fields_that_were_not_sent() {
    let c = Client::new().await;
    assert!(c
        .tool(
            "manage_tags",
            json!({"action": "create", "tag": {"color": "teal"}})
        )
        .await
        .is_err());
    c.tool(
        "manage_tags",
        json!({"action": "create", "tag": {"id": "core", "name": "Core", "category": "strategy", "description": "Long term"}}),
    )
    .await
    .unwrap();
    c.tool(
        "manage_tags",
        json!({"action": "update", "tag_id": "core", "tag": {"name": "Core holdings"}}),
    )
    .await
    .unwrap();
    let listed = c
        .tool("manage_tags", json!({"action": "list"}))
        .await
        .unwrap()
        .to_string();
    assert!(listed.contains("Core holdings"), "{listed}");
    assert!(listed.contains("Long term"), "{listed}");
    let error = c
        .tool(
            "manage_tags",
            json!({"action": "update", "tag_id": "nope", "tag": {"name": "X"}}),
        )
        .await
        .unwrap_err();
    assert!(error.contains("not found"), "{error}");
}

#[tokio::test]
async fn a_wrong_action_is_answered_with_the_valid_ones() {
    let c = Client::new().await;
    for (args, expected) in [
        (json!({}), "needs an action"),
        (json!({"action": "rename"}), "has no action 'rename'"),
    ] {
        let error = c.tool("manage_tags", args).await.unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("list, create, update, delete"), "{error}");
    }
    c.tool("manage_tags", json!({"action": "LIST"}))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_misspelled_gateway_field_never_runs_the_operation() {
    let c = Client::new().await;
    let create = json!({"action": "create", "tag": {"id": "t", "name": "T"}});
    for (call, expected) in [
        (
            json!({"tool": "manage_tags", "arguments": create, "dryrun": true}),
            "Unknown field 'dryrun' in nami_execute",
        ),
        (
            json!({"tool": "manage_tags", "arguments": create, "dry_run": "true"}),
            "'dry_run' in nami_execute must be true or false",
        ),
        (
            json!({"steps": [{"tool": "manage_tags", "args": create}]}),
            "Unknown field 'args' in steps[0]",
        ),
        (
            json!({"tool": "manage_tags", "arguments": create, "output": {"mode": "tiny"}}),
            "'mode' in output must be one of: compact, summary, full",
        ),
    ] {
        let error = c.execute(call).await.unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
    let listed = c.tool("manage_tags", json!({"action": "list"})).await;
    assert!(!listed.unwrap().to_string().contains("\"T\""));
}

#[tokio::test]
async fn private_runs_keep_the_books_name_out_of_the_stored_result() {
    for (default_on, requested, hidden) in [
        (false, false, false),
        (false, true, true),
        (true, false, true),
    ] {
        let c = Client::with_default_privacy(default_on).await;
        let id = c
            .save("Family trust", json!([shares("a", "AAPL", 10.0)]))
            .await;
        let run = json!({
            "execution_mode": "deterministic_preset",
            "sample_scenario_key": "ai_capex_unwind",
            "saved_portfolio_id": id,
            "privacy_mode": requested,
            "as_of_date": "2026-12-11",
        });
        let web = c.post("/api/scenarios/run", run.clone()).await;
        let output = json!({"mode": "full"});
        let mcp = c
            .execute(json!({"tool": "run_stress_scenario", "arguments": run, "output": output}))
            .await
            .unwrap();
        for reply in [web, mcp] {
            let stored = reply.to_string();
            assert_eq!(stored.contains("Family trust"), !hidden, "{stored:.400}");
        }
    }
}

#[tokio::test]
async fn a_simulation_without_anything_to_simulate_is_refused_instead_of_showing_no_risk() {
    let c = Client::new().await;
    let run = |args: Value| {
        c.execute(json!({"tool": "run_predictive_stress_baseline", "arguments": args}))
    };
    let err = run(json!({})).await.unwrap_err();
    assert!(err.contains("nothing to simulate"), "{err}");

    let unmodeled = json!({"position_id": "x", "instrument_name": "A friend's bar",
        "asset_class": "manual_asset", "input_mode": "manual_valuation", "currency": "USD",
        "manual_market_value": 5000.0, "valuation_method": "manual_total"});
    let id = c.save("Private", json!([unmodeled])).await;
    let err = run(json!({"selector": {"portfolio_id": id}}))
        .await
        .unwrap_err();
    assert!(err.contains("can be simulated"), "{err}");

    let err = run(json!({"as_of_date": "yesterday"})).await.unwrap_err();
    assert!(
        err.contains("as_of_date") && err.contains("YYYY-MM-DD"),
        "{err}"
    );
    let err = c
        .execute(json!({"tool": "predictive_stress_read", "arguments": {"action": "stats"}}))
        .await
        .unwrap_err();
    assert!(err.contains("list_runs"), "{err}");
}

#[tokio::test]
async fn a_snapshot_of_the_current_book_keeps_every_holding_and_says_where_it_came_from() {
    let c = Client::new().await;
    let id = c
        .save(
            "Household",
            json!([
                shares("stock", "AAPL", 10.0),
                {"position_id": "home", "instrument_name": "Home", "asset_class": "manual_asset",
                 "input_mode": "manual_valuation", "valuation_method": "manual_total",
                 "currency": "USD", "quantity": 1.0, "manual_market_value": 90_000.0},
            ]),
        )
        .await;
    let uri = format!("/api/portfolios/{id}/snapshots");
    let (_, book) = c
        .send(Method::GET, &format!("/api/portfolios/{id}"), json!({}))
        .await;
    let quantities = &book["position_quantities"];
    assert!(quantities["Home"].is_number(), "{book}");

    // The web form sends the book's own ticker-to-quantity list.
    let snap = c
        .post(
            &uri,
            json!({"as_of_date": "2026-03-02", "position_quantities": quantities}),
        )
        .await;
    assert_eq!(snap["pricing_complete"], true, "{snap}");
    assert!(snap["nav"].as_f64().unwrap() > 90_000.0, "{snap}");
    assert_eq!(snap["positions"].as_array().unwrap().len(), 2);
    assert_eq!(snap["snapshot_provenance"], "backfilled_from_current");

    // Other quantities are what was held on that date.
    let typed = c
        .post(
            &uri,
            json!({"as_of_date": "2026-03-02", "position_quantities": {"AAPL": 4.0}}),
        )
        .await;
    assert_eq!(typed["snapshot_provenance"], "recorded_point_in_time");
    assert_eq!(typed["positions"], Value::Null);

    let (status, reply) = c
        .send(
            Method::POST,
            &uri,
            json!({"as_of_date": "2026-03-02", "corporate_action_basis": "raw"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
}
