//! Money amounts must be stated on the value they were computed for, in the right currency,
//! and an accepted edit must change what the engines read.

mod common;

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use chrono::{Duration, NaiveDate};
use common::{
    build_analysis_test_state, mcp_call, mint_admin_cookie, mint_oauth_token_with_scope,
    publish_factor_returns, CountingNoCallGemini, SyntheticMarket, TEST_HOST,
};
use nami_core::calendar::latest_market_date;
use nami_core::matrix::TimeSeriesMatrix;
use nami_core::traits::{MarketDataProvider, PersistenceStore, SplitEvent};
use nami_data::{
    fetch_factor_returns, snapshot_object_path, InMemoryCuratedFactorStore, WarmCache,
    ARTIFACT_FACTOR_RETURNS_WEEKLY,
};
use nami_llm::ScenarioEngineDeps;
use nami_server::build_router;
use serde_json::{json, Value};
use tower::ServiceExt;

const PASSCODE: &str = "money-accuracy-passcode";

struct Client {
    app: axum::Router,
    cookie: String,
    store: Arc<dyn PersistenceStore>,
}

impl Client {
    async fn new() -> Self {
        Self::on(Arc::new(SyntheticMarket)).await
    }

    async fn on(market: Arc<dyn MarketDataProvider>) -> Self {
        Self::with_warm_cache(market, Arc::new(WarmCache::new(None))).await
    }

    async fn with_warm_cache(
        market: Arc<dyn MarketDataProvider>,
        warm_cache: Arc<WarmCache>,
    ) -> Self {
        let gemini = Arc::new(CountingNoCallGemini {
            calls: Arc::new(AtomicUsize::new(0)),
        });
        let mut state = build_analysis_test_state(market, gemini, PASSCODE);
        state.deps = Arc::new(ScenarioEngineDeps {
            warm_cache,
            ..state.deps.as_ref().clone()
        });
        state.llm_limiter = Arc::new(nami_server::ratelimit::InMemoryRateLimiter::with_disabled(
            state.llm_limiter.spec(),
            true,
        ));
        let store = state.store.clone();
        let app = build_router(state);
        let cookie = mint_admin_cookie(&app, PASSCODE).await;
        Self { app, cookie, store }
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
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| json!(String::from_utf8_lossy(&bytes))),
        )
    }

    async fn post(&self, uri: &str, body: Value) -> Value {
        let (status, reply) = self.send(Method::POST, uri, body).await;
        assert!(status.is_success(), "{uri}: {status} {reply}");
        reply
    }

    async fn get(&self, uri: &str) -> Value {
        let (status, reply) = self.send(Method::GET, uri, Value::Null).await;
        assert!(status.is_success(), "{uri}: {status} {reply}");
        reply
    }

    async fn save(&self, name: &str, fields: Value) -> String {
        let mut body = json!({"name": name, "holdings_mode": "shares"});
        body.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        self.post("/api/portfolios", body).await["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn nav(&self, id: &str) -> f64 {
        self.post("/api/valuation/mtm", json!({"portfolio_id": id}))
            .await["nav"]
            .as_f64()
            .unwrap()
    }
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() <= 1e-6 * b.abs().max(1.0), "{a} != {b}");
}

fn aapl(quantity: f64) -> Value {
    json!({"position_id": "stock", "ticker": "AAPL", "quantity": quantity, "account": "Main"})
}

#[tokio::test]
async fn unmodeled_assets_and_loans_do_not_change_the_loss_on_the_same_shares() {
    let c = Client::new().await;
    let plain = c.save("Plain", json!({"positions": [aapl(10.0)]})).await;
    let house = c
        .save(
            "House",
            json!({"positions": [aapl(10.0), {"position_id": "house", "instrument_name": "House",
                "asset_class": "manual_asset", "input_mode": "manual_valuation",
                "valuation_method": "manual_total", "manual_market_value": 90_000.0}]}),
        )
        .await;
    let loan = c
        .save(
            "Loan",
            json!({"positions": [aapl(10.0), {"position_id": "loan", "instrument_name": "Loan",
                "asset_class": "liability", "input_mode": "manual_valuation", "is_liability": true,
                "valuation_method": "manual_total", "manual_market_value": 500.0}]}),
        )
        .await;
    assert!(c.nav(&house).await > c.nav(&plain).await + 80_000.0);
    assert!(c.nav(&loan).await < c.nav(&plain).await);

    let mut seen: Vec<[f64; 4]> = Vec::new();
    for id in [&plain, &house, &loan] {
        let matrix = c
            .post(
                "/api/stress/matrix",
                json!({"selectors": [{"portfolio_id": id}]}),
            )
            .await;
        let row = matrix.get(0).unwrap_or(&matrix["rows"][0]);
        let risk = c
            .post("/api/risk/analytics", json!({"portfolio_id": id}))
            .await;
        close(num(&risk["nav_reporting"]), c.nav(id).await);
        let reverse = c
            .post(
                "/api/stress/reverse",
                json!({"selector": {"portfolio_id": id}, "target_loss_pct": -0.1}),
            )
            .await;
        let paths = c
            .post(
                "/api/portfolios/monte-carlo",
                json!({"saved_portfolio_id": id, "num_paths": 200, "horizon_weeks": 4}),
            )
            .await;
        seen.push([
            num(&row["cells"][0]["pnl_reporting"]),
            num(&risk["var_es"]["var_95_reporting"]),
            num(&reverse["achieved_loss_reporting"]),
            num(&paths["distribution"]["es_99_reporting"]),
        ]);
    }
    for other in &seen[1..] {
        for (a, b) in other.iter().zip(&seen[0]) {
            close(*a, *b);
        }
    }
    assert!(seen[0][3] < c.nav(&plain).await, "{seen:?}");
}

#[tokio::test]
async fn share_books_saved_in_another_currency_run_on_every_engine() {
    let c = Client::new().await;
    let shares = json!({"AAPL": 10.0, "MSFT": 5.0});
    let usd = c.save("USD", json!({"position_quantities": shares})).await;
    let yen = c
        .save(
            "JPY",
            json!({"position_quantities": shares, "reporting_currency": "JPY"}),
        )
        .await;
    for (uri, body) in [
        ("/api/portfolios/profile", json!({})),
        ("/api/portfolios/stress-pack", json!({})),
        ("/api/portfolios/events-replay", json!({})),
        ("/api/portfolios/optimize", json!({})),
    ] {
        for id in [&usd, &yen] {
            let mut body = body.clone();
            body["saved_portfolio_id"] = json!(id);
            c.post(uri, body).await;
        }
    }
    let run = |id: String| {
        let body = json!({"saved_portfolio_id": id, "num_paths": 200, "horizon_weeks": 4});
        let c = &c;
        async move { c.post("/api/portfolios/monte-carlo", body).await }
    };
    let (in_usd, in_yen) = (run(usd.clone()).await, run(yen.clone()).await);
    assert_eq!(in_yen["reporting_currency"], "JPY");
    close(
        num(&in_yen["distribution"]["es_99_pct"]),
        num(&in_usd["distribution"]["es_99_pct"]),
    );
    let rate = num(&in_yen["distribution"]["es_99_reporting"])
        / num(&in_usd["distribution"]["es_99_reporting"]);
    assert!((100.0..300.0).contains(&rate), "{rate}");
}

#[tokio::test]
async fn editing_share_counts_updates_the_positions_the_engines_read() {
    let c = Client::new().await;
    let id = c
        .save(
            "Edited",
            json!({"position_quantities": {"AAPL": 10.0, "MSFT": 4.0},
                "positions": [aapl(6.0),
                    {"position_id": "second", "ticker": "AAPL", "quantity": 4.0, "account": "Joint"},
                    {"position_id": "ms", "ticker": "MSFT", "quantity": 4.0}]}),
        )
        .await;
    let uri = format!("/api/portfolios/{id}");
    let (status, saved) = c
        .send(
            Method::PUT,
            &uri,
            json!({"position_quantities": {"AAPL": 20.0, "TLT": 3.0}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let held: Vec<(&str, f64, &str)> = saved["positions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["ticker"].as_str().unwrap(),
                num(&p["quantity"]),
                p["account"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(held[0], ("AAPL", 12.0, "Main"));
    assert_eq!(held[1], ("AAPL", 8.0, "Joint"));
    assert_eq!((held[2].0, held[2].1), ("TLT", 3.0));
    assert_eq!(held.len(), 3);

    let (status, reply) = c
        .send(
            Method::PUT,
            &uri,
            json!({"holdings_mode": "weights", "holdings": {"AAPL": 1.0}}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");

    let before = c.nav(&id).await;
    let (status, _) = c.send(Method::PUT, &uri, json!({"name": "Renamed"})).await;
    assert_eq!(status, StatusCode::OK);
    close(c.nav(&id).await, before);
}

#[tokio::test]
async fn what_if_actions_do_what_they_say_or_fail() {
    let c = Client::new().await;
    let id = c.save("Book", json!({"positions": [aapl(10.0)]})).await;
    let nav = c.nav(&id).await;
    let price = nav / 10.0;
    let simulate = |selector: Value, action: Value| {
        let c = &c;
        async move {
            c.send(
                Method::POST,
                "/api/what-if/simulate",
                json!({"selector": selector, "actions": [action]}),
            )
            .await
        }
    };
    let book = json!({"portfolio_id": id});
    let sample = json!({"portfolio_key": "us_tech_growth"});

    let (_, bought) = simulate(
        sample.clone(),
        json!({"type":"buy_shares","ticker":"AAPL","shares":10}),
    )
    .await;
    close(num(&bought["before"]["nav"]), 100_000.0);
    close(num(&bought["nav_delta"]), 0.0);
    close(num(&bought["cash_delta"]), -10.0 * price);
    assert!(
        bought["notes"][0].as_str().unwrap().contains("borrowed"),
        "{}",
        bought["notes"]
    );

    let (_, shocked) = simulate(
        sample,
        json!({"type":"price_shock","ticker":"NVDA","pct_change":-0.5}),
    )
    .await;
    assert!(
        num(&shocked["nav_delta"]) < -100.0,
        "{}",
        shocked["nav_delta"]
    );

    for currency in ["USD", "JPY", "GBP"] {
        let (status, cash) = simulate(
            book.clone(),
            json!({"type":"cashflow","amount_reporting":1000.0,"currency":currency}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cash}");
        close(num(&cash["nav_delta"]), 1000.0);
    }

    let (_, opened) = simulate(
        book.clone(),
        json!({"type":"set_weight","ticker":"TLT","weight":0.2}),
    )
    .await;
    close(num(&opened["nav_delta"]), 0.0);
    close(num(&opened["cash_delta"]), -0.2 * nav);
    let (_, rebalanced) = simulate(
        book.clone(),
        json!({"type":"rebalance_to_target","target_weights":{"AAPL":0.5,"SPY":0.5}}),
    )
    .await;
    close(num(&rebalanced["after"]["nav"]), nav);

    let (status, reply) = simulate(
        book,
        json!({"type":"sell_shares","ticker":"NVDA","shares":1}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
}

#[tokio::test]
async fn net_short_books_are_refused_instead_of_flipping_every_sign() {
    let c = Client::new().await;
    let id = c
        .save(
            "Short",
            json!({"positions": [aapl(-10.0), {"position_id": "ms", "ticker": "MSFT", "quantity": 2.0}]}),
        )
        .await;
    let valued = c
        .post("/api/valuation/mtm", json!({"portfolio_id": id}))
        .await;
    assert!(num(&valued["risk_weights"]["AAPL"]) < 0.0);
    assert!(num(&valued["risk_weights"]["MSFT"]) > 0.0);
    assert!(num(&valued["gross_exposure"]) > 1.0);
    let (status, reply) = c
        .send(
            Method::POST,
            "/api/risk/analytics",
            json!({"portfolio_id": id}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        reply["detail"].as_str().unwrap().contains("net short"),
        "{reply}"
    );
}

#[tokio::test]
async fn group_history_is_converted_before_returns_are_computed() {
    let c = Client::new().await;
    let id = c.save("Member", json!({"positions": [aapl(10.0)]})).await;
    let group = c
        .post(
            "/api/groups",
            json!({"name":"Household","member_portfolio_ids":[id],"reporting_currency":"USD"}),
        )
        .await;
    let group = group["id"]
        .as_str()
        .or(group["group"]["id"].as_str())
        .unwrap();
    c.post(&format!("/api/groups/{group}/snapshots"), json!({}))
        .await;
    let nav = |ccy: &'static str| {
        let c = &c;
        async move {
            let perf = c
                .post(
                    "/api/performance",
                    json!({"group_id": group, "reporting_currency": ccy}),
                )
                .await;
            num(&perf["nav_history"][0]["nav"])
        }
    };
    let rate = nav("JPY").await / nav("USD").await;
    assert!((100.0..300.0).contains(&rate), "{rate}");
}

#[tokio::test]
async fn visitor_portfolio_key_with_multibyte_text_is_a_client_error() {
    let c = Client::new().await;
    for uri in [
        "/api/portfolios/profile",
        "/api/portfolios/stress-pack",
        "/api/portfolios/monte-carlo",
    ] {
        let (status, _) = c
            .send(Method::POST, uri, json!({"portfolio_key": "a日本語"}))
            .await;
        assert!(status.is_client_error(), "{uri}: {status}");
    }
}

#[tokio::test]
async fn ask_runs_the_stress_the_user_stated() {
    let c = Client::new().await;
    let ask = |prompt: &str, extra: Value| {
        let mut body = json!({"prompt": prompt, "portfolio_holdings": {"SPY": 0.6, "AAPL": 0.4},
            "portfolio_nav": 100_000.0, "reporting_currency": "USD", "client_surface": "web"});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let c = &c;
        async move { c.post("/api/analysis/ask", body).await }
    };
    let run_of = |reply: Value| {
        let id = reply["run_id"].as_str().unwrap().to_string();
        let uri = format!("/api/analysis/runs/{id}");
        let c = &c;
        async move { c.send(Method::GET, &uri, Value::Null).await.1 }
    };

    for prompt in ["What if SPY drops 30%?", "SPYが30%下落したら？"] {
        let reply = ask(prompt, json!({})).await;
        assert_eq!(reply["parent_run_id"], Value::Null, "one run, not a branch");
        let run = run_of(reply).await;
        assert_eq!(run["factor_shocks"], json!({"SPY": -0.3}), "{prompt}");
        assert_eq!(run["payload"]["scenario_label"], "SPY -30%");
        assert!(
            num(&run["payload"]["portfolio_pnl"]["total_pnl"]) < -0.1,
            "{}",
            run["payload"]["portfolio_pnl"]
        );
    }

    // Nothing is computed for a stress nami cannot identify.
    for prompt in [
        "Run the covid pandemic scenario",
        "What if aliens land?",
        "What would a zombie apocalypse do?",
        "火山が噴火する災害が起きたら？",
        "Shock SPY 20%",
    ] {
        let reply = ask(prompt, json!({})).await;
        assert_eq!(reply["run_id"], "", "{prompt}: {reply}");
        assert!(!reply["clarification"]["options"]
            .as_array()
            .unwrap()
            .is_empty());
    }
    let (status, _) = c
        .send(
            Method::POST,
            "/api/analysis/runs",
            json!({"scenario_key": "covid", "portfolio_holdings": {"SPY": 1.0}}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // A default nobody asked for is named beside its numbers.
    let default_note = "No scenario was named";
    let vague = ask("Explain my loss", json!({})).await;
    let text = vague["answer_markdown"].as_str().unwrap();
    assert!(text.starts_with(default_note), "{text}");
    let named = ask("Run the AI capex unwind", json!({})).await;
    let text = named["answer_markdown"].as_str().unwrap();
    assert!(!text.contains(default_note), "{text}");

    // An edit changes only what was edited, and uses the parent's completion setting.
    let first = ask("Run the AI capex unwind", json!({})).await;
    let base = run_of(first.clone()).await;
    let edited = ask(
        "Set SPY to -20%",
        json!({"analysis_id": first["analysis_id"], "run_id": first["run_id"]}),
    )
    .await;
    let child = run_of(edited).await;
    let mut expected = base["factor_shocks"].clone();
    expected["SPY"] = json!(-0.2);
    assert_eq!(child["factor_shocks"], expected);
    assert_eq!(child["completion_enabled"], base["completion_enabled"]);

    // A dollar portfolio value shown in yen is converted, not relabeled.
    let yen = ask("Run the AI capex unwind in JPY", json!({})).await;
    let run = run_of(yen.clone()).await;
    assert_eq!(run["reporting_currency"], "USD");
    assert_eq!(num(&run["nav_reporting"]), 100_000.0);
    assert_eq!(yen["reporting_currency"], "JPY");
}

/// Selling once dropped every hand-valued holding, and the money from a sale went nowhere.
#[tokio::test]
async fn what_if_trades_move_money_between_holdings_and_cash() {
    let c = Client::new().await;
    let loan = json!({"position_id": "loan", "instrument_name": "Loan", "asset_class": "liability",
        "input_mode": "manual_valuation", "is_liability": true, "currency": "USD",
        "manual_market_value": 500.0, "valuation_method": "manual_total"});
    let house = json!({"position_id": "house", "instrument_name": "House", "asset_class": "manual_asset",
        "input_mode": "manual_valuation", "currency": "USD",
        "manual_market_value": 9000.0, "valuation_method": "manual_total"});
    let cash = json!({"position_id": "cash", "instrument_name": "Cash", "asset_class": "cash",
        "input_mode": "monetary_balance", "currency": "USD", "quantity": 50.0,
        "valuation_method": "cash_par"});
    let msft = json!({"position_id": "ms", "ticker": "MSFT", "quantity": 4.0});
    let id = c
        .save(
            "Household",
            json!({"positions": [aapl(10.0), msft, cash, loan, house]}),
        )
        .await;
    let nav = c.nav(&id).await;
    let one = c.save("One", json!({"positions": [aapl(1.0)]})).await;
    let price = c.nav(&one).await;
    let send = |action: Value| {
        let (c, id) = (&c, &id);
        async move {
            c.send(
                Method::POST,
                "/api/what-if/simulate",
                json!({"selector": {"portfolio_id": id}, "actions": [action]}),
            )
            .await
        }
    };
    let value = |sim: &Value, name: &str| -> f64 {
        sim["after"]["positions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["ticker"] == name || p["instrument_name"] == name)
            .map(|p| num(&p["reporting_market_value"]))
            .sum()
    };

    let (_, sold) = send(json!({"type": "sell_shares", "ticker": "AAPL", "shares": 4})).await;
    close(num(&sold["after"]["nav"]), nav);
    close(num(&sold["cash_delta"]), 4.0 * price);
    close(value(&sold, "AAPL"), 6.0 * price);
    close(value(&sold, "House"), 9000.0);
    close(num(&sold["after"]["total_liabilities"]), 500.0);
    assert_eq!(sold["notes"], json!([]));

    // A stated price decides what the sale brings in, not what the rest is worth.
    let (_, above) = send(json!({"type": "sell_shares", "ticker": "AAPL", "shares": 4,
        "price_local": 2.0 * price}))
    .await;
    close(num(&above["nav_delta"]), 4.0 * price);
    close(value(&above, "AAPL"), 6.0 * price);

    let (_, set) = send(json!({"type": "set_weight", "ticker": "AAPL", "weight": 0.1})).await;
    close(num(&set["after"]["nav"]), nav);
    close(value(&set, "AAPL"), 0.1 * nav);

    // Targets cover the traded holdings and cash, so the house and the loan stay put.
    let (_, target) = send(json!({"type": "rebalance_to_target",
        "target_weights": {"AAPL": 0.25, "SPY": 0.5}}))
    .await;
    let traded = nav - 9000.0 + 500.0;
    close(num(&target["after"]["nav"]), nav);
    close(value(&target, "AAPL"), 0.25 * traded);
    close(value(&target, "SPY"), 0.5 * traded);
    close(value(&target, "MSFT"), 0.0);
    close(num(&target["after"]["cash_balance"]), 0.25 * traded);

    // A price move changes the holding's size, not whether its risk is modeled.
    let (_, moved) =
        send(json!({"type": "price_shock", "ticker": "AAPL", "pct_change": -0.2})).await;
    close(num(&moved["nav_delta"]), -2.0 * price);
    assert!(num(&moved["after"]["risk_weights"]["AAPL"]) > 0.0);

    for bad in [
        json!({"type": "sell_shares", "ticker": "AAPL", "shares": 11}),
        json!({"type": "sell_shares", "ticker": "AAPL", "shares": -1}),
        json!({"type": "price_shock", "ticker": "AAPL", "pct_change": -20}),
        json!({"type": "fx_override", "currency": "JPY", "rate_to_reporting": 0}),
    ] {
        let (status, reply) = send(bad).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    }
}

#[tokio::test]
async fn importing_an_updated_quantity_replaces_the_old_one() {
    let c = Client::new().await;
    let id = c
        .save(
            "Imported",
            json!({
                "reporting_currency": "JPY",
                "positions": [{"position_id": "stock", "ticker": "AAPL", "quantity": 10.0}],
            }),
        )
        .await;
    let ten = c.nav(&id).await;
    let import = |text: &str, extra: Value| {
        let mut body =
            json!({"portfolio_id": id, "provider": "csv", "raw_text": text, "dry_run": false});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body
    };
    let report = c
        .post("/api/reconcile", import("AAPL,12\nBAD,abc", json!({})))
        .await;
    assert_eq!(report["changed_count"], 1);
    assert_eq!(report["added_count"], 0);
    assert!(report["warnings"].to_string().contains("BAD"), "{report}");
    close(c.nav(&id).await, ten * 1.2);

    // A new row without a currency is priced in its own, not in the reporting currency.
    c.post("/api/reconcile", import("MSFT,1", json!({}))).await;
    let valued = c
        .post("/api/valuation/mtm", json!({"portfolio_id": id}))
        .await;
    let msft = valued["positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["ticker"] == "MSFT")
        .unwrap()
        .clone();
    assert_eq!(msft["original_currency"], "USD");

    let gone = json!({"mark_missing_removed": true, "confirm_remove_missing": true});
    let report = c.post("/api/reconcile", import("MSFT,1", gone)).await;
    assert_eq!(report["removed_count"], 1);
    assert_eq!(report["proposed_positions"].as_array().unwrap().len(), 1);
}

/// Constant daily closes in the unit the provider reports, plus one 4-for-1 split.
struct QuotedMarket;

const QUOTES: &[(&str, f64, &str)] = &[
    ("AAPL", 200.0, "USD"),
    ("VOD.L", 80.0, "GBp"),
    ("DOLLARS.L", 500.0, "USD"),
    ("SPY", 600.0, "USD"),
    ("GBPUSD=X", 1.25, "USD"),
    ("USDJPY=X", 150.0, "JPY"),
];

fn split_day() -> NaiveDate {
    latest_market_date() - Duration::days(10)
}

#[async_trait]
impl MarketDataProvider for QuotedMarket {
    async fn fetch_weekly_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_weeks: Option<usize>,
    ) -> nami_core::errors::Result<TimeSeriesMatrix> {
        SyntheticMarket
            .fetch_weekly_prices(tickers, start, end, lookback_weeks)
            .await
    }

    async fn fetch_daily_prices(
        &self,
        tickers: &[String],
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
        lookback_days: Option<usize>,
        auto_adjust: bool,
    ) -> nami_core::errors::Result<TimeSeriesMatrix> {
        let mut prices = SyntheticMarket
            .fetch_daily_prices(tickers, start, end, lookback_days, auto_adjust)
            .await?;
        for row in &mut prices.rows {
            for (px, ticker) in row.iter_mut().zip(&prices.columns) {
                if let Some((_, quote, _)) = QUOTES.iter().find(|(t, _, _)| t == ticker) {
                    *px = *quote;
                }
            }
        }
        Ok(prices)
    }

    async fn fetch_quote_currencies(&self, tickers: &[String]) -> HashMap<String, Option<String>> {
        let unit = |ticker: &str| {
            let quote = QUOTES.iter().find(|(t, _, _)| *t == ticker);
            quote.map(|(_, _, unit)| unit.to_string())
        };
        tickers.iter().map(|t| (t.clone(), unit(t))).collect()
    }

    async fn fetch_splits(
        &self,
        tickers: &[String],
        since: NaiveDate,
    ) -> HashMap<String, Vec<SplitEvent>> {
        let splits = |ticker: &str| {
            let split = SplitEvent {
                date: split_day(),
                numerator: 4.0,
                denominator: 1.0,
            };
            let applies = ticker == "AAPL" && split.date > since;
            applies.then_some(split).into_iter().collect()
        };
        tickers.iter().map(|t| (t.clone(), splits(t))).collect()
    }
}

#[tokio::test]
async fn london_lines_are_valued_and_shocked_in_the_unit_the_provider_quotes() {
    let c = Client::on(Arc::new(QuotedMarket)).await;
    let line = |ticker: &str, extra: Value| {
        let mut position = json!({"position_id": "line", "ticker": ticker, "quantity": 100.0});
        position
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!({"positions": [position]})
    };
    let typed =
        json!({"currency": "GBP", "manual_price": 50.0, "valuation_method": "manual_price"});
    for (name, fields, expected) in [
        ("Pence", line("VOD.L", json!({})), 100.0 * 0.80 * 1.25),
        ("Dollars", line("DOLLARS.L", json!({})), 100.0 * 500.0),
        ("Typed pence", line("VOD.L", typed), 100.0 * 0.50 * 1.25),
    ] {
        let id = c.save(name, fields).await;
        close(c.nav(&id).await, expected);
        let ticker = if name == "Dollars" {
            "DOLLARS.L"
        } else {
            "VOD.L"
        };
        let shocked = c
            .post(
                "/api/what-if/simulate",
                json!({"selector": {"portfolio_id": id},
                    "actions": [{"type": "price_shock", "ticker": ticker, "pct_change": -0.1}]}),
            )
            .await;
        close(num(&shocked["nav_delta"]), -0.1 * expected);
    }
}

#[tokio::test]
async fn share_plan_converts_a_dollar_quoted_london_line_from_dollars() {
    let c = Client::on(Arc::new(QuotedMarket)).await;
    let plan = c
        .post(
            "/api/portfolios/optimize",
            json!({"portfolio_holdings": {"AAPL": 0.5, "DOLLARS.L": 0.5}, "portfolio_nav": 100_000.0, "reporting_currency": "USD"}),
        )
        .await;
    let rows = plan["executable_plan"]["rows"].as_array().unwrap();
    let row = rows.iter().find(|r| r["ticker"] == "DOLLARS.L").unwrap();
    assert_eq!(row["currency"], "USD", "{row}");
    close(num(&row["mark_price_local"]), 500.0);
    close(num(&row["fx_rate_to_reporting"]), 1.0);
}

#[tokio::test]
async fn hypothetical_edits_use_real_units_and_rates_or_are_refused() {
    let c = Client::on(Arc::new(QuotedMarket)).await;
    let id = c.save("Book", json!({"positions": [aapl(10.0)]})).await;
    let edit = |edit: Value| {
        let c = &c;
        let body = json!({"selector": {"portfolio_id": id}, "num_paths": 2000,
            "hypothetical_edits": [edit]});
        async move {
            c.send(Method::POST, "/api/predictive-stress/baseline", body)
                .await
        }
    };
    for (accepted, expected) in [
        (
            json!({"action": "add_shares", "ticker": "VOD.L", "quantity_delta": 100.0}),
            100.0,
        ),
        (
            json!({"action": "add_shares", "ticker": "DOLLARS.L", "quantity_delta": 2.0}),
            1_000.0,
        ),
        (
            json!({"action": "add_cash", "ticker": "CASH", "currency": "GBP", "quantity_delta": 400.0}),
            500.0,
        ),
    ] {
        let (status, run) = edit(accepted).await;
        assert_eq!(status, StatusCode::OK, "{run}");
        let change = &run["books"][0]["before_after"][0];
        close(
            num(&change["after_nav_reporting"]) - num(&change["before_nav_reporting"]),
            expected,
        );
    }
    for refused in [
        json!({"action": "add_shares", "ticker": "AAPL", "quantity_delta": -5.0}),
        json!({"action": "add_cash", "ticker": "CASH", "currency": "KRW", "quantity_delta": 1.0}),
    ] {
        let (status, reply) = edit(refused).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
    }
}

#[tokio::test]
async fn units_counted_before_a_split_are_restated_or_named_in_a_warning() {
    let c = Client::on(Arc::new(QuotedMarket)).await;
    let id = c.save("Book", json!({"positions": [aapl(40.0)]})).await;
    let uri = format!("/api/portfolios/{id}/snapshots");
    let before_split = split_day() - Duration::days(20);
    let snapshot = |fields: Value| {
        let mut body = json!({"as_of_date": before_split, "holdings_mode": "shares"});
        body.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let (c, uri) = (&c, &uri);
        async move { c.send(Method::POST, uri, body).await }
    };
    let mtm = |snapshot_id: Value| {
        let (c, id) = (&c, &id);
        async move {
            c.post(
                "/api/valuation/mtm",
                json!({"portfolio_id": id, "snapshot_id": snapshot_id}),
            )
            .await
        }
    };
    let warning = |value: &Value| {
        let lines = value.as_array().unwrap().iter();
        lines
            .filter_map(Value::as_str)
            .find(|w| w.contains("AAPL") && w.contains("4") && w.contains("split"))
            .map(str::to_string)
    };
    let ten = json!({"AAPL": 10.0});

    // Ten shares before a 4-for-1 split are forty of the shares that today's prices refer to.
    let (status, counted) = snapshot(json!({"position_quantities": ten,
        "corporate_action_basis": "unadjusted_as_of_date"}))
    .await;
    assert_eq!(status, StatusCode::OK, "{counted}");
    close(num(&counted["nav"]), 40.0 * 200.0);
    close(num(&counted["position_quantities"]["AAPL"]), 10.0);
    close(num(&counted["mark_prices"]["AAPL"]), 800.0);
    let valued = mtm(counted["id"].clone()).await;
    close(num(&valued["nav"]), 40.0 * 200.0);
    assert!(
        warning(&valued["warnings"]).is_some(),
        "{}",
        valued["warnings"]
    );

    // Nothing says how these ten were counted: keep the number and say what happened since.
    let (status, unknown) = snapshot(json!({"position_quantities": ten})).await;
    assert_eq!(status, StatusCode::OK, "{unknown}");
    assert_eq!(unknown["corporate_action_basis"], "unspecified");
    let valued = mtm(unknown["id"].clone()).await;
    close(num(&valued["nav"]), 10.0 * 200.0);
    let note = warning(&valued["warnings"]).expect("split warning");
    assert!(note.contains(&split_day().to_string()), "{note}");

    // Units copied from the live book were counted today, whatever date the snapshot carries.
    let (status, copied) = snapshot(json!({})).await;
    assert_eq!(status, StatusCode::OK, "{copied}");
    assert_eq!(copied["corporate_action_basis"], "split_adjusted_current");
    let valued = mtm(copied["id"].clone()).await;
    assert!(
        warning(&valued["warnings"]).is_none(),
        "{}",
        valued["warnings"]
    );
    let (status, reply) =
        snapshot(json!({"corporate_action_basis": "unadjusted_as_of_date"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
}

#[tokio::test]
async fn a_backdated_mcp_snapshot_says_its_units_are_the_current_ones() {
    let c = Client::on(Arc::new(QuotedMarket)).await;
    let id = c.save("Book", json!({"positions": [aapl(40.0)]})).await;
    let token =
        mint_oauth_token_with_scope(&c.app, PASSCODE, "portfolio:read portfolio:write").await;
    let reply = mcp_call(
        &c.app,
        &token,
        "save_portfolio_snapshot",
        json!({"portfolio_id": id, "as_of_date": split_day() - Duration::days(20)}),
    )
    .await;
    let snapshot = &reply["structuredContent"]["snapshot"];
    assert_eq!(
        snapshot["snapshot_provenance"], "backfilled_from_current",
        "{reply}"
    );
    assert_eq!(snapshot["corporate_action_basis"], "split_adjusted_current");
}

fn deposit(amount: f64) -> Value {
    json!({"date": "2026-11-02", "kind": "deposit", "amount": amount, "currency": "USD"})
}

/// A book of ten shares that was also valued on October 1, before the deposits on November 2.
async fn book_with_history(c: &Client, name: &str) -> (String, String) {
    let id = c
        .save(name, json!({"position_quantities": {"AAPL": 10.0}}))
        .await;
    let snapshots = format!("/api/portfolios/{id}/snapshots");
    c.post(&snapshots, snapshot_of("2026-10-01", json!([])))
        .await;
    (id, snapshots)
}

fn snapshot_of(date: &str, cash_flows: Value) -> Value {
    json!({"as_of_date": date, "holdings_mode": "shares",
        "position_quantities": {"AAPL": 10.0}, "cash_flows": cash_flows})
}

async fn returns(c: &Client, book: &str) -> Value {
    figures(
        &c.post("/api/performance", json!({"portfolio_id": book}))
            .await,
    )
}

/// Every figure that a deposit changes, the net deposits first.
fn figures(p: &Value) -> Value {
    [
        "net_external_cashflows",
        "ytd_return",
        "twr_total",
        "mwr_xirr",
        "nav_history",
    ]
    .iter()
    .map(|field| p[*field].clone())
    .collect()
}

#[tokio::test]
async fn a_corrected_snapshot_counts_only_its_own_deposit() {
    let c = Client::new().await;
    let (right, snapshots) = book_with_history(&c, "Right the first time").await;
    c.post(
        &snapshots,
        snapshot_of("2026-11-02", json!([deposit(150.0)])),
    )
    .await;

    let (fixed, snapshots) = book_with_history(&c, "Corrected").await;
    c.post(
        &snapshots,
        snapshot_of("2026-11-02", json!([deposit(100.0)])),
    )
    .await;
    let mut correction = snapshot_of("2026-11-02", json!([deposit(150.0)]));
    let (status, reply) = c.send(Method::POST, &snapshots, correction.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    let detail = reply["detail"].as_str().unwrap();
    assert!(detail.contains("deposit 100 USD"), "{detail}");
    assert!(detail.contains("replaces_same_date"), "{detail}");
    assert_eq!(c.get(&snapshots).await.as_array().unwrap().len(), 2);

    correction["replaces_same_date"] = json!(true);
    let saved = c.post(&snapshots, correction.clone()).await;
    assert_eq!(returns(&c, &fixed).await, returns(&c, &right).await);

    // The earlier snapshot is kept, so deleting the correction brings it back.
    let uri = format!("{snapshots}/{}", saved["id"].as_str().unwrap());
    let (status, reply) = c.send(Method::DELETE, &uri, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    close(num(&returns(&c, &fixed).await[0]), 100.0);

    // With the wrong date, the deposit to correct would stay and the new one would be added.
    correction["as_of_date"] = json!("2026-11-03");
    let (status, reply) = c.send(Method::POST, &snapshots, correction).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
    assert!(reply.to_string().contains("2026-11-03"), "{reply}");
    assert_eq!(c.get(&snapshots).await.as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn cash_flows_of_one_day_add_up_when_the_caller_says_so() {
    let c = Client::new().await;
    let (book, snapshots) = book_with_history(&c, "Two deposits").await;
    let mut last = Value::Null;
    for (flows, replaces, counted) in [
        (json!([deposit(100.0)]), None, 100.0),
        (json!([deposit(40.0)]), Some(false), 140.0),
        (json!([]), Some(true), 0.0),
        // Nothing counts for that day any more, so there is nothing to ask.
        (json!([deposit(70.0)]), None, 70.0),
    ] {
        let mut snapshot = snapshot_of("2026-11-02", flows);
        if let Some(replaces) = replaces {
            snapshot["replaces_same_date"] = json!(replaces);
        }
        last = c.post(&snapshots, snapshot).await;
        close(num(&returns(&c, &book).await[0]), counted);
        // Only corrections carry the field, so earlier versions can still read the others.
        let stored = last.get("replaces_same_date").and_then(Value::as_bool);
        assert_eq!(stored, replaces.filter(|r| *r), "{last}");
    }
    // A snapshot without cash flows would leave that deposit in place, or was meant to remove it.
    let unclear = snapshot_of("2026-11-02", json!([]));
    let (status, reply) = c.send(Method::POST, &snapshots, unclear).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply} after {last}");
}

#[tokio::test]
async fn a_cash_flow_repeated_with_its_key_needs_no_answer() {
    let c = Client::new().await;
    let (book, snapshots) = book_with_history(&c, "Keyed").await;
    for amount in [100.0, 150.0] {
        let mut flow = deposit(amount);
        flow["idempotency_key"] = json!("november-deposit");
        c.post(&snapshots, snapshot_of("2026-11-02", json!([flow])))
            .await;
        close(num(&returns(&c, &book).await[0]), amount);
    }
}

#[tokio::test]
async fn a_deposit_counts_even_when_its_snapshot_lacks_a_price() {
    let c = Client::new().await;
    let (book, snapshots) = book_with_history(&c, "Unpriced fund").await;
    let mut snapshot = snapshot_of("2026-11-02", json!([deposit(100.0)]));
    snapshot["positions"] = json!([aapl(10.0), {"position_id": "fund", "instrument_name": "Fund",
        "asset_class": "manual_asset", "input_mode": "manual_valuation",
        "valuation_method": "manual_total"}]);
    let saved = c.post(&snapshots, snapshot).await;
    assert_eq!(saved["pricing_complete"], json!(false), "{saved}");
    close(num(&returns(&c, &book).await[0]), 100.0);
}

async fn group_of(c: &Client, fields: Value) -> String {
    let mut body = json!({"name": "Household"});
    body.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    let group = c.post("/api/groups", body).await;
    group["id"].as_str().unwrap().to_string()
}

/// Values a group on a past date: its members' own snapshots of that date added up.
async fn value_group(c: &Client, group: &str, date: &str, members: &[&str]) {
    let mut nav = 0.0;
    for id in members {
        let saved = c.get(&format!("/api/portfolios/{id}/snapshots")).await;
        let own = saved
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["as_of_date"] == date);
        nav += num(&own.unwrap()["nav"]);
    }
    let record = json!({"id": "", "group_id": group, "as_of_date": date, "nav": nav,
        "reporting_currency": "USD", "gross_assets": nav, "total_liabilities": 0.0,
        "member_portfolio_ids": members, "created_at": "2026-12-01T00:00:00Z"});
    c.store
        .save_group_snapshot(group, &serde_json::from_value(record).unwrap())
        .await
        .unwrap();
}

/// Records a transaction of November 2 in the list instead of with a snapshot.
async fn record(c: &Client, book: &str, fields: Value) {
    let mut transaction = json!({"id": "", "portfolio_id": book, "trade_date": "2026-11-02",
        "currency": "USD", "created_at": "2026-11-02T00:00:00Z"});
    transaction
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    c.post("/api/transactions", transaction).await;
}

async fn group_performance(c: &Client, group: &str) -> Value {
    c.post("/api/performance", json!({"group_id": group})).await
}

/// The net deposits and every return, without the list of values.
fn same_returns(a: &Value, b: &Value) {
    let (a, b) = (figures(a), figures(b));
    for i in 0..4 {
        close(num(&a[i]), num(&b[i]));
    }
}

#[tokio::test]
async fn a_group_reports_the_same_returns_as_its_only_member() {
    let c = Client::new().await;
    let (book, snapshots) = book_with_history(&c, "Member").await;
    let mut corrected = deposit(150.0);
    corrected["idempotency_key"] = json!("salary");
    for (flow, replaces) in [(deposit(100.0), false), (corrected, true)] {
        let mut snapshot = snapshot_of("2026-11-02", json!([flow]));
        snapshot["replaces_same_date"] = json!(replaces);
        c.post(&snapshots, snapshot).await;
    }
    let listed = json!({"kind": "deposit", "gross_amount": 150.0, "idempotency_key": "salary"});
    record(&c, &book, listed).await;
    let alone = returns(&c, &book).await;
    close(num(&alone[0]), 150.0);

    let direct = group_of(&c, json!({"member_portfolio_ids": [book]})).await;
    let nested = group_of(&c, json!({"member_group_ids": [direct]})).await;
    let by_rule = group_of(
        &c,
        json!({"kind": "dynamic", "dynamic_rule": {"op": "portfolio_in", "values": [book]}}),
    )
    .await;
    for group in [direct, nested, by_rule] {
        for date in ["2026-10-01", "2026-11-02"] {
            value_group(&c, &group, date, &[&book]).await;
        }
        assert_eq!(figures(&group_performance(&c, &group).await), alone);
    }
}

#[tokio::test]
async fn money_moved_between_members_changes_nothing_for_their_group() {
    let c = Client::new().await;
    let (from, from_snapshots) = book_with_history(&c, "From").await;
    let (to, to_snapshots) = book_with_history(&c, "To").await;
    let group = group_of(&c, json!({"member_portfolio_ids": [from, to]})).await;
    value_group(&c, &group, "2026-10-01", &[&from, &to]).await;
    let before = group_performance(&c, &group).await;

    // Both sides may carry the key of the one transfer they describe.
    let mut moved = deposit(500.0);
    moved["idempotency_key"] = json!("one-transfer");
    c.post(&to_snapshots, snapshot_of("2026-11-02", json!([moved])))
        .await;
    moved["kind"] = json!("withdrawal");
    c.post(&from_snapshots, snapshot_of("2026-11-02", json!([moved])))
        .await;
    same_returns(&group_performance(&c, &group).await, &before);
}

#[tokio::test]
async fn a_member_emptied_by_a_transfer_still_counts_its_withdrawal() {
    for listed in [false, true] {
        let c = Client::new().await;
        let shares = |account: &str, quantity: f64| {
            json!({"position_id": account, "ticker": "AAPL", "quantity": quantity,
                "account": account})
        };
        let mut books = Vec::new();
        for name in ["old", "new"] {
            let id = c
                .save(name, json!({"positions": [shares(name, 10.0)]}))
                .await;
            let snapshots = format!("/api/portfolios/{id}/snapshots");
            c.post(&snapshots, snapshot_of("2026-10-01", json!([])))
                .await;
            books.push((id, snapshots));
        }
        let [(old, old_snapshots), (new, new_snapshots)] = &books[..] else {
            unreachable!()
        };
        let group = group_of(&c, json!({"member_portfolio_ids": [old, new]})).await;
        value_group(&c, &group, "2026-10-01", &[old, new]).await;
        let before = group_performance(&c, &group).await;

        let mut withdrawal = deposit(1_500.0);
        withdrawal["kind"] = json!("withdrawal");
        if listed {
            let fields = json!({"kind": "withdrawal", "gross_amount": 1_500.0});
            record(&c, old, fields).await;
        } else {
            c.post(
                old_snapshots,
                snapshot_of("2026-11-02", json!([withdrawal])),
            )
            .await;
        }
        c.post(
            new_snapshots,
            snapshot_of("2026-11-02", json!([deposit(1_500.0)])),
        )
        .await;
        c.post(
            &format!("/api/portfolios/saved/{new}/positions"),
            shares("new", 20.0),
        )
        .await;
        let position = format!("/api/portfolios/saved/{old}/positions/old");
        let (status, reply) = c.send(Method::DELETE, &position, Value::Null).await;
        assert!(status.is_success(), "{reply}");
        same_returns(&group_performance(&c, &group).await, &before);

        c.post(&format!("/api/portfolios/saved/{old}/archive"), json!({}))
            .await;
        same_returns(&group_performance(&c, &group).await, &before);
    }
}

#[tokio::test]
async fn a_group_with_part_of_a_portfolio_leaves_its_deposits_out_and_says_so() {
    let c = Client::new().await;
    let id = c
        .save(
            "Two stocks",
            json!({"position_quantities": {"AAPL": 10.0, "MSFT": 10.0}}),
        )
        .await;
    let snapshots = format!("/api/portfolios/{id}/snapshots");
    c.post(&snapshots, snapshot_of("2026-10-01", json!([])))
        .await;
    let rule = json!({"op": "ticker_in", "values": ["AAPL"]});
    let group = group_of(&c, json!({"kind": "dynamic", "dynamic_rule": rule})).await;
    value_group(&c, &group, "2026-10-01", &[&id]).await;
    let before = group_performance(&c, &group).await;

    // Nothing says that the money went into the one stock the group holds.
    c.post(
        &snapshots,
        snapshot_of("2026-11-02", json!([deposit(500.0)])),
    )
    .await;
    let after = group_performance(&c, &group).await;
    assert_eq!(figures(&after), figures(&before));
    let notes = after["prerequisites"].to_string();
    assert!(notes.contains("not all in this group"), "{notes}");
    assert!(!before["prerequisites"]
        .to_string()
        .contains("not all in this group"));
}

#[tokio::test]
async fn a_deposit_counts_for_a_group_only_while_the_portfolio_is_in_it() {
    let c = Client::new().await;
    let (first, first_snapshots) = book_with_history(&c, "First").await;
    let (joined, joined_snapshots) = book_with_history(&c, "Joined in November").await;
    let group = group_of(&c, json!({"member_portfolio_ids": [first, joined]})).await;
    for date in ["2026-11-16", "2026-12-01"] {
        for snapshots in [&first_snapshots, &joined_snapshots] {
            c.post(snapshots, snapshot_of(date, json!([]))).await;
        }
    }
    value_group(&c, &group, "2026-10-01", &[&first]).await;
    value_group(&c, &group, "2026-11-16", &[&first]).await;
    value_group(&c, &group, "2026-12-01", &[&first, &joined]).await;

    for (date, amount, counted) in [("2026-11-02", 100.0, 0.0), ("2026-11-24", 40.0, 40.0)] {
        let mut flow = deposit(amount);
        flow["date"] = json!(date);
        c.post(&joined_snapshots, snapshot_of(date, json!([flow])))
            .await;
        let net = &figures(&group_performance(&c, &group).await)[0];
        close(num(net), counted);
    }
}

#[tokio::test]
async fn a_portfolio_taken_out_of_a_group_still_explains_its_earlier_deposit() {
    let c = Client::new().await;
    let (stays, stays_snapshots) = book_with_history(&c, "Stays").await;
    let (leaves, leaves_snapshots) = book_with_history(&c, "Leaves").await;
    let listed = |ids: Value| json!({"name": "Listed", "member_portfolio_ids": ids});
    let by_rule = |ids: Value| {
        json!({"name": "By rule", "kind": "dynamic",
            "dynamic_rule": {"op": "portfolio_in", "values": ids}})
    };
    let direct = group_of(&c, listed(json!([stays, leaves]))).await;
    let picked = group_of(&c, by_rule(json!([stays, leaves]))).await;
    let nested = group_of(&c, json!({"member_group_ids": [picked]})).await;
    for (snapshots, flows) in [
        (&stays_snapshots, json!([])),
        (&leaves_snapshots, json!([deposit(100.0)])),
    ] {
        c.post(snapshots, snapshot_of("2026-11-02", flows)).await;
    }
    for group in [&direct, &picked, &nested] {
        for date in ["2026-10-01", "2026-11-02"] {
            value_group(&c, group, date, &[&stays, &leaves]).await;
        }
        close(num(&figures(&group_performance(&c, group).await)[0]), 100.0);
    }

    for (group, members) in [
        (&direct, listed(json!([stays]))),
        (&picked, by_rule(json!([stays]))),
    ] {
        let uri = format!("/api/groups/{group}");
        let (status, reply) = c.send(Method::PUT, &uri, members).await;
        assert!(status.is_success(), "{reply}");
    }
    // A rule may have picked only some of its holdings, and nothing recorded says which.
    for (group, counted) in [(&direct, 100.0), (&picked, 0.0), (&nested, 0.0)] {
        let after = group_performance(&c, group).await;
        close(num(&figures(&after)[0]), counted);
        let notes = after["prerequisites"].to_string();
        let left_out = notes.contains("not all in this group");
        assert_eq!(left_out, counted == 0.0, "{notes}");
    }
}

#[tokio::test]
async fn returns_say_when_the_cash_flows_of_a_deleted_member_are_lost() {
    let c = Client::new().await;
    let (stays, _) = book_with_history(&c, "Stays").await;
    let (closed, closed_snapshots) = book_with_history(&c, "Closed").await;
    let group = group_of(&c, json!({"member_portfolio_ids": [stays, closed]})).await;
    value_group(&c, &group, "2026-10-01", &[&stays, &closed]).await;
    let mut withdrawal = deposit(500.0);
    withdrawal["kind"] = json!("withdrawal");
    let emptied = snapshot_of("2026-11-02", json!([withdrawal]));
    c.post(&closed_snapshots, emptied).await;
    let notes = |performance: &Value| performance["prerequisites"].to_string();
    let before = group_performance(&c, &group).await;
    close(num(&figures(&before)[0]), -500.0);
    assert!(!notes(&before).contains("no longer exist"));

    let uri = format!("/api/portfolios/{closed}");
    let (status, reply) = c.send(Method::DELETE, &uri, Value::Null).await;
    assert!(status.is_success(), "{reply}");
    let after = group_performance(&c, &group).await;
    let expected = "1 portfolio(s) that were in this group no longer exist";
    assert!(notes(&after).contains(expected), "{}", notes(&after));
}

#[tokio::test]
async fn a_new_account_funded_by_a_deposit_is_not_a_gain_for_its_group() {
    let c = Client::new().await;
    let (first, first_snapshots) = book_with_history(&c, "First").await;
    let worth = num(&c.get(&first_snapshots).await[0]["nav"]);
    let group = group_of(&c, json!({"member_portfolio_ids": [first]})).await;
    value_group(&c, &group, "2026-10-01", &[&first]).await;
    let before = figures(&group_performance(&c, &group).await);

    let shares = json!({"position_id": "new", "ticker": "AAPL", "quantity": 10.0});
    let opened = c.save("Opened", json!({"positions": [shares]})).await;
    let snapshots = format!("/api/portfolios/{opened}/snapshots");
    let funded = snapshot_of("2026-11-02", json!([deposit(worth)]));
    c.post(&snapshots, funded).await;
    let members = json!({"name": "Household", "member_portfolio_ids": [first, opened]});
    let uri = format!("/api/groups/{group}");
    let (status, reply) = c.send(Method::PUT, &uri, members).await;
    assert!(status.is_success(), "{reply}");

    let after = figures(&group_performance(&c, &group).await);
    close(num(&after[0]), worth);
    for i in 1..4 {
        close(num(&after[i]), num(&before[i]));
    }
}

#[tokio::test]
async fn a_deposit_in_one_member_does_not_hide_purchases_in_another() {
    let c = Client::new().await;
    let (saver, snapshots) = book_with_history(&c, "Saver").await;
    c.post(
        &snapshots,
        snapshot_of("2026-11-02", json!([deposit(150.0)])),
    )
    .await;
    // This one tracks no cash and no deposits, so the money for a purchase came from outside.
    let (buyer, _) = book_with_history(&c, "Buyer").await;
    let purchase = json!({"kind": "buy", "ticker": "AAPL", "quantity": 2.0, "gross_amount": 300.0});
    record(&c, &buyer, purchase).await;

    let mut paid_in = 0.0;
    for (book, amount) in [(&saver, 150.0), (&buyer, 300.0)] {
        let net = num(&returns(&c, book).await[0]);
        close(net, amount);
        paid_in += net;
    }
    let group = group_of(&c, json!({"member_portfolio_ids": [saver, buyer]})).await;
    close(
        num(&figures(&group_performance(&c, &group).await)[0]),
        paid_in,
    );
}

/// Two saved portfolios of ten and ninety shares, both also valued on October 1, and a group of
/// the first one. Only the first one had a deposit.
async fn books_and_group(c: &Client) -> (String, String) {
    let (mine, snapshots) = book_with_history(c, "Mine").await;
    c.post(
        &snapshots,
        snapshot_of("2026-11-02", json!([deposit(100.0)])),
    )
    .await;
    let other = json!({"position_quantities": {"AAPL": 90.0, "MSFT": 90.0}});
    c.save("Other", other).await;
    let group = group_of(c, json!({"member_portfolio_ids": [mine]})).await;
    value_group(c, &group, "2026-10-01", &[&mine]).await;
    (mine, group)
}

/// The ID of a portfolio and of a group, each with the other ways to choose the same one.
fn choices(book: &str, group: &str) -> [(Value, Vec<Value>); 2] {
    [
        (
            json!({"portfolio_id": book}),
            vec![
                json!({"portfolio_name": " mine "}),
                json!({"portfolio_key": format!("saved:{book}")}),
                json!({"portfolio_id": format!(" {book} ")}),
            ],
        ),
        (
            json!({"group_id": group}),
            vec![
                json!({"portfolio_name": "household"}),
                json!({"portfolio_key": format!("group:{group}")}),
                json!({"dynamic_group_id": group}),
            ],
        ),
    ]
}

fn with(mut choice: Value, more: &Value) -> Value {
    choice
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    choice
}

async fn connector(c: &Client) -> String {
    let scopes = "portfolio:read portfolio:write market:read analytics:run optimize:run";
    mint_oauth_token_with_scope(&c.app, PASSCODE, scopes).await
}

#[tokio::test]
async fn returns_do_not_depend_on_how_the_portfolio_is_chosen() {
    let c = Client::new().await;
    let (mine, group) = books_and_group(&c).await;
    let token = connector(&c).await;
    for (by_id, others) in choices(&mine, &group) {
        let expected = figures(&c.post("/api/performance", by_id).await);
        close(num(&expected[0]), 100.0);
        assert!(expected[2].is_number(), "{expected}");
        for choice in others {
            let web = c.post("/api/performance", choice.clone()).await;
            assert_eq!(figures(&web), expected, "{choice}");
            let tool = "get_performance_analytics";
            let reply = mcp_call(&c.app, &token, tool, choice.clone()).await;
            assert_eq!(figures(&reply["structuredContent"]), expected, "{choice}");
        }
    }
    let make_default = json!({"is_default": true});
    let uri = format!("/api/portfolios/{mine}");
    c.send(Method::PATCH, &uri, make_default).await;
    let default = figures(&c.post("/api/performance", json!({})).await);
    assert_eq!(default, returns(&c, &mine).await);
}

#[tokio::test]
async fn a_filter_applies_to_the_portfolio_named_with_it() {
    let c = Client::new().await;
    let (mine, group) = books_and_group(&c).await;
    let token = connector(&c).await;
    let filter = json!({"tag_filter": {"op": "ticker_in", "values": ["AAPL"]}});
    for (by_id, others) in choices(&mine, &group) {
        let part = c.post("/api/valuation/mtm", with(by_id, &filter)).await["nav"].clone();
        for choice in others {
            let named = with(choice, &filter);
            let valued = c.post("/api/valuation/mtm", named.clone()).await;
            assert_eq!(valued["nav"], part, "{named}");
        }
    }

    let held = c
        .post("/api/valuation/mtm", json!({"portfolio_id": mine}))
        .await;
    let position = json!({"portfolio_name": "Mine",
        "position_ids": [held["positions"][0]["position_id"]]});
    let valued = c.post("/api/valuation/mtm", position).await;
    assert_eq!(valued["nav"], held["nav"]);

    // Amounts of every portfolio under the name of one are worse than no answer.
    let unknown = with(json!({"portfolio_name": "Mien"}), &filter);
    let (status, reply) = c
        .send(Method::POST, "/api/valuation/mtm", unknown.clone())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{reply}");
    let reply = mcp_call(&c.app, &token, "run_stress_pack", unknown).await;
    assert_eq!(reply["isError"], json!(true), "{reply}");
}

#[tokio::test]
async fn part_of_a_portfolio_is_not_compared_with_the_value_of_all_of_it() {
    let c = Client::new().await;
    let shares = json!({"AAPL": 10.0, "MSFT": 10.0});
    let book = c.save("Mine", json!({"position_quantities": shares})).await;
    let mut snapshot = snapshot_of("2026-10-01", json!([]));
    snapshot["position_quantities"] = shares;
    c.post(&format!("/api/portfolios/{book}/snapshots"), snapshot)
        .await;
    let group = group_of(&c, json!({"member_portfolio_ids": [book]})).await;
    value_group(&c, &group, "2026-10-01", &[&book]).await;
    let held = c
        .post("/api/valuation/mtm", json!({"portfolio_id": book}))
        .await;
    let first = held["positions"][0]["position_id"].clone();
    for part in [
        json!({"tag_filter": {"op": "ticker_in", "values": ["AAPL"]}}),
        json!({"position_ids": [first]}),
    ] {
        for (by_id, others) in choices(&book, &group) {
            for choice in others.into_iter().chain([by_id]) {
                let chosen = with(choice, &part);
                let of_part = c.post("/api/performance", chosen.clone()).await;
                assert_eq!(of_part["twr_total"], Value::Null, "{chosen}");
                assert_eq!(of_part["history_provenance"], "insufficient_history");
                let notes = of_part["prerequisites"].to_string();
                assert!(notes.contains("the whole portfolio"), "{chosen}: {notes}");
            }
        }
    }
}

/// The parts of a result that differ from run to run without meaning anything.
fn without_run_details(mut result: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                fields.retain(|k, _| {
                    let own = ["portfolio_key", "id", "job_id", "runtime_ms", "compute_ms"];
                    !own.contains(&k.as_str()) && !k.ends_with("_at") && !k.ends_with("timestamp")
                });
                fields.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut result);
    result
}

#[tokio::test]
async fn the_optimizer_and_the_forecast_know_a_portfolio_chosen_by_name() {
    let c = Client::new().await;
    let (mine, group) = books_and_group(&c).await;
    let token = connector(&c).await;
    let weights = json!({"name": "Weights", "holdings": {"AAPL": 0.5, "MSFT": 0.5},
        "default_nav": 50000.0});
    let weights = c.post("/api/portfolios", weights).await["id"].clone();
    let by_weights = (
        json!({"portfolio_id": weights}),
        vec![
            json!({"portfolio_name": "weights"}),
            json!({"portfolio_key": format!("saved:{}", weights.as_str().unwrap())}),
        ],
    );
    let goal = json!({"goal": "min_volatility", "max_weight": 1.0});
    let optimize = |choice: &Value| {
        let mut body = with(choice.clone(), &goal);
        body["share_rounding_mode"] = json!("integer");
        if let Some(id) = body.as_object_mut().unwrap().remove("portfolio_id") {
            body["saved_portfolio_id"] = id;
        }
        c.post("/api/portfolios/optimize", body)
    };
    let forecast = |choice: &Value| {
        let body = json!({"selector": choice, "num_paths": 2000});
        c.post("/api/predictive-stress/baseline", body)
    };
    for (by_id, others) in choices(&mine, &group).into_iter().chain([by_weights]) {
        let plan = without_run_details(optimize(&by_id).await);
        assert!(plan["executable_plan"].is_object(), "{plan}");
        let loss = without_run_details(forecast(&by_id).await);
        for choice in others {
            let named = without_run_details(optimize(&choice).await);
            assert_eq!(named, plan, "{choice}");
            assert_eq!(
                without_run_details(forecast(&choice).await),
                loss,
                "{choice}"
            );
        }
    }

    // On its own a name reaches the same calculation in the connector, share plan included.
    for (id, name) in [(json!(mine), "mine"), (weights, "Weights")] {
        let [by_id, by_name] = [json!({"portfolio_id": id}), json!({"portfolio_name": name})];
        let run =
            |choice: Value| mcp_call(&c.app, &token, "optimize_portfolio", with(choice, &goal));
        let plan = without_run_details(run(by_id).await["structuredContent"].clone());
        assert!(plan["executable_plan"].is_object(), "{plan}");
        let named = without_run_details(run(by_name).await["structuredContent"].clone());
        assert_eq!(named, plan, "{name}");
    }
}

#[tokio::test]
async fn a_saved_analysis_follows_the_portfolio_it_was_made_for() {
    let c = Client::new().await;
    let (mine, group) = books_and_group(&c).await;
    let refresh = |run: &Value| {
        let body = json!({"run_id": run["run_id"], "mode": "refresh"});
        c.post("/api/analysis/rerun", body)
    };
    for (_, others) in choices(&mine, &group) {
        for choice in others {
            let body = json!({"selector": choice, "scenario_key": "ai_capex_unwind"});
            let run = c.post("/api/analysis/runs", body).await;
            let before = num(&run["nav_reporting"]);

            // Runs saved before the ID was kept only carry the name.
            let id = run["run_id"].as_str().unwrap();
            let owner = run["owner_id"].as_str().unwrap();
            let mut old = c.store.get_analysis_run(owner, id).await.unwrap().unwrap();
            old.run_id = format!("{id}_old");
            old.selector = serde_json::from_value(choice.clone()).unwrap();
            c.store.save_analysis_run(&old).await.unwrap();

            let uri = format!("/api/portfolios/{mine}");
            let double = json!({"position_quantities": {"AAPL": 20.0}});
            c.send(Method::PATCH, &uri, double).await;
            let old = refresh(&json!({"run_id": old.run_id})).await;
            close(num(&old["run"]["nav_reporting"]), 2.0 * before);

            for (name, path) in [("Renamed", &uri), ("New", &format!("/api/groups/{group}"))] {
                c.send(Method::PATCH, path, json!({"name": name})).await;
            }
            let refreshed = refresh(&run).await;
            close(num(&refreshed["run"]["nav_reporting"]), 2.0 * before);
            assert_eq!(refreshed["run"]["warnings"], json!([]), "{choice}");

            let undo = json!({"name": "Mine", "position_quantities": {"AAPL": 10.0}});
            c.send(Method::PATCH, &uri, undo).await;
            let path = format!("/api/groups/{group}");
            c.send(Method::PATCH, &path, json!({"name": "Household"}))
                .await;
        }
    }
}

#[tokio::test]
async fn the_connector_finds_a_named_portfolio_or_says_that_it_cannot() {
    let c = Client::new().await;
    let (mine, _) = books_and_group(&c).await;
    let token = connector(&c).await;
    let call = |tool: &'static str, args: Value| {
        let (app, token) = (&c.app, &token);
        async move { mcp_call(app, token, tool, args).await }
    };
    let simulate = |book: Value| {
        let settings = json!({"num_paths": 1000, "seed": 1, "horizon_weeks": 4});
        call("run_monte_carlo", with(book, &settings))
    };
    // Part of a name is enough when only one portfolio has it.
    for (name, same) in [
        ("mine", json!({"portfolio_id": mine})),
        ("min", json!({"portfolio_id": mine})),
        ("us_tech_growth", json!({"portfolio_key": "us_tech_growth"})),
    ] {
        let named = simulate(json!({"portfolio_name": name})).await;
        assert_eq!(named["isError"], json!(false), "{named}");
        let expected = simulate(same).await;
        assert_eq!(
            named["structuredContent"]["distribution"],
            expected["structuredContent"]["distribution"],
            "{name}"
        );
    }
    for unknown in ["Mien", "Household"] {
        let reply = simulate(json!({"portfolio_name": unknown})).await;
        assert_eq!(reply["isError"], json!(true), "{unknown}: {reply}");
        let text = reply["content"][0]["text"].as_str().unwrap();
        assert!(text.contains(unknown), "{text}");
    }

    let saved = c.get(&format!("/api/portfolios/{mine}/snapshots")).await;
    let past = json!({"portfolio_name": "min", "snapshot_id": saved[0]["id"]});
    let profile = call("profile_portfolio", past).await;
    let key = &profile["structuredContent"]["portfolio_key"];
    assert_eq!(key, &json!(format!("saved:{mine}")), "{profile}");

    let ask = json!({"portfolio_name": "Mine", "prompt": "What if SPY drops 20%?"});
    let answer = call("ask_analysis", ask).await;
    assert_eq!(answer["isError"], json!(false), "{answer}");
    let label = &answer["structuredContent"]["scope_label"];
    assert_eq!(label, "Mine", "{answer}");
}

#[tokio::test]
async fn a_name_that_fits_two_portfolios_is_refused_with_their_ids() {
    let c = Client::new().await;
    let shares = json!({"position_quantities": {"AAPL": 10.0}});
    let mut ids = Vec::new();
    for _ in 0..2 {
        ids.push(c.save("Mine", shares.clone()).await);
    }
    let household = c.save("Household", shares).await;
    let group = group_of(&c, json!({"member_portfolio_ids": [household]})).await;
    let token = connector(&c).await;
    for (name, matches) in [("mine", ids.clone()), ("Household", vec![household, group])] {
        let choice = json!({"portfolio_name": name});
        let valued = c.send(Method::POST, "/api/valuation/mtm", choice.clone());
        let (status, reply) = valued.await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reply}");
        for id in matches {
            assert!(reply.to_string().contains(&id), "{reply}");
        }
    }
    let mine = json!({"portfolio_name": "Mine"});
    let reply = mcp_call(&c.app, &token, "run_stress_pack", mine.clone()).await;
    assert_eq!(reply["isError"], json!(true), "{reply}");

    // An archived namesake is out of the way.
    let uri = format!("/api/portfolios/saved/{}/archive", ids[0]);
    c.send(Method::POST, &uri, json!({})).await;
    let valued = c.post("/api/valuation/mtm", mine.clone()).await;
    assert_eq!(valued["member_portfolio_ids"], json!([ids[1]]), "{valued}");
    let reply = mcp_call(&c.app, &token, "run_stress_pack", mine).await;
    assert_eq!(reply["isError"], json!(false), "{reply}");
}

#[tokio::test]
async fn empty_choices_count_as_not_sent() {
    let c = Client::new().await;
    let (mine, _) = books_and_group(&c).await;
    let token = connector(&c).await;
    let blank = json!({"portfolio_name": "Mine", "portfolio_key": "", "portfolio_ids": []});
    let profile = mcp_call(&c.app, &token, "profile_portfolio", blank).await;
    let key = &profile["structuredContent"]["portfolio_key"];
    assert_eq!(key, &json!(format!("saved:{mine}")), "{profile}");

    // An empty name must not turn into the default portfolio.
    let uri = format!("/api/portfolios/{mine}");
    c.send(Method::PATCH, &uri, json!({"is_default": true}))
        .await;
    let ask = json!({"portfolio_name": " ", "prompt": "What if SPY drops 20%?"});
    let answer = mcp_call(&c.app, &token, "ask_analysis", ask).await;
    assert_eq!(answer["isError"], json!(true), "{answer}");
}

#[tokio::test]
async fn a_name_next_to_a_sample_does_not_open_a_saved_portfolio() {
    let c = Client::new().await;
    books_and_group(&c).await;
    let token = mint_oauth_token_with_scope(&c.app, PASSCODE, "analytics:run optimize:run").await;
    let sample = json!({"portfolio_key": "us_tech_growth"});
    for (tool, settings) in [
        ("profile_portfolio", json!({})),
        ("run_stress_pack", json!({})),
        (
            "run_monte_carlo",
            json!({"num_paths": 1000, "horizon_weeks": 4}),
        ),
        ("optimize_portfolio", json!({"include_frontier": false})),
    ] {
        let run = |choice: Value| async {
            let reply = mcp_call(&c.app, &token, tool, with(choice, &settings)).await;
            assert_eq!(reply["isError"], json!(false), "{tool}: {reply}");
            without_run_details(reply["structuredContent"].clone())
        };
        let labelled = run(with(sample.clone(), &json!({"portfolio_name": "Mine"}))).await;
        assert_eq!(labelled, run(sample.clone()).await, "{tool}");
    }
}

#[tokio::test]
async fn the_connector_asks_whether_a_snapshot_is_a_correction() {
    let c = Client::new().await;
    let (book, _) = book_with_history(&c, "Connector").await;
    let token =
        mint_oauth_token_with_scope(&c.app, PASSCODE, "portfolio:read portfolio:write").await;
    let save = |extra: Value| {
        let mut args = json!({"portfolio_id": book, "as_of_date": "2026-11-02",
            "cash_flows": [deposit(100.0)]});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (app, token) = (&c.app, &token);
        async move { mcp_call(app, token, "save_portfolio_snapshot", args).await }
    };
    let first = save(json!({})).await;
    assert_eq!(first["isError"], json!(false), "{first}");
    let unclear = save(json!({})).await;
    assert_eq!(unclear["isError"], json!(true), "{unclear}");
    let text = unclear["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("replaces_same_date"), "{text}");

    let fixed = save(json!({"replaces_same_date": true})).await;
    assert_eq!(fixed["isError"], json!(false), "{fixed}");
    close(num(&returns(&c, &book).await[0]), 100.0);
    let ids = [&first, &fixed].map(|saved| &saved["structuredContent"]["snapshot"]["id"]);
    for (tool, args) in [
        ("get_portfolio", json!({"portfolio_id": book})),
        ("fetch", json!({"id": format!("portfolio:{book}")})),
    ] {
        let listed = mcp_call(&c.app, &token, tool, args).await;
        let mut data = listed["structuredContent"].clone();
        if tool == "fetch" {
            data = serde_json::from_str(data["text"].as_str().unwrap()).unwrap();
        }
        // An assistant that adds up the listed deposits must see which one no longer counts.
        let marks = ids.map(|id| {
            let mut snapshots = data["snapshots"].as_array().unwrap().iter();
            snapshots.find(|s| &s["id"] == id).unwrap()["replaced"].clone()
        });
        assert_eq!(marks, [json!(true), Value::Null], "{listed}");
    }

    // Recording new holdings with a portfolio change says nothing about the day's deposit.
    let updated = mcp_call(
        &c.app,
        &token,
        "update_portfolio",
        json!({"portfolio_id": book, "position_quantities": {"AAPL": 12.0},
            "save_snapshot": true, "snapshot_date": "2026-11-02"}),
    )
    .await;
    assert_eq!(updated["isError"], json!(false), "{updated}");
    close(num(&returns(&c, &book).await[0]), 100.0);
}

/// Every kind of result that names its factor data, with the snapshot it names. The cases are
/// derived from `parent`.
async fn named_snapshots(c: &Client, book: &str, parent: &Value) -> Vec<(&'static str, Value)> {
    let rerun = |of: &Value, mode: &str, mut options: Value| {
        options["run_id"] = of["run_id"].clone();
        options["mode"] = json!(mode);
        async move { c.post("/api/analysis/rerun", options).await }
    };
    let grid = json!({"x_factor": "SPY", "y_factor": "USDJPY"});
    let edit = json!({"factor_overrides": {"XLK": -0.2}, "complete_unspecified": true});

    let edited = rerun(parent, "branch", edit).await["run"].clone();
    let heatmap = rerun(parent, "heatmap", grid.clone()).await["run"].clone();
    let completed_heatmap = rerun(&edited, "heatmap", grid).await["run"].clone();
    let trim = c
        .post(
            "/api/analysis/ask",
            json!({"run_id": parent["run_id"], "analysis_id": parent["analysis_id"],
                   "prompt": "Cut AAPL by 50% of current holding and park proceeds in USD cash as a hypothetical"}),
        )
        .await;
    let trimmed = c
        .get(&format!(
            "/api/analysis/runs/{}",
            trim["run_id"].as_str().unwrap()
        ))
        .await;
    let source = json!({"portfolio_source_run_id": trimmed["run_id"]});
    let matched = rerun(&edited, "complete_matrix_cell", source).await["run"].clone();
    let size = json!({"parent_run_ids": [parent["run_id"]], "size_label": "Smaller AAPL",
                      "proposed_weights": {"AAPL": 0.4, "MSFT": 0.4, "CASH-USD": 0.2}});
    let sized = rerun(parent, "test_size_across_markets", size).await["created_runs"][0].clone();
    let optimized = c
        .post(
            "/api/portfolios/optimize",
            json!({"saved_portfolio_id": book}),
        )
        .await;
    let scenarios = c
        .post(
            "/api/predictive-stress/scenario-sets/refresh",
            json!({"use_fallback_no_ai": true}),
        )
        .await;

    let mut named: Vec<(&'static str, Value)> = [
        ("case", parent),
        ("edited case", &edited),
        ("heatmap", &heatmap),
        ("completed heatmap", &completed_heatmap),
        ("trimmed case", &trimmed),
        ("matched case", &matched),
        ("size test", &sized),
        ("optimizer", &optimized),
    ]
    .into_iter()
    .map(|(name, result)| {
        let manifest = &result["run_manifest"];
        assert!(manifest.is_object(), "{name}: {result}");
        (name, manifest["curated_snapshot_as_of"].clone())
    })
    .collect();
    let market = &scenarios["scenario_set"]["market_snapshot_summary"];
    assert!(market.is_object(), "{scenarios}");
    named.push(("scenario set", market["curated_snapshot_as_of"].clone()));
    named
}

#[tokio::test]
async fn results_name_the_factor_data_they_were_calculated_from() {
    let returns = fetch_factor_returns(
        &SyntheticMarket,
        None,
        latest_market_date().succ_opt(),
        Some(156),
    )
    .await
    .unwrap();
    let snapshots = InMemoryCuratedFactorStore::new();
    let as_of = publish_factor_returns(&snapshots, returns).await;
    let warm_cache = Arc::new(WarmCache::with_curated_store(Arc::new(snapshots.clone())));
    let c = Client::with_warm_cache(Arc::new(SyntheticMarket), warm_cache.clone()).await;
    let shares = json!({"AAPL": 10.0, "MSFT": 5.0});
    let book = c.save("Book", json!({"position_quantities": shares})).await;

    // The snapshot is published, but its returns cannot be read: calculations run on live data.
    let path = snapshot_object_path(&as_of, ARTIFACT_FACTOR_RETURNS_WEEKLY);
    let healthy = snapshots.object_bytes(&path).unwrap();
    snapshots.put_raw_bytes(path.clone(), b"{".to_vec());
    let stress = |spy: f64| {
        let body = json!({"selector": {"portfolio_id": book}, "factor_shocks": {"SPY": spy}});
        c.post("/api/analysis/runs", body)
    };
    let on_live_data = stress(-0.1).await;
    let also_on_live_data = stress(-0.15).await;
    let named = named_snapshots(&c, &book, &on_live_data).await;
    let wrong: Vec<_> = named.iter().filter(|(_, of)| !of.is_null()).collect();
    assert!(wrong.is_empty(), "ran on live data: {wrong:?}");

    snapshots.put_raw_bytes(path, healthy);
    warm_cache.clear();
    let on_snapshot = stress(-0.05).await;
    let mut named = named_snapshots(&c, &book, &on_snapshot).await;
    // A new case names its own source, not the one of the case it was derived from.
    named.extend_from_slice(&named_snapshots(&c, &book, &also_on_live_data).await[1..]);
    let wrong: Vec<_> = named.iter().filter(|(_, of)| of != &as_of).collect();
    assert!(wrong.is_empty(), "ran on the snapshot: {wrong:?}");
}
