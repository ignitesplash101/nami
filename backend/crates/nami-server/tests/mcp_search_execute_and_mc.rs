//! End-to-end integration tests for:
//! 1. Token-efficient Search + Execute MCP Gateway (`compact` vs `full` mode, `/mcp/compact`,
//!    `/mcp/full`, `?mode=compact`, `nami_search`, `nami_execute` multi-step pipelines with
//!    `$step.path` binding, `return:false` intermediate suppression, `select`/`omit`/`summary`
//!    output projection, `dry_run`, recursion/forward-ref/paid-AI guards, and per-step OAuth scopes).
//! 2. General-purpose Institutional Monte Carlo Simulation Engine (`POST /api/portfolios/monte-carlo`
//!    and MCP `run_monte_carlo` / `nami_execute`), covering all 4 models (`student_t_factor`,
//!    `gaussian_factor`, `block_bootstrap`, `regime_switching`), CRN Before-vs-After comparison,
//!    rebalancing, recurring cashflows/depletion, conditional factor shocks, HTTP↔MCP parity,
//!    MCP Apps `LossDistribution` chart `_meta`, and visitor isolation.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use nami_core::config::McpToolMode;
use nami_core::monte_carlo::MONTE_CARLO_SAMPLER_VERSION;
use nami_server::build_router;
use nami_server::state::AppState;

use common::{
    build_analysis_test_state, mcp_rpc, mint_admin_cookie, mint_oauth_token_with_scope,
    CountingNoCallGemini, SyntheticMarket, TEST_HOST,
};

const PASSCODE: &str = "search-execute-mc-test-passcode";

/// Opt in to measure warm router time independently of network and market latency.
#[tokio::test]
#[ignore = "local timing probe"]
async fn gateway_warm_path_measurements() {
    for (label, method, params) in [
        ("init", "initialize", json!({})),
        ("list", "tools/list", json!({})),
        (
            "search",
            "tools/call",
            json!({"name":"nami_search","arguments":{"query":"mc tail risk"}}),
        ),
        (
            "execute",
            "tools/call",
            json!({"name":"nami_execute","arguments":{"tool":"list_portfolios","output":{"select":["saved_portfolios.length"]}}}),
        ),
    ] {
        let key = "benchmark-key";
        let (state, _) = make_test_state(McpToolMode::Compact, true, true, Some(key));
        let app = build_router(state);
        let result = mcp_rpc(&app, key, method, params.clone()).await;
        assert_ne!(result["isError"], true, "{result}");
        let mut times = Vec::new();
        for _ in 0..41 {
            let start = std::time::Instant::now();
            let response = mcp_rpc(&app, key, method, params.clone()).await;
            times.push(start.elapsed().as_micros());
            assert_ne!(response["isError"], true);
        }
        times.sort_unstable();
        eprintln!(
            "{label} {} bytes, median {} us, p95 {} us",
            result.to_string().len(),
            times[20],
            times[38]
        );
    }
}

#[tokio::test]
async fn gateway_discovery_is_bounded_ranked_and_scoped() {
    let (state, calls) = make_test_state(McpToolMode::Compact, true, true, None);
    let app = build_router(state);
    let owner = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let reader = mint_oauth_token_with_scope(&app, PASSCODE, "portfolio:read").await;
    for (query, expected) in [
        ("mc tail risk", "run_monte_carlo"),
        ("P&L", "get_mtm_valuation"),
        ("how is my performance", "get_performance_analytics"),
        ("時価評価額と損益", "get_mtm_valuation"),
        ("ポートフォリオを最適化", "optimize_portfolio"),
        ("list portfolios", "list_portfolios"),
    ] {
        let request = json!({"name":"nami_search","arguments":{"query":query,"limit":1}});
        let res = mcp_rpc(&app, &owner, "tools/call", request).await;
        let data = &res["structuredContent"];
        assert_eq!(data["operations"].as_array().unwrap().len(), 1);
        assert_eq!(data["operations"][0]["name"], expected, "{query}: {res}");
        assert!(data.get("workflows").is_none());
        assert!(data.to_string().len() < 600, "{res}");
    }
    let search = json!({"name":"nami_search","arguments":{"query":"run_monte_carlo","limit":1}});
    for (token, allowed) in [(&owner, true), (&reader, false), (&owner, true)] {
        let result = mcp_rpc(&app, token, "tools/call", search.clone()).await;
        assert_eq!(
            result["structuredContent"]["operations"][0]["authorized"],
            allowed
        );
    }
    let mut args = json!({"category":"portfolios","limit":2});
    let mut seen = std::collections::HashSet::new();
    loop {
        let result = mcp_rpc(
            &app,
            &owner,
            "tools/call",
            json!({"name":"nami_search","arguments":args}),
        )
        .await;
        let data = &result["structuredContent"];
        for op in data["operations"].as_array().unwrap() {
            assert!(seen.insert(op["name"].as_str().unwrap().to_string()));
        }
        let Some(next) = data["next_offset"].as_u64() else {
            assert_eq!(
                seen.len() as u64,
                data["categories"]["portfolios"].as_u64().unwrap()
            );
            break;
        };
        assert_eq!(next, seen.len() as u64);
        args["offset"] = json!(next);
    }
    let free = mcp_rpc(&app, &owner, "tools/call", json!({"name":"nami_search","arguments":{
        "names":["run_horizon_scenario","run_stress_scenario","list_portfolios"],"zero_cost_only":true
    }})).await;
    let ops = free["structuredContent"]["operations"].as_array().unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["name"], "list_portfolios");
    let workflows = mcp_rpc(
        &app,
        &owner,
        "tools/call",
        json!({"name":"nami_search","arguments":{
            "category":"workflows","query":"daily","limit":1
        }}),
    )
    .await;
    let cards = workflows["structuredContent"]["workflows"]
        .as_array()
        .unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["id"], "workflow:daily_risk_and_stress_brief");
    assert!(cards[0].get("nami_execute_example").is_none());
    let recipe = mcp_rpc(
        &app,
        &owner,
        "tools/call",
        json!({"name":"nami_search","arguments":{
            "query":cards[0]["id"],"limit":1
        }}),
    )
    .await;
    assert!(
        recipe["structuredContent"]["workflows"][0]["nami_execute_example"]["steps"].is_array()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn projected_results_do_not_repeat_hidden_data_in_text_or_widget() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    seed_saved_portfolio_via_mcp(&app, &token).await;
    let reply = mcp_rpc(&app, &token, "tools/call", json!({
        "name":"nami_execute","arguments":{"tool":"list_portfolios","output":{"select":["saved_portfolios.length"]}}
    })).await;
    assert_eq!(
        reply["structuredContent"],
        json!({"saved_portfolios.length":1})
    );
    assert!(!reply.to_string().contains("MCP Test Tech Book"));
    let result = mcp_rpc(&app, &token, "tools/call", json!({
        "name":"nami_execute","arguments":{"steps":[
            {"id":"book","tool":"list_portfolios","return":false},
            {"tool":"run_monte_carlo","arguments":{"portfolio_id":"$book.saved_portfolios[0].id","num_paths":500,"seed":33},"return":false},
            {"tool":"list_portfolios","select":["saved_portfolios.length"]}
        ],"output":{"max_bytes":512}}
    })).await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["returned_steps"], 1);
    assert!(result["structuredContent"].to_string().len() <= 512);
    assert!(result.get("_meta").is_none());
    assert!(!result.to_string().contains("MCP Test Tech Book"));
}

/// Hosts that render MCP Apps hand `structuredContent` to the widget and only `content` to the
/// model, so a bare "OK" leaves the assistant blind. The first text block must carry the data.
#[tokio::test]
async fn execute_text_carries_the_projected_data_for_text_only_hosts() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let saved_id = seed_saved_portfolio_via_mcp(&app, &token).await;
    let mc = json!({"portfolio_id":saved_id,"num_paths":300,"seed":5});
    for (label, arguments) in [
        ("default", json!({"tool":"list_portfolios"})),
        (
            "summary",
            json!({"tool":"run_monte_carlo","arguments":mc,"output":{"mode":"summary"}}),
        ),
        (
            "full",
            json!({"tool":"list_portfolios","output":{"mode":"full"}}),
        ),
        (
            "select",
            json!({"tool":"list_portfolios","output":{"select":["saved_portfolios.length"]}}),
        ),
        (
            "budget",
            json!({"tool":"list_portfolios","output":{"max_bytes":600}}),
        ),
        ("dry run", json!({"tool":"list_portfolios","dry_run":true})),
        (
            "pipeline",
            json!({"steps":[
                {"id":"books","tool":"list_portfolios"},
                {"id":"mc","tool":"run_monte_carlo","arguments":mc,"select":["distribution.es_99_pct"]}
            ]}),
        ),
        (
            "partial failure",
            json!({"on_error":"continue","steps":[
                {"id":"bad","tool":"get_portfolio","arguments":{"portfolio_id":"pf_missing"}},
                {"id":"books","tool":"list_portfolios"}
            ]}),
        ),
    ] {
        let reply = mcp_rpc(
            &app,
            &token,
            "tools/call",
            json!({"name":"nami_execute","arguments":arguments}),
        )
        .await;
        assert_eq!(reply["isError"], false, "{label}: {reply}");
        let text = reply["content"][0]["text"].as_str().unwrap();
        let seen: Value = serde_json::from_str(text)
            .unwrap_or_else(|e| panic!("{label}: text is not the result ({e}): {text}"));
        assert_eq!(seen, reply["structuredContent"], "{label}");
        assert_eq!(reply["content"].as_array().unwrap().len(), 1, "{label}");
    }
    let reply = mcp_rpc(
        &app,
        &token,
        "tools/call",
        json!({"name":"nami_execute","arguments":{
            "tool":"run_monte_carlo","arguments":mc,"output":{"mode":"summary","include_text":true}
        }}),
    )
    .await;
    assert!(serde_json::from_str::<Value>(reply["content"][0]["text"].as_str().unwrap()).is_ok());
    let prose = reply["content"][1]["text"].as_str().unwrap();
    assert!(prose.contains("Monte Carlo"), "{prose}");
}

#[tokio::test]
async fn analysis_tool_errors_are_sentences_not_debug_output() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    for (tool, arguments) in [
        ("ask_analysis", json!({"prompt":"stress my book"})),
        ("get_analysis", json!({"analysis_id":"an_missing"})),
        ("rerun_analysis", json!({"run_id":"run_missing"})),
    ] {
        let reply = mcp_rpc(
            &app,
            &token,
            "tools/call",
            json!({"name":"nami_execute","arguments":{"tool":tool,"arguments":arguments}}),
        )
        .await;
        assert_eq!(reply["isError"], true, "{tool}: {reply}");
        let text = reply["content"][0]["text"].as_str().unwrap();
        assert!(
            !text.contains("ApiError") && !text.contains("body:"),
            "{tool}: {text}"
        );
    }
}

async fn execute(app: &axum::Router, token: &str, tool: &str, arguments: Value) -> Value {
    mcp_rpc(
        app,
        token,
        "tools/call",
        json!({"name":"nami_execute","arguments":{"tool":tool,"arguments":arguments,
            "output":{"mode":"full"}}}),
    )
    .await
}

fn error_text(reply: &Value) -> &str {
    assert_eq!(reply["isError"], true, "{reply}");
    reply["content"][0]["text"].as_str().unwrap()
}

#[tokio::test]
async fn library_search_finds_positions_and_groups_that_fetch_can_open() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let made = execute(
        &app,
        &token,
        "create_portfolio",
        json!({"name":"Metals","positions":[{"ticker":"GLD","quantity":7.0}]}),
    )
    .await;
    let book = &made["structuredContent"]["portfolio"];
    let id = book["id"].as_str().unwrap();
    let position_id = book["positions"][0]["position_id"].as_str().unwrap();
    assert!(!position_id.is_empty());
    let tokyo = execute(
        &app,
        &token,
        "manage_positions",
        json!({"action":"add","portfolio_id":id,"position":{"ticker":"7203.T","quantity":100}}),
    )
    .await;
    let added = &tokyo["structuredContent"]["portfolio"]["positions"][1];
    assert_eq!(added["currency"], "JPY", "{tokyo}");
    assert_ne!(added["asset_class"], "us_equity");
    let grouped = execute(
        &app,
        &token,
        "manage_portfolio_groups",
        json!({"action":"create","group":{"name":"Family vault","member_portfolio_ids":[id]}}),
    )
    .await;
    assert_ne!(grouped["isError"], true, "{grouped}");

    for (query, prefix) in [("metals gld", "portfolio:"), ("family vault", "group:")] {
        let found = execute(&app, &token, "search", json!({"query":query})).await;
        let found = &found["structuredContent"];
        let hit = &found["results"][0];
        assert_eq!(found["total_matches"], 1, "{found}");
        assert!(hit["id"].as_str().unwrap().starts_with(prefix), "{hit}");
        assert!(found["warning"].is_null());
        let doc = execute(&app, &token, "fetch", json!({"id":hit["id"]})).await;
        assert_eq!(doc["structuredContent"]["id"], hit["id"], "{doc}");
    }
}

#[tokio::test]
async fn position_updates_keep_unsent_fields_and_reject_malformed_writes() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let made = execute(
        &app,
        &token,
        "create_portfolio",
        json!({"name":"Gold book","positions":[{"position_id":"g1","ticker":"GLD","quantity":7.0,
            "avg_acquisition_price":180.0,"account":"Main"}]}),
    )
    .await;
    let made = &made["structuredContent"];
    let key = made["portfolio_key"].as_str().unwrap();
    let id = made["portfolio"]["id"].as_str().unwrap();
    assert_eq!(made["portfolio"]["positions"][0]["ticker"], "GLD");

    for action in ["update", "bulk_update"] {
        let change = json!({"position_id":"g1","tags":[action]});
        let mut args = json!({"action":action,"portfolio_id":id});
        if action == "update" {
            args["position"] = change;
        } else {
            args["positions"] = json!([change]);
        }
        let reply = execute(&app, &token, "manage_positions", args).await;
        let position = &reply["structuredContent"]["portfolio"]["positions"][0];
        assert_eq!(position["ticker"], "GLD", "{action}: {reply}");
        assert_eq!(position["quantity"], 7.0);
        assert_eq!(position["avg_acquisition_price"], 180.0);
        assert_eq!(position["account"], "Main");
        assert_eq!(position["tags"], json!([action]));
    }

    for (tool, args, expected) in [
        (
            "create_portfolio",
            json!({"name":"Typo","positions":[{"position_id":"p1","ticker":"NVDA","quantity":10,"typo":1}]}),
            "Invalid 'positions'",
        ),
        (
            "update_portfolio",
            json!({"portfolio_id":id,"positions":[{"position_id":"g1","quantity":"10"}]}),
            "Invalid 'positions'",
        ),
        (
            "manage_positions",
            json!({"action":"update_quantity","portfolio_id":id,"position_id":"g1","quantity":"20"}),
            "'quantity' must be a number",
        ),
        (
            "manage_positions",
            json!({"action":"update_valuation","portfolio_id":id,"position_id":"g1"}),
            "needs a number",
        ),
        (
            "manage_positions",
            json!({"action":"add","portfolio_id":id,"position":{"quantity":3}}),
            "needs a 'ticker'",
        ),
        (
            "manage_positions",
            json!({"action":"update","portfolio_id":id,"position":{"position_id":"zz","quantity":3}}),
            "use action 'add'",
        ),
    ] {
        let reply = execute(&app, &token, tool, args).await;
        assert!(error_text(&reply).contains(expected), "{reply}");
    }
    let after = execute(&app, &token, "get_portfolio", json!({"portfolio_id":id})).await;
    assert_eq!(
        after["structuredContent"]["portfolio"]["positions"][0]["quantity"], 7.0,
        "{after}"
    );

    // The form create_portfolio returns works as a portfolio_id everywhere.
    for tool in ["get_mtm_valuation", "run_monte_carlo", "run_stress_pack"] {
        let mut args = json!({"portfolio_id":key});
        if tool == "run_monte_carlo" {
            args["num_paths"] = json!(200);
        }
        let reply = execute(&app, &token, tool, args).await;
        assert_ne!(reply["isError"], true, "{tool}: {reply}");
    }
}

#[tokio::test]
async fn named_portfolio_is_never_swapped_for_a_default_one() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let named = |reply: &Value| {
        reply["structuredContent"]["stress_pack"]["portfolio_name"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}"))
            .to_string()
    };
    for book in [
        json!({"portfolio_key":"us_tech_growth"}),
        json!({"portfolio_holdings":{"NVDA":1.0}}),
    ] {
        let plain = execute(&app, &token, "run_stress_pack", book.clone()).await;
        let mut args = book;
        args["include_proxies"] = json!(false);
        let flagged = execute(&app, &token, "run_stress_pack", args).await;
        assert_eq!(named(&plain), named(&flagged));
        assert_eq!(
            plain["structuredContent"]["stress_pack"]["summary"]["worst_pnl"],
            flagged["structuredContent"]["stress_pack"]["summary"]["worst_pnl"]
        );
    }
    for args in [
        json!({"portfolio":"us_tech_growth"}),
        json!({"selector":{"portfolio_key":"us_tech_growth"}}),
    ] {
        let reply = execute(&app, &token, "run_stress_pack", args.clone()).await;
        let text = error_text(&reply);
        assert!(
            text.contains("Unknown argument") && text.contains("portfolio_key"),
            "{text}"
        );
        let preview = mcp_rpc(
            &app,
            &token,
            "tools/call",
            json!({"name":"nami_execute","arguments":{"tool":"run_stress_pack","arguments":args,"dry_run":true}}),
        )
        .await;
        assert!(error_text(&preview).contains("Unknown argument"));
    }
}

#[tokio::test]
async fn saving_an_optimized_book_needs_portfolio_write() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "optimize:run").await;
    for (tool, args) in [
        (
            "optimize_portfolio",
            json!({"portfolio_key":"us_tech_growth","save_as_portfolio_name":"X"}),
        ),
        ("manage_optimizations", json!({"action":"save_target"})),
    ] {
        let reply = execute(&app, &token, tool, args).await;
        assert!(error_text(&reply).contains("portfolio:write"), "{reply}");
    }
}

#[tokio::test]
async fn analysis_answers_reach_the_model_and_bad_dates_fail() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let ask = json!({"prompt":"Run AI Capex Unwind","portfolio_holdings":{"NVDA":0.5,"MSFT":0.5}});
    let reply = execute(&app, &token, "ask_analysis", ask.clone()).await;
    let data = &reply["structuredContent"];
    assert!(
        !data["answer_markdown"].as_str().unwrap().is_empty(),
        "{data}"
    );
    let table = &data["chart_tables"][0];
    assert!(table["rows"].to_string().contains("NVDA"), "{table}");

    let run_id = data["run_id"].as_str().unwrap();
    let chart = execute(&app, &token, "visualize_analysis", json!({"run_id":run_id})).await;
    assert!(
        chart["structuredContent"]["chart_tables"][0]["rows"]
            .as_array()
            .is_some_and(|r| !r.is_empty()),
        "{chart}"
    );

    let mut dated = ask;
    dated["as_of_date"] = json!("2025/06/30");
    let reply = execute(&app, &token, "ask_analysis", dated).await;
    assert!(error_text(&reply).contains("YYYY-MM-DD"), "{reply}");
}

#[tokio::test]
async fn failed_pipeline_reports_the_steps_that_already_ran() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let reply = mcp_rpc(
        &app,
        &token,
        "tools/call",
        json!({"name":"nami_execute","arguments":{"steps":[
            {"id":"made","tool":"create_portfolio","arguments":{"name":"Kept book","holdings":{"SPY":1.0}}},
            {"id":"bad","tool":"get_portfolio","arguments":{"portfolio_id":"nope"}}
        ]}}),
    )
    .await;
    assert_eq!(reply["isError"], true);
    let data = &reply["structuredContent"];
    assert_eq!(data["failed_step"], "bad");
    assert_eq!(data["completed_steps"][0]["tool"], "create_portfolio");
    assert!(
        data["results"]["made"].to_string().contains("Kept book"),
        "{data}"
    );
    assert!(reply["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("nope"));
    let echoed: Value =
        serde_json::from_str(reply["content"][1]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&echoed, data);
}

#[tokio::test]
async fn cashtags_are_plain_text_outside_pipelines_and_escapable_inside() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    for arguments in [
        json!({"tool":"search","arguments":{"query":"$NVDA"}}),
        json!({"steps":[
            {"id":"a","tool":"search","arguments":{"query":"$$NVDA"}},
            {"id":"b","tool":"search","arguments":{"query":"tech"}}
        ]}),
    ] {
        let reply = mcp_rpc(
            &app,
            &token,
            "tools/call",
            json!({"name":"nami_execute","arguments":arguments}),
        )
        .await;
        assert_ne!(reply["isError"], true, "{reply}");
    }
}

#[tokio::test]
async fn unmatched_select_paths_are_reported_with_the_available_fields() {
    let (state, _) = make_test_state(McpToolMode::Compact, false, false, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    seed_saved_portfolio_via_mcp(&app, &token).await;
    let reply = mcp_rpc(
        &app,
        &token,
        "tools/call",
        json!({"name":"nami_execute","arguments":{
            "tool":"list_portfolios",
            "output":{"select":["saved_portfolios.length","portfolioz","saved_portfolios[0].nope"]}
        }}),
    )
    .await;
    let data = &reply["structuredContent"];
    assert_eq!(data["saved_portfolios.length"], 1);
    for (path, sibling) in [
        ("portfolioz", "saved_portfolios"),
        ("saved_portfolios[0].nope", "name"),
    ] {
        let fields = data["_unmatched_select"][path].as_array().unwrap();
        assert!(fields.contains(&json!(sibling)), "{path}: {data}");
    }
}

#[tokio::test]
async fn search_understands_plain_language_and_never_volunteers_deletion() {
    let (state, _) = make_test_state(McpToolMode::Compact, true, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let mut misses = Vec::new();
    for (query, expected) in [
        (
            "what happens to my portfolio if the yen strengthens",
            "run_stress_scenario",
        ),
        (
            "what would a recession do to my book",
            "run_stress_scenario",
        ),
        (
            "how would my portfolio have done in 2008",
            "replay_historical_events",
        ),
        ("covid crash", "replay_historical_events"),
        ("what if I sell half my NVDA", "simulate_what_if"),
        ("how much did I make today", "get_mtm_valuation"),
        ("what is my worst case", "run_stress_pack"),
        ("record a trade I made yesterday", "manage_transactions"),
        ("am I diversified", "get_risk_analytics"),
        ("which holdings are riskiest", "get_risk_analytics"),
        ("chance of losing 20% next year", "run_monte_carlo"),
        ("value at risk", "get_risk_analytics"),
        ("reduce my volatility", "optimize_portfolio"),
        ("show me a chart of my exposures", "visualize_analysis"),
        ("円高になったらどうなる", "run_stress_scenario"),
        ("分散できているか", "get_risk_analytics"),
        ("delete portfolio", "delete_portfolio"),
        ("remove an old portfolio", "delete_portfolio"),
    ] {
        let reply = mcp_rpc(
            &app,
            &token,
            "tools/call",
            json!({"name":"nami_search","arguments":{"query":query}}),
        )
        .await;
        let names: Vec<&str> = reply["structuredContent"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|op| op["name"].as_str().unwrap())
            .collect();
        if !names.contains(&expected) {
            misses.push(format!("{query:?} wants {expected}, got {names:?}"));
        }
        if expected != "delete_portfolio" && names.contains(&"delete_portfolio") {
            misses.push(format!("{query:?} volunteered delete_portfolio"));
        }
    }
    assert!(misses.is_empty(), "\n{}", misses.join("\n"));
}

/// The card is all a client sees before it calls, so it must not cut a sentence mid-word.
#[tokio::test]
async fn search_text_matches_the_structured_cards_and_summaries_end_cleanly() {
    let (state, _) = make_test_state(McpToolMode::Compact, true, true, None);
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let mut args = json!({"category":"all","limit":25});
    loop {
        let reply = mcp_rpc(
            &app,
            &token,
            "tools/call",
            json!({"name":"nami_search","arguments":args}),
        )
        .await;
        let data = &reply["structuredContent"];
        let text = reply["content"][0]["text"].as_str().unwrap();
        assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), data);
        for op in data["operations"].as_array().unwrap() {
            let summary = op["summary"].as_str().unwrap();
            assert!(summary.chars().count() <= 200, "{summary}");
            assert!(!summary.contains("..."), "{}: {summary}", op["name"]);
        }
        let Some(next) = data["next_offset"].as_u64() else {
            break;
        };
        args["offset"] = json!(next);
    }
}

#[tokio::test]
async fn workflow_shortcuts_require_explicit_id_and_enforce_each_scope() {
    let (state, calls) = make_test_state(McpToolMode::Compact, false, false, None);
    let app = build_router(state);
    let owner = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let reader = mint_oauth_token_with_scope(&app, PASSCODE, "portfolio:read").await;
    for (tool, steps) in [
        ("workflow:daily_risk_and_stress_brief", 3),
        ("workflow:portfolio_monte_carlo_checkup", 1),
    ] {
        let mut req = json!({"name":"nami_execute","arguments":{"tool":tool,"dry_run":true}});
        let missing = mcp_rpc(&app, &owner, "tools/call", req.clone()).await;
        assert_eq!(missing["isError"], true);
        req["arguments"]["arguments"] = json!({"portfolio_id":"pf_explicit"});
        for (token, expected) in [(&owner, true), (&reader, false)] {
            let reply = mcp_rpc(&app, token, "tools/call", req.clone()).await;
            let plan = &reply["structuredContent"];
            assert_eq!(plan["authorized"], expected, "{reply}");
            assert_eq!(plan["contains_paid_ai"], false);
            assert_eq!(plan["steps"].as_array().unwrap().len(), steps);
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn shortcut_results_use_live_fields_from_the_selected_book() {
    let (state, calls) = make_test_state(McpToolMode::Compact, false, false, None);
    let app = build_router(state);
    let owner = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let saved_id = seed_saved_portfolio_via_mcp(&app, &owner).await;
    for (tool, expected) in [
        ("workflow:daily_risk_and_stress_brief", 3),
        ("workflow:portfolio_monte_carlo_checkup", 1),
    ] {
        let req = json!({"name":"nami_execute","arguments":{
            "tool":tool, "arguments":{"portfolio_id":saved_id}
        }});
        let reply = mcp_rpc(&app, &owner, "tools/call", req).await;
        assert_eq!(reply["isError"], false, "{reply}");
        let data = &reply["structuredContent"];
        let results = &data["results"];
        assert_eq!(data["returned_steps"], expected);
        assert_eq!(data["has_errors"], false);
        assert!(!data.to_string().contains("_unmatched_select"), "{data}");
        if expected == 3 {
            assert!(results["mtm"]["nav"].is_number(), "{data}");
            assert!(results["risk"]["annualized_vol"].is_number(), "{data}");
            assert!(results["pack"]["stress_pack.summary"].is_object(), "{data}");
        } else {
            assert!(results["mc"]["distribution"].is_object(), "{data}");
            assert_eq!(results["mc"]["horizon_weeks"], 52);
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// Every advertised card must run as printed and select fields that exist.
#[tokio::test]
async fn every_workflow_card_runs_as_advertised() {
    let (mut state, calls) = make_test_state(McpToolMode::Compact, true, true, None);
    state.config.personal_wealth_enabled = true;
    let app = build_router(state);
    let owner = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let saved_id = seed_saved_portfolio_via_mcp(&app, &owner).await;
    let cards = mcp_rpc(
        &app,
        &owner,
        "tools/call",
        json!({"name":"nami_search","arguments":{"category":"workflows","detail":"full","limit":25}}),
    )
    .await;
    let cards = cards["structuredContent"]["workflows"].as_array().unwrap();
    assert!(cards.len() >= 7, "{cards:?}");
    let mut problems = Vec::new();
    for card in cards {
        let printed = card["nami_execute_example"].to_string();
        let arguments: Value = serde_json::from_str(
            &printed
                .replace("<portfolio_id>", &saved_id)
                .replace("10000", "300"),
        )
        .unwrap();
        let reply = mcp_rpc(
            &app,
            &owner,
            "tools/call",
            json!({"name":"nami_execute","arguments":arguments}),
        )
        .await;
        let text = reply["content"][0]["text"].as_str().unwrap();
        if reply["isError"] == true || text.contains("_unmatched_select") {
            let excerpt: String = text.chars().take(700).collect();
            problems.push(format!("{}: {excerpt}", card["id"]));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn warm_discovery_respects_feature_flags() {
    for (predictive, interactive, wealth) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
        (true, true, true),
        (false, false, false),
    ] {
        let key = "test-catalog-key";
        let (mut state, _) =
            make_test_state(McpToolMode::Compact, predictive, interactive, Some(key));
        state.config.personal_wealth_enabled = wealth;
        let app = build_router(state);
        let list = mcp_rpc(&app, key, "tools/list", json!({})).await;
        assert_eq!(list["tools"].as_array().unwrap().len(), 2);
        assert_eq!(list["tools"][1].get("_meta").is_some(), interactive);
        let result = mcp_rpc(&app, key, "tools/call", json!({"name":"nami_search","arguments":{
            "detail":"compact","names":["run_monte_carlo","predictive_stress_read","ask_analysis","get_net_worth"]
        }})).await;
        let cards = result["structuredContent"]["operations"]
            .as_array()
            .unwrap();
        for (name, present) in [
            ("run_monte_carlo", true),
            ("predictive_stress_read", predictive),
            ("ask_analysis", interactive),
            ("get_net_worth", wealth),
        ] {
            assert_eq!(
                cards.iter().any(|c| c["name"] == name),
                present,
                "{name}: {result}"
            );
        }
    }
}

/// Deterministic zero-network market data provider yielding realistic weekly & daily prices
/// for every factor and equity ticker with non-collinear variance.
fn make_test_state(
    mode: McpToolMode,
    predictive: bool,
    interactive: bool,
    api_key: Option<&str>,
) -> (AppState, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let gemini = Arc::new(CountingNoCallGemini {
        calls: Arc::clone(&calls),
    });
    let mut state = build_analysis_test_state(Arc::new(SyntheticMarket), gemini, PASSCODE);
    state.config.mcp_tool_mode = mode;
    state.config.predictive_stress_enabled = predictive;
    state.config.interactive_analysis_enabled = interactive;
    state.config.personal_wealth_enabled = false;
    state.config.mcp_api_key = api_key.map(str::to_string);
    // Synthetic discovery probes share a process-wide IP bucket. Keep their
    // requests independent of test ordering and of the timing sample count.
    state.llm_limiter = Arc::new(nami_server::ratelimit::InMemoryRateLimiter::with_disabled(
        state.llm_limiter.spec(),
        true,
    ));
    (state, calls)
}

async fn http_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    auth_header: Option<&str>,
    cookie: Option<&str>,
    extra_header: Option<(&str, &str)>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, TEST_HOST)
        .header(header::ORIGIN, format!("https://{TEST_HOST}"));
    if let Some(auth) = auth_header {
        b = b.header(header::AUTHORIZATION, auth);
    }
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if let Some((hk, hv)) = extra_header {
        b = b.header(hk, hv);
    }
    let req = if let Some(json_body) = body {
        b.header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json_body.to_string()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    (st, val)
}

async fn seed_saved_portfolio_via_mcp(app: &axum::Router, token: &str) -> String {
    let created = mcp_rpc(
        app,
        token,
        "tools/call",
        json!({
            "name": "create_portfolio",
            "arguments": {
                "name": "MCP Test Tech Book",
                "description": "Synthetic tech portfolio for Search+Execute & Monte Carlo QA",
                "holdings": { "NVDA": 0.40, "MSFT": 0.35, "VTI": 0.25 },
                "benchmark": "SPY",
                "default_nav": 250000.0,
                "is_default": true
            }
        }),
    )
    .await;
    assert_eq!(created["isError"], false, "seed failed: {created}");
    created["structuredContent"]["portfolio"]["id"]
        .as_str()
        .or_else(|| created["structuredContent"]["id"].as_str())
        .expect("saved portfolio id")
        .to_string()
}

#[tokio::test]
async fn compact_vs_full_mcp_modes_token_savings_and_oauth_discovery() {
    let (state, _) = make_test_state(
        McpToolMode::Compact,
        true,
        true,
        Some("test-compact-mcp-key"),
    );
    let app = build_router(state);
    let auth = "Bearer test-compact-mcp-key";

    // 1. Default /mcp in compact mode advertises ONLY 2 gateway tools & >90% schema byte reduction.
    let (st_init, init_compact) = http_json(
        &app,
        Method::POST,
        "/mcp",
        Some(auth),
        None,
        None,
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "qa", "version": "1" } }
        })),
    )
    .await;
    assert_eq!(st_init, StatusCode::OK);
    let meta = &init_compact["result"]["_meta"];
    assert_eq!(meta["mcp_tool_mode"], "compact");
    assert_eq!(meta["advertised_tool_count"], 2);
    assert_eq!(meta["catalog_operation_count"], 46);
    assert!(
        meta["schema_token_savings_pct"].as_f64().unwrap() >= 90.0,
        "Expected >= 90% token savings, got {meta}"
    );

    let (st_list, list_compact) = http_json(
        &app,
        Method::POST,
        "/mcp",
        Some(auth),
        None,
        None,
        Some(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })),
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    let compact_tools = list_compact["result"]["tools"].as_array().unwrap();
    assert_eq!(compact_tools.len(), 2);
    assert_eq!(compact_tools[0]["name"], "nami_search");
    assert_eq!(compact_tools[1]["name"], "nami_execute");

    // 2. Explicit /mcp/full, ?mode=full, and X-Nami-Mcp-Mode: full return all 48 tools.
    for (uri, hdr) in [
        ("/mcp/full", None),
        ("/mcp?mode=full", None),
        ("/mcp", Some(("x-nami-mcp-mode", "full"))),
    ] {
        let (st, body) = http_json(
            &app,
            Method::POST,
            uri,
            Some(auth),
            None,
            hdr,
            Some(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {} })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "failed for {uri}");
        assert_eq!(
            body["result"]["tools"].as_array().unwrap().len(),
            48,
            "full mode via {uri} must advertise 48 tools"
        );
    }

    // 3. Explicit /mcp/compact advertises 2 tools AND RFC 9728 metadata endpoints resolve cleanly.
    let (st_c, body_c) = http_json(
        &app,
        Method::POST,
        "/mcp/compact",
        Some(auth),
        None,
        None,
        Some(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {} })),
    )
    .await;
    assert_eq!(st_c, StatusCode::OK);
    assert_eq!(body_c["result"]["tools"].as_array().unwrap().len(), 2);

    for well_known in [
        "/.well-known/oauth-protected-resource/mcp/compact",
        "/.well-known/oauth-protected-resource/mcp/full",
    ] {
        let (st_wk, wk_json) =
            http_json(&app, Method::GET, well_known, None, None, None, None).await;
        assert_eq!(st_wk, StatusCode::OK);
        assert!(wk_json["authorization_servers"].is_array());
    }
}

#[tokio::test]
async fn gateway_search_pipeline_chaining_projection_and_security_guards() {
    let (state, gemini_calls) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);

    let full_token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let read_only_token = mint_oauth_token_with_scope(&app, PASSCODE, "portfolio:read").await;
    let saved_id = seed_saved_portfolio_via_mcp(&app, &full_token).await;

    // 1. nami_search synonym expansion finds run_monte_carlo, keeps compact schema omitted, hides disabled flags
    let srch = mcp_rpc(
        &app,
        &full_token,
        "tools/call",
        json!({
            "name": "nami_search",
            "arguments": { "query": "mc tail risk", "zero_cost_only": true }
        }),
    )
    .await;
    let srch_sc = &srch["structuredContent"];
    let ops = srch_sc["operations"].as_array().unwrap();
    assert!(!ops.is_empty());
    assert_eq!(ops[0]["name"], "run_monte_carlo");
    assert!(
        ops[0].get("inputSchema").is_none(),
        "compact search must NOT bloat output with full inputSchema"
    );
    assert!(
        !ops.iter()
            .any(|o| o["name"] == "run_predictive_stress_baseline"),
        "disabled predictive tool leaked into nami_search"
    );

    // 2. On-demand exact schema lookup for run_monte_carlo
    let schema_res = mcp_rpc(
        &app,
        &full_token,
        "tools/call",
        json!({
            "name": "nami_search",
            "arguments": { "names": ["run_monte_carlo"], "detail": "schema" }
        }),
    )
    .await;
    let sc_ops = schema_res["structuredContent"]["operations"]
        .as_array()
        .unwrap();
    assert_eq!(sc_ops.len(), 1);
    assert_eq!(sc_ops[0]["name"], "run_monte_carlo");
    assert!(sc_ops[0]["inputSchema"]["properties"]["model"].is_object());

    // 3. Workflows discovery returns multi-step recipes
    let wf_res = mcp_rpc(
        &app,
        &full_token,
        "tools/call",
        json!({
            "name": "nami_search",
            "arguments": { "category": "workflows" }
        }),
    )
    .await;
    assert!(
        wf_res["structuredContent"]["workflows"]
            .as_array()
            .unwrap()
            .len()
            >= 4
    );

    // 4. Multi-step pipeline in ONE round-trip:
    //    Step 1: list_portfolios (return: false -> 0 output tokens)
    //    Step 2: optimize_portfolio using $books.saved_portfolios[0].id
    //    Step 3: run_monte_carlo comparing saved portfolio vs $opt.target_weights on identical CRN paths!
    let pipe = mcp_rpc(
        &app,
        &full_token,
        "tools/call",
        json!({
            "name": "nami_execute",
            "arguments": {
                "steps": [
                    {
                        "id": "books",
                        "tool": "list_portfolios",
                        "arguments": { "include_samples": false },
                        "return": false
                    },
                    {
                        "id": "opt",
                        "tool": "optimize_portfolio",
                        "arguments": {
                            "portfolio_id": "$books.saved_portfolios[0].id",
                            "goal": "min_volatility",
                            "max_turnover": 0.40,
                            "include_frontier": false
                        },
                        "select": ["goal", "optimized.holdings"]
                    },
                    {
                        "id": "mc",
                        "tool": "run_monte_carlo",
                        "arguments": {
                            "portfolio_id": "$books.saved_portfolios[0].id",
                            "compare_portfolio_holdings": "$opt.optimized.holdings",
                            "compare_label": "Min-Vol Target",
                            "model": "student_t_factor",
                            "horizon_weeks": 26,
                            "num_paths": 500,
                            "seed": 77,
                            "target_returns": [-0.15, 0.0, 0.10]
                        },
                        "select": [
                            "portfolio_name",
                            "distribution.p50_return",
                            "distribution.es_99_pct",
                            "drawdowns.max_drawdown_p95",
                            "comparison.delta_es_99_pct",
                            "comparison.prob_compare_outperforms"
                        ]
                    }
                ],
                "output": { "mode": "compact" }
            }
        }),
    )
    .await;
    assert_eq!(pipe["isError"], false, "pipeline failed: {pipe}");
    let psc = &pipe["structuredContent"];
    assert_eq!(psc["pipeline_steps"], 3);
    assert_eq!(psc["returned_steps"], 2);
    assert!(
        psc["results"].get("books").is_none(),
        "return:false step must not consume output tokens"
    );
    assert_eq!(psc["results"]["mc"]["portfolio_name"], "MCP Test Tech Book");
    assert!(psc["results"]["mc"]["comparison.delta_es_99_pct"].is_number());
    assert!(psc["results"]["mc"]["comparison.prob_compare_outperforms"].is_number());
    let eff = &psc["_token_efficiency"];
    assert!(
        eff["reduction_pct"].as_f64().unwrap() > 50.0,
        "Expected >50% response byte reduction via suppression+select, got {eff}"
    );
    assert_eq!(
        pipe["_meta"]["chart_spec"]["chart_type"],
        "loss_distribution"
    );

    // 5. dry_run validates pipeline without executing
    let dry = mcp_rpc(
        &app,
        &read_only_token,
        "tools/call",
        json!({
            "name": "nami_execute",
            "arguments": {
                "dry_run": true,
                "steps": [
                    { "id": "b", "tool": "list_portfolios", "arguments": {} },
                    { "id": "m", "tool": "run_monte_carlo", "arguments": { "portfolio_id": "$b.saved_portfolios[0].id", "num_paths": 200 } }
                ]
            }
        }),
    )
    .await;
    assert_eq!(dry["isError"], false);
    assert_eq!(dry["structuredContent"]["dry_run"], true);
    assert_eq!(dry["structuredContent"]["authorized"], false);
    assert_eq!(dry["structuredContent"]["steps"][0]["authorized"], true);
    assert_eq!(dry["structuredContent"]["steps"][1]["authorized"], false);

    // 6. Security guards:
    // (a) Read-only OAuth token denied on run_monte_carlo inside nami_execute
    let scope_denied = mcp_rpc(
        &app,
        &read_only_token,
        "tools/call",
        json!({
            "name": "nami_execute",
            "arguments": {
                "tool": "run_monte_carlo",
                "arguments": { "portfolio_id": saved_id, "num_paths": 200 }
            }
        }),
    )
    .await;
    assert_eq!(scope_denied["isError"], true);
    assert!(scope_denied["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("analytics:run"));

    // (b) Recursive nami_execute rejected
    let rec_denied = mcp_rpc(
        &app,
        &full_token,
        "tools/call",
        json!({
            "name": "nami_execute",
            "arguments": { "tool": "nami_execute", "arguments": { "tool": "list_portfolios" } }
        }),
    )
    .await;
    assert_eq!(rec_denied["isError"], true);

    // (c) Paid AI operation inside multi-step pipeline blocked unless allow_paid_steps=true
    let paid_blocked = mcp_rpc(
        &app,
        &full_token,
        "tools/call",
        json!({
            "name": "nami_execute",
            "arguments": {
                "steps": [
                    { "id": "b", "tool": "list_portfolios", "arguments": {} },
                    { "id": "s", "tool": "run_stress_scenario", "arguments": { "portfolio_id": "$b.saved_portfolios[0].id", "scenario_text": "Sudden global tariff escalation and rate spike" } }
                ]
            }
        }),
    )
    .await;
    assert_eq!(paid_blocked["isError"], true);
    assert!(paid_blocked["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("allow_paid_steps=true"));

    // (d) Forward reference rejected
    let fwd_ref = mcp_rpc(
        &app,
        &full_token,
        "tools/call",
        json!({
            "name": "nami_execute",
            "arguments": {
                "steps": [
                    { "id": "first", "tool": "get_portfolio", "arguments": { "portfolio_id": "$second.saved_portfolios[0].id" } },
                    { "id": "second", "tool": "list_portfolios", "arguments": {} }
                ]
            }
        }),
    )
    .await;
    assert_eq!(fwd_ref["isError"], true);

    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn monte_carlo_http_and_mcp_parity_visitor_isolation_and_all_four_models() {
    let (state, gemini_calls) = make_test_state(McpToolMode::Compact, false, true, None);
    let app = build_router(state);

    let cookie = mint_admin_cookie(&app, PASSCODE).await;
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let saved_id = seed_saved_portfolio_via_mcp(&app, &token).await;

    // 1. Visitor isolation on POST /api/portfolios/monte-carlo
    let (st_custom_vis, _) = http_json(
        &app,
        Method::POST,
        "/api/portfolios/monte-carlo",
        None,
        None,
        None,
        Some(json!({
            "portfolio_holdings": { "NVDA": 0.5, "MSFT": 0.5 },
            "num_paths": 300
        })),
    )
    .await;
    assert_eq!(st_custom_vis, StatusCode::FORBIDDEN);

    let (st_saved_vis, _) = http_json(
        &app,
        Method::POST,
        "/api/portfolios/monte-carlo",
        None,
        None,
        None,
        Some(json!({
            "portfolio_id": saved_id,
            "num_paths": 300
        })),
    )
    .await;
    assert_eq!(st_saved_vis, StatusCode::FORBIDDEN);

    let (st_cap_vis, _) = http_json(
        &app,
        Method::POST,
        "/api/portfolios/monte-carlo",
        None,
        None,
        None,
        Some(json!({
            "portfolio_key": "us_tech_growth",
            "num_paths": 20000
        })),
    )
    .await;
    assert_eq!(st_cap_vis, StatusCode::UNPROCESSABLE_ENTITY);

    // Visitor CAN simulate curated sample book within cap
    let (st_sample_vis, vis_res) = http_json(
        &app,
        Method::POST,
        "/api/portfolios/monte-carlo",
        None,
        None,
        None,
        Some(json!({
            "portfolio_key": "us_tech_growth",
            "horizon_weeks": 26,
            "num_paths": 300,
            "seed": 19
        })),
    )
    .await;
    assert_eq!(
        st_sample_vis,
        StatusCode::OK,
        "visitor sample MC failed: {vis_res}"
    );

    // 2. Admin HTTP vs direct MCP `run_monte_carlo` exact reproducibility parity
    let payload = json!({
        "portfolio_id": saved_id,
        "model": "regime_switching",
        "horizon_days": 252,
        "num_paths": 400,
        "seed": 2026,
        "rebalance_frequency": "periodic",
        "rebalance_every_weeks": 13,
        "transaction_cost_bps": 10.0,
        "conditional_factor_shocks": { "SPY": -0.05 },
        "cashflow": { "periodic_amount": -2000.0, "every_weeks": 4, "annual_inflation_rate": 0.02 },
        "target_returns": [-0.20, 0.10],
        "target_wealth_levels": [275000.0]
    });

    let (st_http, http_res) = http_json(
        &app,
        Method::POST,
        "/api/portfolios/monte-carlo",
        None,
        Some(&cookie),
        None,
        Some(payload.clone()),
    )
    .await;
    assert_eq!(st_http, StatusCode::OK, "HTTP MC failed: {http_res}");
    assert_eq!(http_res["sampler_version"], MONTE_CARLO_SAMPLER_VERSION);
    assert_eq!(http_res["horizon_weeks"], 52);
    assert!(http_res["stress_regime_occupancy"].is_number());
    assert!(http_res["initial_conditional_shock_pnl"].is_number());
    assert_eq!(http_res["goal_probabilities"].as_array().unwrap().len(), 3);

    // Direct tools/call STILL works even in compact mode!
    let mcp_res = mcp_rpc(
        &app,
        &token,
        "tools/call",
        json!({
            "name": "run_monte_carlo",
            "arguments": payload
        }),
    )
    .await;
    assert_eq!(mcp_res["isError"], false, "MCP MC failed: {mcp_res}");
    let mcp_sc = &mcp_res["structuredContent"];
    assert_eq!(
        http_res["distribution"]["p50_return"],
        mcp_sc["distribution"]["p50_return"]
    );
    assert_eq!(
        http_res["distribution"]["es_99_pct"],
        mcp_sc["distribution"]["es_99_pct"]
    );
    assert_eq!(
        http_res["drawdowns"]["max_drawdown_p95"],
        mcp_sc["drawdowns"]["max_drawdown_p95"]
    );

    // 3. Block bootstrap model works cleanly via nami_execute in summary mode
    let boot = mcp_rpc(
        &app,
        &token,
        "tools/call",
        json!({
            "name": "nami_execute",
            "arguments": {
                "tool": "run_monte_carlo",
                "arguments": {
                    "portfolio_id": saved_id,
                    "model": "block_bootstrap",
                    "block_weeks": 4,
                    "horizon_weeks": 26,
                    "num_paths": 300,
                    "seed": 11
                },
                "output": { "mode": "summary", "include_text": true }
            }
        }),
    )
    .await;
    assert_eq!(boot["isError"], false, "bootstrap MC failed: {boot}");
    assert_eq!(boot["structuredContent"]["model"], "block_bootstrap");
    assert!(boot["structuredContent"].get("histogram").is_none());
    assert!(boot["structuredContent"].get("fan_chart").is_none());
    assert_eq!(gemini_calls.load(Ordering::SeqCst), 0);
}
