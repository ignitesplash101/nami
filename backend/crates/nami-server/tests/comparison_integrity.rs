//! Comparison, matched-cell, heatmap and follow-up behaviour over the real HTTP routes with a
//! synthetic market, an in-memory store and no paid calls. Every case here once returned a
//! plausible-looking wrong answer, so the assertions check numbers and names, not just status codes.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use common::{
    build_analysis_test_state, mcp_call, mint_admin_cookie, mint_oauth_token_with_scope,
    CountingNoCallGemini, SyntheticMarket,
};
use nami_core::analysis::{AnalysisRunRecord, AnalysisThreadRecord};
use nami_server::analysis_service::DEFAULT_ANALYSIS_OWNER;
use nami_server::state::AppState;
use serde_json::{json, Value};
use tower::ServiceExt;

const PASSCODE: &str = "comparison-integrity";

struct Harness {
    state: AppState,
    app: axum::Router,
    cookie: String,
    paid_calls: Arc<AtomicUsize>,
}

impl Harness {
    async fn new() -> Self {
        let paid_calls = Arc::new(AtomicUsize::new(0));
        let state = build_analysis_test_state(
            Arc::new(SyntheticMarket),
            Arc::new(CountingNoCallGemini {
                calls: paid_calls.clone(),
            }),
            PASSCODE,
        );
        let app = nami_server::build_router(state.clone());
        let cookie = mint_admin_cookie(&app, PASSCODE).await;
        Self {
            state,
            app,
            cookie,
            paid_calls,
        }
    }

    async fn call(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let resp = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(format!("/api/analysis/{path}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &self.cookie)
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 32 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let (status, v) = self.call(Method::POST, path, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{path} {body}\n{v}");
        v
    }

    async fn status(&self, path: &str, body: Value) -> StatusCode {
        self.call(Method::POST, path, body).await.0
    }

    async fn ask(&self, run: &Value, prompt: &str) -> Value {
        self.post(
            "ask",
            json!({"prompt": prompt, "analysis_id": run["analysis_id"], "run_id": run["run_id"]}),
        )
        .await
    }

    /// A stress case of `holdings` in USD 100,000, in a thread of its own.
    async fn case(&self, holdings: Value, shocks: Value) -> Value {
        self.case_in(&Value::Null, holdings, shocks, "Base", 100_000.0, "USD")
            .await
    }

    async fn case_in(
        &self,
        thread_of: &Value,
        holdings: Value,
        shocks: Value,
        label: &str,
        nav: f64,
        ccy: &str,
    ) -> Value {
        self.post(
            "runs",
            json!({
                "portfolio_holdings": holdings, "portfolio_name": "Book", "portfolio_nav": nav,
                "reporting_currency": ccy, "factor_shocks": shocks, "scenario_text": label,
                "branch_label": label, "analysis_id": thread_of["analysis_id"], "language": "en",
            }),
        )
        .await
    }

    async fn edit_shocks(&self, parent: &Value, overrides: Value) -> Value {
        self.post(
            "rerun",
            json!({"run_id": parent["run_id"], "mode": "branch", "factor_overrides": overrides}),
        )
        .await["run"]
            .clone()
    }

    async fn thread(&self, run: &Value) -> AnalysisThreadRecord {
        self.state
            .store
            .get_analysis_thread(DEFAULT_ANALYSIS_OWNER, id(&run["analysis_id"]))
            .await
            .unwrap()
            .unwrap()
    }

    async fn record(&self, run_id: &str) -> AnalysisRunRecord {
        self.state
            .store
            .get_analysis_run(DEFAULT_ANALYSIS_OWNER, run_id)
            .await
            .unwrap()
            .unwrap()
    }

    /// Store an altered copy of `run` as another case of the same thread.
    async fn altered_copy(
        &self,
        run: &Value,
        new_id: &str,
        alter: impl FnOnce(&mut AnalysisRunRecord),
    ) -> Value {
        let mut rec = self.record(id(&run["run_id"])).await;
        rec.run_id = new_id.to_string();
        rec.branch_label = new_id.to_string();
        alter(&mut rec);
        self.state.store.save_analysis_run(&rec).await.unwrap();
        let mut th = self.thread(run).await;
        th.run_ids.push(new_id.to_string());
        self.state
            .store
            .save_analysis_thread(&th, None)
            .await
            .unwrap();
        json!({"run_id": new_id, "analysis_id": rec.analysis_id})
    }
}

fn id(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

fn pnl(run: &Value) -> f64 {
    num(&run["payload"]["portfolio_pnl"]["total_pnl"])
}

fn md(resp: &Value) -> &str {
    resp["answer_markdown"]
        .as_str()
        .or(resp["summary_markdown"].as_str())
        .unwrap()
}

fn ids(runs: &[&Value]) -> Vec<Value> {
    runs.iter().map(|r| r["run_id"].clone()).collect()
}

/// "Save at least `usd` in the sell-offs."
fn floor(usd: f64) -> Value {
    json!({"rule_id": "floor", "label": "Save in sell-offs", "kind": "min_savings",
           "market_role": "selloff", "threshold_value": usd, "currency": "USD",
           "unit": "reporting_money", "comparator": ">=", "enabled": true})
}

const TRIM_HALF: &str =
    "Cut NVDA by 50% of current holding and park proceeds in USD cash as a hypothetical";
const TRIM_ONE_PCT: &str =
    "Cut NVDA by 1% of current holding and park proceeds in USD cash as a hypothetical";

#[tokio::test]
async fn refresh_saves_one_child_that_keeps_the_hypothetical_book() {
    let h = Harness::new().await;
    let base = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let trimmed = h.ask(&base, TRIM_HALF).await;
    let fresh = h
        .post(
            "rerun",
            json!({"run_id": trimmed["run_id"], "mode": "refresh"}),
        )
        .await["run"]
        .clone();
    assert_eq!(fresh["parent_run_id"], trimmed["run_id"]);
    assert_eq!(
        fresh["holdings_weights"],
        json!({"CASH-USD": 0.3, "NVDA": 0.3, "SHY": 0.4})
    );
    assert_eq!(
        h.thread(&base).await.active_run_id,
        id(&fresh["run_id"]),
        "the refreshed case becomes the active one"
    );

    let base_ref = json!({"run_id": base["run_id"], "analysis_id": base["analysis_id"]});
    let ja = h.ask(&base_ref, "最新の終値で価格を更新して").await;
    assert_eq!(
        h.record(id(&ja["run_id"])).await.parent_run_id.as_deref(),
        base["run_id"].as_str()
    );
}

#[tokio::test]
async fn heatmap_only_marks_a_cell_that_reproduces_the_parent() {
    let h = Harness::new().await;
    let base = h
        .case(json!({"NVDA": 0.6, "XLK": 0.4}), json!({"SPY": -0.10}))
        .await;
    let heatmap = |run_id: Value, x: &str, y: &str, xr: Value, yr: Value| {
        json!({"run_id": run_id, "mode": "heatmap", "x_factor": x, "y_factor": y,
               "x_range_pct": xr, "y_range_pct": yr})
    };
    let drop = json!([-20.0, 0.0, 5.0]);

    // XLK is unset in the parent, so it falls with SPY; the XLK 0% column holds it flat instead.
    let g = h
        .post(
            "rerun",
            heatmap(
                base["run_id"].clone(),
                "SPY",
                "XLK",
                drop.clone(),
                drop.clone(),
            ),
        )
        .await;
    let hm = &g["chart"]["heatmap"];
    assert_eq!(hm["parent_exact_on_grid"], json!(false));
    assert_eq!(hm["nearest_grid_cell"], Value::Null);
    assert_eq!(hm["parent_y_label"], json!("unset"));
    assert!(hm["cells"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["is_exact_parent"] == json!(false) && c["is_nearest_parent"] == json!(false)));

    // With completion on, both the parent and every cell must complete the unspecified factors.
    let completed = h
        .post(
            "rerun",
            json!({"run_id": base["run_id"], "mode": "branch", "complete_unspecified": true,
                   "factor_overrides": {"SPY": -0.10, "USDJPY": 0.95_f64.ln()}}),
        )
        .await["run"]
        .clone();
    assert!((pnl(&completed) - pnl(&base)).abs() > 1e-4);
    let g = h
        .post(
            "rerun",
            heatmap(
                completed["run_id"].clone(),
                "SPY",
                "USDJPY",
                drop.clone(),
                drop,
            ),
        )
        .await;
    let hm = &g["chart"]["heatmap"];
    assert_eq!(hm["parent_exact_on_grid"], json!(true));
    let marked = hm["cells"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["is_exact_parent"] == json!(true))
        .unwrap();
    assert!((num(&marked["pnl_pct"]) - pnl(&completed)).abs() < 1e-9);
}

#[tokio::test]
async fn heatmap_covers_the_requested_range_with_readable_labels() {
    let h = Harness::new().await;
    let base = h.case(json!({"NVDA": 1.0}), json!({"SPY": -0.10})).await;
    // (factor, range, first label, last label, a middle label, warns about a wider step)
    for (factor, range, first, last, middle, widened) in [
        (
            "SPY",
            json!([-30.0, 10.0, 5.0]),
            "-30%",
            "+10%",
            "-20%",
            true,
        ),
        ("SPY", json!([-5.0, 5.0, 2.5]), "-5%", "+5%", "-2.5%", false),
        ("TNX", Value::Null, "-50 bp", "+50 bp", "+25 bp", false),
    ] {
        let g = h
            .post(
                "rerun",
                json!({"run_id": base["run_id"], "mode": "heatmap", "x_factor": factor,
                       "x_range_pct": range, "y_factor": "USDJPY", "y_range_pct": [-10.0, 10.0, 10.0]}),
            )
            .await;
        let labels = g["chart"]["heatmap"]["x_steps_label"].as_array().unwrap();
        assert_eq!(labels.first().unwrap(), first, "{factor} {range}");
        assert_eq!(labels.last().unwrap(), last, "{factor} {range}");
        assert!(labels.contains(&json!(middle)), "{labels:?}");
        assert_eq!(
            g["chart"]["warnings"]
                .to_string()
                .contains("step was changed"),
            widened
        );
    }
    assert_eq!(
        h.status(
            "rerun",
            json!({"run_id": base["run_id"], "mode": "heatmap", "x_factor": "SPY", "y_factor": "SPY"})
        )
        .await,
        StatusCode::UNPROCESSABLE_ENTITY,
        "one factor cannot take two values at once"
    );
}

#[tokio::test]
async fn heatmap_cell_explanation_starts_with_the_largest_driver() {
    let h = Harness::new().await;
    let names = [
        "NVDA", "SHY", "AAPL", "MSFT", "GOOG", "AMZN", "GLD", "PLTR", "XLK", "QQQ", "SMH", "TLT",
    ];
    let weights: serde_json::Map<String, Value> = names
        .iter()
        .enumerate()
        .map(|(i, t)| (t.to_string(), json!(if i == 0 { 0.45 } else { 0.05 })))
        .collect();
    let base = h.case(json!(weights), json!({"SPY": -0.10})).await;
    let g = h
        .post(
            "rerun",
            json!({"run_id": base["run_id"], "mode": "heatmap", "x_factor": "SPY", "y_factor": "USDJPY"}),
        )
        .await;
    let worst = &g["chart"]["heatmap"]["worst_cell"];
    let resp = h
        .post(
            "ask",
            json!({"prompt": "Explain the worst cell", "analysis_id": base["analysis_id"],
                   "run_id": g["run"]["run_id"],
                   "selection_context": {"analysis_id": base["analysis_id"], "run_id": g["run"]["run_id"],
                       "chart_id": g["chart"]["chart_id"], "mark_type": "heatmap_cell",
                       "mark_id": format!("cell_{}_{}", worst[0], worst[1]),
                       "row_idx": worst[0], "col_idx": worst[1]}}),
        )
        .await;
    let text = md(&resp);
    let first = names
        .iter()
        .filter_map(|t| text.find(&format!("`{t}`")).map(|at| (at, *t)))
        .min()
        .unwrap_or_else(|| panic!("no holding named in:\n{text}"));
    assert_eq!(first.1, "NVDA", "{text}");
}

#[tokio::test]
async fn cases_derived_from_a_completed_case_stay_completed() {
    let h = Harness::new().await;
    let base = h
        .case(json!({"NVDA": 0.6, "XLK": 0.4}), json!({"SPY": -0.10}))
        .await;
    let completed = h
        .post(
            "rerun",
            json!({"run_id": base["run_id"], "mode": "branch", "complete_unspecified": true,
                   "factor_overrides": {"SPY": -0.10, "USDJPY": -0.05}}),
        )
        .await["run"]
        .clone();

    // Selling 1% of one position can move the result by at most 1% of what that position lost.
    let trimmed = h.ask(&completed, TRIM_ONE_PCT).await;
    let rec = h.record(id(&trimmed["run_id"])).await;
    let nvda = num(&completed["payload"]["portfolio_pnl"]["by_ticker_total"]["NVDA"]);
    let after = num(&rec.payload["portfolio_pnl"]["total_pnl"]);
    assert!(
        (after - (pnl(&completed) - 0.01 * nvda)).abs() < 1e-9,
        "{after} vs {} (NVDA {nvda})",
        pnl(&completed)
    );
    assert_eq!(rec.completion_enabled, Some(true));

    let sibling = h.edit_shocks(&completed, json!({"SPY": -0.20})).await;
    assert_eq!(sibling["completion_enabled"], json!(true));

    let matched = h
        .post(
            "rerun",
            json!({"run_id": sibling["run_id"], "mode": "complete_matrix_cell",
                   "portfolio_source_run_id": trimmed["run_id"]}),
        )
        .await["run"]
        .clone();
    for run_id in [&trimmed["run_id"], &matched["run_id"], &sibling["run_id"]] {
        let replay = h
            .post("rerun", json!({"run_id": run_id, "mode": "replay"}))
            .await;
        let check = &replay["replay_verification"];
        assert!(num(&check["abs_diff_pct"]) < 1e-9, "{check}");
    }
}

#[tokio::test]
async fn a_changed_book_does_not_show_the_old_books_risk() {
    let h = Harness::new().await;
    let base = h
        .case(
            json!({"NVDA": 0.5, "MSFT": 0.3, "SHY": 0.2}),
            json!({"SPY": -0.10}),
        )
        .await;
    assert!(base["payload"]["risk_analytics"].is_object());
    let trimmed = h.ask(&base, TRIM_HALF).await;
    let other = h.edit_shocks(&base, json!({"SPY": -0.20})).await;
    let matched = h
        .post(
            "rerun",
            json!({"run_id": other["run_id"], "mode": "complete_matrix_cell",
                   "portfolio_source_run_id": trimmed["run_id"]}),
        )
        .await["run"]
        .clone();
    for run_id in [&trimmed["run_id"], &matched["run_id"]] {
        let spec = h
            .post(
                "visualize",
                json!({"run_id": run_id, "chart_type": "risk_vs_capital_scatter"}),
            )
            .await;
        let stale = spec["scatter_points"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["ticker"] == "NVDA" && (num(&p["capital_weight"]) - 0.25).abs() > 1e-6);
        assert!(!stale, "{}", spec["scatter_points"]);
    }
}

#[tokio::test]
async fn a_matched_case_converts_nav_between_currencies() {
    let h = Harness::new().await;
    let shocks = json!({"SPY": -0.10});
    let usd = h.case(json!({"NVDA": 0.6, "SHY": 0.4}), shocks).await;
    let harder = h.edit_shocks(&usd, json!({"SPY": -0.20})).await;
    let yen = h
        .case_in(
            &usd,
            json!({"MSFT": 0.6, "SHY": 0.4}),
            json!({"SPY": -0.10}),
            "Yen book",
            15_000_000.0,
            "JPY",
        )
        .await;
    // Same weights and shocks, but another amount of money: not the case that was asked for.
    let other_size = h
        .case_in(
            &usd,
            json!({"MSFT": 0.6, "SHY": 0.4}),
            json!({"SPY": -0.20}),
            "Small book",
            5_000.0,
            "USD",
        )
        .await;
    let child = h
        .post(
            "rerun",
            json!({"run_id": harder["run_id"], "mode": "complete_matrix_cell",
                   "portfolio_source_run_id": yen["run_id"]}),
        )
        .await["run"]
        .clone();
    assert_ne!(child["run_id"], other_size["run_id"]);
    let expected = match id(&child["reporting_currency"]) {
        "JPY" => 15_000_000.0,
        "USD" => 15_000_000.0 / num(&yen["fx_rates_to_reporting"]["USD"]),
        other => panic!("unexpected currency {other}"),
    };
    assert!((num(&child["nav_reporting"]) / expected - 1.0).abs() < 1e-9);
    assert!(num(&child["nav_reporting"]) != 15_000_000.0 || child["reporting_currency"] == "JPY");
}

#[tokio::test]
async fn a_factor_question_is_not_answered_with_the_holding_of_that_name() {
    let h = Harness::new().await;
    let base = h
        .case(json!({"NVDA": 0.6, "SPY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let harder = h.edit_shocks(&base, json!({"SPY": -0.20})).await;
    let pair = json!({"run_ids": ids(&[&base, &harder])});
    let cmp = h.post("compare", pair).await;
    let row = |table: &str, key: &str| {
        cmp[table]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| {
                r["id"].as_str().is_some_and(|i| i.ends_with(key))
                    || r["label"].to_string().contains(key)
            })
            .unwrap_or_else(|| panic!("{key} in {}", cmp[table]))
            .clone()
    };
    let holding = num(&row("holdings_breakdown", "SPY")["delta_reporting"]);
    let factor = num(&row("factors_direct_breakdown", "SPY")["delta_reporting"]);
    assert!((holding - factor).abs() > 1.0);

    let resp = h
        .ask(
            &harder,
            "How much of the change vs original was due to the SPY factor?",
        )
        .await;
    let money = |v: f64| {
        let digits = format!("{:.2}", v.abs());
        let (whole, cents) = digits.split_once('.').unwrap();
        let split = whole.len().saturating_sub(3);
        match split {
            0 => format!("{whole}.{cents}"),
            _ => format!("{},{}.{cents}", &whole[..split], &whole[split..]),
        }
    };
    let head = md(&resp).lines().take(4).collect::<Vec<_>>().join("\n");
    assert!(head.contains(&money(factor)), "{head}");
    assert!(!head.contains(&money(holding)), "{head}");

    let shapley = num(&row("factors_shapley_breakdown", "SPY")["delta_reporting"]);
    assert!((shapley - factor).abs() > 1.0);
    // An older case without Shapley values has no Shapley change to report, not a change of zero.
    let older = h
        .altered_copy(&harder, "anrun_no_shapley", |r| {
            r.payload["portfolio_pnl"]["by_factor_conditional_shapley"] = Value::Null;
        })
        .await;
    for (target, expected) in [
        (&harder, money(shapley)),
        (&older, "not recorded for both cases".to_string()),
    ] {
        let resp = h
            .post(
                "ask",
                json!({"prompt": "Explain this bar", "analysis_id": base["analysis_id"],
                       "run_id": target["run_id"],
                       "selection_context": {"baseline_run_id": base["run_id"],
                                             "target_run_id": target["run_id"],
                                             "mark_id": "shapley:SPY"}}),
            )
            .await;
        assert!(md(&resp).contains(&expected), "{}", md(&resp));
    }
}

#[tokio::test]
async fn the_named_baseline_is_used_or_refused_never_replaced() {
    let h = Harness::new().await;
    let a = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let b = h.edit_shocks(&a, json!({"SPY": -0.15})).await;
    let c = h.edit_shocks(&a, json!({"SPY": -0.25})).await;
    let (a_id, b_id, c_id) = (&a["run_id"], &b["run_id"], &c["run_id"]);

    let pair = h
        .post(
            "compare",
            json!({"run_ids": [a_id, b_id], "baseline_run_id": b_id}),
        )
        .await;
    assert_eq!(
        (&pair["baseline_run_id"], &pair["target_run_id"]),
        (b_id, a_id)
    );
    assert!((num(&pair["headline_delta_pct"]) - (pnl(&a) - pnl(&b))).abs() < 1e-9);

    let saved = h
        .post(
            "compare",
            json!({"run_ids": [a_id, b_id, c_id], "baseline_run_id": a_id, "target_run_id": c_id}),
        )
        .await;
    let reopen = json!({"comparison_id": saved["comparison_id"]});
    let with = |key: &str, run: &Value| {
        let mut body = reopen.clone();
        body[key] = run.clone();
        body
    };
    let flipped = h.post("compare", with("baseline_run_id", c_id)).await;
    assert_eq!(
        (&flipped["baseline_run_id"], &flipped["target_run_id"]),
        (c_id, a_id),
        "never a case against itself"
    );

    let outsider = h.edit_shocks(&a, json!({"SPY": -0.30})).await;
    assert_eq!(
        h.status("compare", with("baseline_run_id", &outsider["run_id"]))
            .await,
        StatusCode::CONFLICT
    );
    let gone = json!("anrun_missing");
    assert_eq!(
        h.status("compare", with("target_run_id", &gone)).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.status(
            "compare",
            json!({"run_ids": [a_id, b_id], "baseline_run_id": gone})
        )
        .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.status(
            "ask",
            json!({"prompt": "Why did the loss change?", "analysis_id": a["analysis_id"], "run_id": c_id,
                   "selection_context": {"baseline_run_id": gone, "target_run_id": c_id}})
        )
        .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.status(
            "visualize",
            json!({"run_id": c_id, "chart_type": "scenario_comparison", "baseline_run_id": gone})
        )
        .await,
        StatusCode::NOT_FOUND
    );
    let chart = h
        .post(
            "visualize",
            json!({"run_id": c_id, "chart_type": "scenario_comparison", "compare_run_ids": [b_id, gone]}),
        )
        .await;
    assert!(chart["warnings"].to_string().contains("anrun_missing"));

    // The saved baseline is deleted: the remaining cases still open, and the loss is reported each time.
    let (st, _) = h
        .call(Method::DELETE, &format!("runs/{}", id(a_id)), Value::Null)
        .await;
    assert_eq!(st, StatusCode::OK);
    for _ in 0..2 {
        let left = h.post("compare", reopen.clone()).await;
        assert_eq!(left["stale_or_missing_run_ids"], json!([a_id]));
        assert!(left["warnings"].to_string().contains(id(a_id)));
        assert_eq!(left["ordered_run_ids"], json!([b_id, c_id]));
    }
}

#[tokio::test]
async fn the_matrix_is_read_from_the_named_baseline() {
    let h = Harness::new().await;
    let (rich, lean) = (
        json!({"NVDA": 0.6, "SHY": 0.4}),
        json!({"NVDA": 0.3, "SHY": 0.7}),
    );
    let mut runs: Vec<Value> = Vec::new();
    for (book, spy, label) in [
        (&rich, -0.10, "Rich"),
        (&lean, -0.10, "Lean"),
        (&rich, -0.20, "Rich"),
        (&lean, -0.20, "Lean"),
    ] {
        let thread_of = runs.first().cloned().unwrap_or(Value::Null);
        let shocks = json!({"SPY": spy});
        runs.push(
            h.case_in(&thread_of, book.clone(), shocks, label, 100_000.0, "USD")
                .await,
        );
    }
    for (base, target) in [(1, 0), (0, 1)] {
        let cmp = h
            .post(
                "compare",
                json!({"run_ids": ids(&runs.iter().collect::<Vec<_>>()), "comparison_mode": "matrix",
                       "baseline_run_id": runs[base]["run_id"], "target_run_id": runs[target]["run_id"]}),
            )
            .await;
        let effect = &cmp["matrix"]["portfolio_effects_by_col"][0];
        assert_eq!(effect["from_run_id"], runs[base]["run_id"], "{effect}");
        let expected = pnl(&runs[target]) - pnl(&runs[base]);
        assert!((num(&effect["delta_pct"]) - expected).abs() < 1e-9);
        assert!((num(&cmp["headline_delta_pct"]) - expected).abs() < 1e-9);
    }
}

#[tokio::test]
async fn long_threads_say_which_cases_were_compared() {
    let h = Harness::new().await;
    let first = h.case(json!({"NVDA": 1.0}), json!({"SPY": -0.05})).await;
    let mut all = vec![first.clone()];
    for i in 1..8 {
        all.push(
            h.edit_shocks(&first, json!({"SPY": -0.05 - 0.02 * i as f64}))
                .await,
        );
    }
    let resp = h.ask(&first, "Compare all cases").await;
    let kept: Vec<&Value> = std::iter::once(&all[0]).chain(&all[3..]).collect();
    assert_eq!(resp["comparison"]["ordered_run_ids"], json!(ids(&kept)));
    for left_out in &all[1..3] {
        assert!(md(&resp).contains(id(&left_out["run_id"])), "{}", md(&resp));
    }
    let every: Vec<&Value> = all.iter().take(7).collect();
    assert_eq!(
        h.status("compare", json!({"run_ids": ids(&every)})).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let edited = h
        .ask(&all[7], "Compare the original with my edited case")
        .await;
    assert_eq!(
        edited["comparison"]["ordered_run_ids"],
        json!(ids(&[&all[0], &all[7]])),
        "the edited case is the latest edit"
    );
    let lettered = h.ask(&all[7], "Compare A with C").await;
    assert_eq!(
        lettered["comparison"]["ordered_run_ids"],
        json!(ids(&[&all[0], &all[2]])),
        "without a reviewed case, C is the third case"
    );
}

#[tokio::test]
async fn a_missing_result_is_never_shown_as_zero() {
    let h = Harness::new().await;
    let base = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let blank = h
        .altered_copy(&base, "anrun_no_result", |r| {
            r.payload["portfolio_pnl"] = Value::Null;
        })
        .await;
    for (prompt, expected) in [
        ("Show in JPY", "not recorded"),
        ("円建てで表示して", "記録なし"),
        ("Explain NVDA", "no recorded scenario P&L"),
    ] {
        let resp = h.ask(&blank, prompt).await;
        assert!(md(&resp).contains(expected), "{prompt}\n{}", md(&resp));
        assert!(!md(&resp).contains("0.00%"), "{prompt}\n{}", md(&resp));
    }
    for lang in ["en", "ja"] {
        let cmp = h
            .post(
                "compare",
                json!({"run_ids": ids(&[&base, &blank]), "language": lang, "persist": false}),
            )
            .await;
        assert_eq!(cmp["headline_delta_pct"], Value::Null);
        assert_eq!(cmp["facts"], json!([]));
        assert_eq!(cmp["holdings_breakdown"]["rows"], json!([]));
        let text = md(&cmp);
        assert!(!text.contains("0.00"), "{text}");
    }
}

#[tokio::test]
async fn an_unsaved_limit_change_leaves_the_saved_version_alone() {
    let h = Harness::new().await;
    let a = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let b = h.edit_shocks(&a, json!({"SPY": -0.20})).await;
    let c = h.ask(&a, TRIM_HALF).await;
    let saved = h
        .post(
            "compare",
            json!({"run_ids": ids(&[&a, &b, &c]), "comparison_mode": "matrix"}),
        )
        .await;
    let mutate = |amount: f64, version: u64, persist: bool| {
        json!({"comparison_id": saved["comparison_id"], "persist": persist,
               "threshold_mutation": {"op": "replace_all", "expected_settings_version": version,
                   "rules": [floor(amount)]}})
    };
    let version_of = |v: &Value| v["persisted_view"]["settings_version"].as_u64();
    let first = h.post("compare", mutate(100.0, 1, true)).await;
    assert_eq!(version_of(&first), Some(2));
    let preview = h.post("compare", mutate(200.0, 2, false)).await;
    assert_eq!(preview["threshold_evaluation"]["is_preview"], json!(true));
    let stored = |t: &AnalysisThreadRecord| {
        let c = t
            .comparisons
            .iter()
            .find(|c| c.comparison_id == id(&saved["comparison_id"]))
            .unwrap();
        (c.settings_version, c.threshold_rules[0].threshold_value)
    };
    assert_eq!(stored(&h.thread(&a).await), (2, 100.0));
    let second = h.post("compare", mutate(300.0, 2, true)).await;
    assert_eq!(version_of(&second), Some(3));

    // A verdict verified under one set of limits is not repeated for another.
    let mut th = h.thread(&a).await;
    let view = th
        .comparisons
        .iter_mut()
        .find(|c| c.comparison_id == id(&saved["comparison_id"]))
        .unwrap();
    view.verification_report =
        Some(serde_json::from_value(json!({"verification_status": "verified_pass"})).unwrap());
    h.state.store.save_analysis_thread(&th, None).await.unwrap();
    let same = h
        .post(
            "compare",
            json!({"comparison_id": saved["comparison_id"], "persist": false}),
        )
        .await;
    assert_eq!(
        same["verification_report"]["verification_status"],
        "verified_pass"
    );
    let changed = h.post("compare", mutate(400.0, 3, false)).await;
    assert_eq!(changed["verification_report"], Value::Null);
}

#[tokio::test]
async fn running_the_missing_case_saves_the_larger_comparison() {
    let h = Harness::new().await;
    let a = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let b = h.edit_shocks(&a, json!({"SPY": -0.20})).await;
    let c = h.ask(&a, TRIM_HALF).await;
    let three = h
        .post(
            "compare",
            json!({"run_ids": ids(&[&a, &b, &c]), "comparison_mode": "matrix",
                   "threshold_rules": [floor(100.0)]}),
        )
        .await;
    assert_eq!(three["matrix"]["missing_cells_count"], 1);
    let done = h
        .post(
            "ask",
            json!({"prompt": "Run the missing case", "analysis_id": a["analysis_id"], "run_id": a["run_id"],
                   "comparison_id": three["comparison_id"],
                   "selection_context": {"comparison_id": three["comparison_id"]}}),
        )
        .await;
    let shown = &done["comparison"];
    assert_eq!(shown["matrix"]["missing_cells_count"], 0);
    let reopened = h
        .post("compare", json!({"comparison_id": shown["comparison_id"]}))
        .await;
    assert_eq!(reopened["ordered_run_ids"], shown["ordered_run_ids"]);
    assert_eq!(reopened["ordered_run_ids"].as_array().unwrap().len(), 4);
    assert_eq!(reopened["matrix"]["missing_cells_count"], 0);
    let limits = |v: &Value| {
        let pv = &v["persisted_view"];
        (
            pv["threshold_rules"].clone(),
            pv["settings_version"].clone(),
        )
    };
    assert_eq!(limits(&reopened), limits(&three));
}

#[tokio::test]
async fn the_selector_date_reaches_the_risk_model() {
    let h = Harness::new().await;
    let book = json!({"portfolio_holdings": {"NVDA": 0.6, "SHY": 0.4}, "portfolio_name": "Book"});
    let body = |selector: Value, as_of: Value| {
        json!({"selector": selector, "as_of_date": as_of, "portfolio_nav": 100000.0,
               "reporting_currency": "USD", "factor_shocks": {"SPY": -0.10}, "branch_label": "June"})
    };
    let mut dated_book = book.clone();
    dated_book["as_of_date"] = json!("2026-06-30");
    let by_selector = h.post("runs", body(dated_book, Value::Null)).await;
    let by_field = h.post("runs", body(book, json!("2026-06-30"))).await;
    for key in ["effective_factor_date", "effective_pricing_date"] {
        assert_eq!(by_selector[key], by_field[key], "{key}");
        assert!(id(&by_selector[key]).starts_with("2026-06"), "{key}");
    }
    assert!((pnl(&by_selector) - pnl(&by_field)).abs() < 1e-12);
    let replay = h
        .post(
            "rerun",
            json!({"run_id": by_selector["run_id"], "mode": "replay"}),
        )
        .await;
    assert_eq!(
        replay["replay_verification"]["input_hash_matched"],
        json!(true)
    );
}

#[tokio::test]
async fn deleting_the_active_case_keeps_the_thread_usable() {
    let h = Harness::new().await;
    let a = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let b = h.edit_shocks(&a, json!({"SPY": -0.20})).await;
    assert_eq!(h.thread(&a).await.active_run_id, id(&b["run_id"]));
    let (st, _) = h
        .call(
            Method::DELETE,
            &format!("runs/{}", id(&b["run_id"])),
            Value::Null,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let th = h.thread(&a).await;
    assert_eq!(th.active_run_id, id(&a["run_id"]));
    assert_eq!(th.run_ids, vec![id(&a["run_id"]).to_string()]);
    h.post(
        "ask",
        json!({"prompt": "Explain NVDA", "analysis_id": a["analysis_id"]}),
    )
    .await;
}

#[tokio::test]
async fn rankings_run_in_the_direction_that_was_asked() {
    let h = Harness::new().await;
    let a = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let b = h.edit_shocks(&a, json!({"SPY": -0.15})).await;
    let c = h.edit_shocks(&a, json!({"SPY": -0.25})).await;
    let cmp = h
        .post("compare", json!({"run_ids": ids(&[&a, &b, &c])}))
        .await;
    for (prompt, heading) in [
        ("Which case has the largest loss?", "**Largest loss"),
        ("損失が最も大きいケースはどれ？", "**損失が最も大きいケース"),
        ("最も損失が大きいのはどれ？", "**損失が最も大きいケース"),
        ("Which case has the smallest loss?", "**Smallest loss"),
    ] {
        let resp = h
            .post(
                "ask",
                json!({"prompt": prompt, "analysis_id": a["analysis_id"], "run_id": c["run_id"],
                       "selection_context": {"comparison_id": cmp["comparison_id"]}}),
            )
            .await;
        assert!(md(&resp).starts_with(heading), "{prompt}\n{}", md(&resp));
        let first = md(&resp).lines().next().unwrap();
        let worst = first.find("SPY -25.0%").is_some();
        assert_eq!(worst, !heading.contains("Smallest"), "{first}");
    }
}

#[tokio::test]
async fn an_unasked_for_ticker_never_leads_the_answer() {
    let h = Harness::new().await;
    for (prompt, lead, formula) in [
        ("What if SPY drops 20%?", "total portfolio P&L is", ""),
        (
            "SPYが20%下落したら？",
            "のポートフォリオ全体の損益は",
            "構成比 60.00% × 銘柄想定リターン",
        ),
        (
            "How much would I lose if SPY drops 20%?",
            "total portfolio P&L is",
            "",
        ),
    ] {
        let resp = h
            .post(
                "ask",
                json!({"prompt": prompt, "portfolio_name": "Book", "portfolio_nav": 100000.0,
                       "portfolio_holdings": {"NVDA": 0.6, "SHY": 0.4}, "reporting_currency": "USD"}),
            )
            .await;
        let rec = h.record(id(&resp["run_id"])).await;
        assert_eq!(rec.factor_shocks.get("SPY"), Some(&-0.20), "{prompt}");
        let total = num(&rec.payload["portfolio_pnl"]["total_pnl"]);
        let first = md(&resp).lines().next().unwrap();
        assert!(first.contains(lead), "{first}");
        assert!(
            first.contains(&format!("{:+.2}%", total * 100.0)),
            "{first}"
        );
        assert!(md(&resp).contains(formula), "{}", md(&resp));
        assert!(
            resp["cost_quote"].is_null(),
            "{prompt} is not about review cost"
        );
        if prompt.is_ascii() {
            let ticker = h.ask(&resp, "How much did TSLA lose?").await;
            assert!(md(&ticker).contains("Not held in this case"));
            assert!(!md(&ticker).contains("0.00%"), "{}", md(&ticker));
        }
    }
    assert_eq!(h.paid_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_headline_says_what_happened_to_the_money() {
    let h = Harness::new().await;
    let book = json!({"NVDA": 0.6, "SHY": 0.4});
    let gain = h.case(book.clone(), json!({"SPY": 0.10})).await;
    let loss = h.edit_shocks(&gain, json!({"SPY": -0.06})).await;
    let larger_book = h
        .case_in(
            &gain,
            book,
            json!({"SPY": -0.05}),
            "Larger",
            200_000.0,
            "USD",
        )
        .await;
    for (a, b, lang, expected) in [
        (&gain, &loss, "en", "**A gain of $"),
        (&gain, &loss, "ja", "の損失に転じました"),
        (&loss, &gain, "en", "**A loss of $"),
        (&loss, &gain, "ja", "の利益に転じました"),
        // A smaller percentage loss on twice the NAV is still a larger loss of money.
        (&loss, &larger_book, "en", "better as a share of NAV"),
        (&loss, &larger_book, "ja", "NAV比では"),
    ] {
        let cmp = h
            .post(
                "compare",
                json!({"run_ids": ids(&[a, b]), "language": lang, "persist": false}),
            )
            .await;
        let first = md(&cmp).lines().next().unwrap();
        assert!(first.contains(expected), "{first}");
        for wrong in ["deepened", "narrowed", "拡大しました", "縮小しました"] {
            assert!(!first.contains(wrong), "{first}");
        }
    }
}

#[tokio::test]
async fn an_offsetting_holding_is_described_by_the_direction_of_the_whole() {
    let h = Harness::new().await;
    let a = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let b = h.edit_shocks(&a, json!({"SPY": -0.20})).await;
    for (prompt, right, wrong) in [
        (
            "How much of the change vs original was due to SHY?",
            "cushioned part of the decline",
            "driver of the improvement",
        ),
        (
            "元のケースと比べて、なぜSHYは変化した？",
            "全体が悪化する一方で、`SHY` は改善",
            "`SHY` は悪化",
        ),
    ] {
        let resp = h.ask(&b, prompt).await;
        assert!(md(&resp).contains(right), "{}", md(&resp));
        assert!(!md(&resp).contains(wrong), "{}", md(&resp));
    }
}

#[tokio::test]
async fn a_change_by_account_follows_each_accounts_share_of_the_holding() {
    let h = Harness::new().await;
    let base = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let harder = h.edit_shocks(&base, json!({"SPY": -0.20})).await;
    let positions = json!([
        {"ticker": "NVDA", "account": "Acct-A", "reporting_market_value": 40000.0, "weight_nav": 0.4},
        {"ticker": "NVDA", "account": "Acct-B", "reporting_market_value": 20000.0, "weight_nav": 0.2},
        {"ticker": "SHY", "account": "Acct-B", "reporting_market_value": 40000.0, "weight_nav": 0.4},
    ]);
    let with_accounts = |r: &mut AnalysisRunRecord| {
        r.payload["valuation_positions"] = positions.clone();
    };
    let a = h
        .altered_copy(&base, "anrun_accounts_a", with_accounts)
        .await;
    let b = h
        .altered_copy(&harder, "anrun_accounts_b", with_accounts)
        .await;
    let change = |ticker: &str| {
        let of = |r: &Value| num(&r["payload"]["portfolio_pnl"]["by_ticker_total"][ticker]);
        (of(&harder) - of(&base)) * 100.0
    };
    let resp = h
        .post(
            "ask",
            json!({"prompt": "Why did the loss change vs the original, by account?",
                   "analysis_id": a["analysis_id"], "run_id": b["run_id"],
                   "selection_context": {"baseline_run_id": a["run_id"], "target_run_id": b["run_id"]}}),
        )
        .await;
    for (account, expected) in [
        ("Acct-A", change("NVDA") * 2.0 / 3.0),
        ("Acct-B", change("NVDA") / 3.0 + change("SHY")),
    ] {
        let line = md(&resp)
            .lines()
            .find(|l| l.contains(&format!("`{account}`")))
            .unwrap_or_else(|| panic!("{account} in {}", md(&resp)));
        assert!(line.contains(&format!("({expected:+.4} pp)")), "{line}");
    }
}

#[tokio::test]
async fn limit_explanations_name_the_quantity_the_limit_is_about() {
    let h = Harness::new().await;
    let a = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let b = h.edit_shocks(&a, json!({"SPY": 0.20})).await;
    let trim = h.ask(&a, TRIM_HALF).await;
    let trim_b = h
        .post(
            "rerun",
            json!({"run_id": b["run_id"], "mode": "complete_matrix_cell",
                   "portfolio_source_run_id": trim["run_id"]}),
        )
        .await["run"]
        .clone();
    for kind in ["max_regret", "min_absolute_pnl"] {
        let mut rule = floor(300.0);
        rule["rule_id"] = json!(kind);
        rule["kind"] = json!(kind);
        rule["market_role"] = json!("all");
        rule.as_object_mut().unwrap().remove("comparator");
        for lang in ["en", "ja"] {
            let cmp = h
                .post(
                    "compare",
                    json!({"run_ids": ids(&[&a, &b, &trim, &trim_b]), "comparison_mode": "matrix",
                           "language": lang, "persist": false, "threshold_rules": [rule]}),
                )
                .await;
            let verdict = &cmp["threshold_evaluation"];
            assert_eq!(verdict["overall_status"], "fail", "{verdict}");
            let headline = id(&verdict["headline"]);
            for savings_wording in ["protected", "保護", "抑え"] {
                assert!(!headline.contains(savings_wording), "{kind} {headline}");
            }
        }
    }
}

#[tokio::test]
async fn ranked_text_and_its_chart_show_the_same_holdings() {
    let h = Harness::new().await;
    let run = h
        .case(
            json!({"NVDA": 0.6, "SHY": 0.6, "AAPL": 0.1, "SPY": -0.3}),
            json!({"SPY": -0.10}),
        )
        .await;
    let resp = h
        .ask(
            &run,
            "元のケースで損失への寄与が最も大きい銘柄は？上位2銘柄とその他に分けて、米ドルで教えて。",
        )
        .await;
    let bars = resp["chart"]["waterfall_bars"].as_array().unwrap();
    let drawn: Vec<&str> = bars.iter().map(|b| id(&b["id"])).collect();
    assert_eq!(drawn, ["NVDA", "AAPL", "__other__", "__total__"]);
    let mut at = 0;
    for name in ["**NVDA**", "**AAPL**", "**その他"] {
        let found = md(&resp).find(name).unwrap_or_else(|| panic!("{name}"));
        assert!(found > at, "{}", md(&resp));
        at = found;
    }
}

#[tokio::test]
async fn differences_between_cases_are_named_in_the_readers_language() {
    let h = Harness::new().await;
    let base = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let old = h
        .altered_copy(&base, "anrun_old_date", |r| {
            r.effective_pricing_date = Some("2026-06-30".to_string());
        })
        .await;
    // An explicit 0% holds XLK flat, while an unset XLK falls with SPY.
    let pinned = h.edit_shocks(&base, json!({"XLK": 0.0})).await;
    for (lang, dates, unset) in [
        ("en", "Pricing date differs", "not set (moves with SPY)"),
        ("ja", "価格基準日が異なります", "未設定（SPYに連動）"),
    ] {
        let compare = |other: &Value| json!({"run_ids": ids(&[&base, other]), "language": lang, "persist": false});
        let cmp = h.post("compare", compare(&old)).await;
        let noted = cmp["comparability"]["differences"].to_string();
        assert!(noted.contains(dates), "{noted}");
        assert!(!noted.contains("Some("), "{noted}");
        let cmp = h.post("compare", compare(&pinned)).await;
        assert_eq!(cmp["driver_differences"][0]["before_display"], unset);
    }
    let matrix = h
        .post(
            "compare",
            json!({"run_ids": ids(&[&base, &pinned, &h.ask(&base, TRIM_HALF).await]),
                   "comparison_mode": "matrix", "persist": false}),
        )
        .await;
    assert_eq!(matrix["matrix"]["cols"].as_array().unwrap().len(), 2);

    let weights = h
        .post(
            "visualize",
            json!({"run_id": base["run_id"], "chart_type": "allocation_liquidity"}),
        )
        .await;
    assert_eq!(weights["table_rows"][0][3], "60.00%");
}

#[tokio::test]
async fn the_mcp_tools_follow_the_same_rules() {
    let h = Harness::new().await;
    let a = h
        .case(json!({"NVDA": 0.6, "SHY": 0.4}), json!({"SPY": -0.10}))
        .await;
    let b = h.edit_shocks(&a, json!({"SPY": -0.20})).await;
    let token = mint_oauth_token_with_scope(&h.app, PASSCODE, "portfolio:read analytics:run").await;
    let call = |tool: &'static str, args: Value| mcp_call(&h.app, &token, tool, args);
    let failed = |v: &Value| v["isError"] == json!(true);

    let refreshed = call(
        "rerun_analysis",
        json!({"run_id": a["run_id"], "mode": "refresh"}),
    )
    .await;
    assert!(!failed(&refreshed), "{refreshed}");
    let out = &refreshed["structuredContent"];
    assert_eq!(out["parent_run_id"], a["run_id"]);
    assert!(out["warnings"].is_array());

    let grid = call(
        "rerun_analysis",
        json!({"run_id": a["run_id"], "mode": "heatmap", "x_factor": "TNX", "y_factor": "SPY"}),
    )
    .await;
    assert!(!failed(&grid), "{grid}");
    assert!(grid["content"].to_string().contains(" bp"), "{grid}");

    let mut seven = ids(&[&a, &b]);
    seven.extend((0..5).map(|i| json!(format!("anrun_extra_{i}"))));
    for (tool, args) in [
        ("compare_analyses", json!({"run_ids": seven})),
        (
            "compare_analyses",
            json!({"run_ids": ids(&[&a, &b]), "baseline_run_id": "anrun_missing"}),
        ),
        (
            "visualize_analysis",
            json!({"run_id": b["run_id"], "chart_type": "scenario_comparison",
                   "baseline_run_id": "anrun_missing"}),
        ),
    ] {
        let resp = call(tool, args.clone()).await;
        assert!(failed(&resp), "{tool} {args}\n{resp}");
    }
}
