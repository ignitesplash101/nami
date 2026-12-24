//! Money amounts must be stated on the value they were computed for, in the right currency,
//! and an accepted edit must change what the engines read.

mod common;

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use common::{
    build_analysis_test_state, mint_admin_cookie, CountingNoCallGemini, SyntheticMarket, TEST_HOST,
};
use nami_server::build_router;
use serde_json::{json, Value};
use tower::ServiceExt;

const PASSCODE: &str = "money-accuracy-passcode";

struct Client {
    app: axum::Router,
    cookie: String,
}

impl Client {
    async fn new() -> Self {
        let gemini = Arc::new(CountingNoCallGemini {
            calls: Arc::new(AtomicUsize::new(0)),
        });
        let mut state = build_analysis_test_state(Arc::new(SyntheticMarket), gemini, PASSCODE);
        state.llm_limiter = Arc::new(nami_server::ratelimit::InMemoryRateLimiter::with_disabled(
            state.llm_limiter.spec(),
            true,
        ));
        let app = build_router(state);
        let cookie = mint_admin_cookie(&app, PASSCODE).await;
        Self { app, cookie }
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
