use super::*;
use crate::gcp_auth::StaticTokenProvider;
use crate::test_http::{MockResponse, MockServer};
use chrono::NaiveDate;
use nami_core::schemas::{
    AnalogEventResponse, AnalogSelection, Citation, FactorShock, NarrativeMode, PortfolioPnL,
    ScenarioReproducibility, ScenarioResult, SupportedLanguage,
};
use std::sync::atomic::{AtomicUsize, Ordering};

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

fn sample_scenario_record(
    name: &str,
    created_at: DateTime<Utc>,
    tags: Vec<&str>,
) -> SavedScenarioRecord {
    let mut holdings = IndexMap::new();
    holdings.insert("AAPL".to_string(), 0.6);
    holdings.insert("MSFT".to_string(), 0.4);

    let mut by_factor = IndexMap::new();
    by_factor.insert("SPY".to_string(), -0.05);
    let mut by_ticker_factor = IndexMap::new();
    by_ticker_factor.insert("AAPL".to_string(), -0.03);
    by_ticker_factor.insert("MSFT".to_string(), -0.02);
    let mut by_ticker_peri = IndexMap::new();
    by_ticker_peri.insert("AAPL".to_string(), 0.0);
    by_ticker_peri.insert("MSFT".to_string(), 0.0);

    let mut analogs_snap = IndexMap::new();
    analogs_snap.insert(
        "evt".to_string(),
        AnalogEventResponse {
            event_id: "evt".to_string(),
            name: "Test Event".to_string(),
            start_date: "2020-02-19".to_string(),
            end_date: "2020-03-23".to_string(),
            tags: vec!["pandemic".to_string()],
            description: "desc".to_string(),
        },
    );

    let result = ScenarioResult {
        scenario_text: "Oil shock".to_string(),
        market_date: d(2026, 5, 29),
        portfolio_key: "us_tech_growth".to_string(),
        portfolio_name: "US Tech Growth".to_string(),
        portfolio_holdings: holdings.clone(),
        analogs_selected: vec![AnalogSelection {
            event_id: "evt".to_string(),
            why_relevant: "r".to_string(),
        }],
        factor_shocks: vec![FactorShock {
            factor: "SPY".to_string(),
            shock: -0.05,
            reasoning: "z".to_string(),
        }],
        periphery_shocks: Vec::new(),
        narrative: "Narrative".to_string(),
        citations: vec![Citation {
            url: "https://example.com".to_string(),
            title: Some("Example".to_string()),
            snippet: None,
            grounding_metadata: None,
        }],
        factor_envelope: IndexMap::new(),
        portfolio_pnl: PortfolioPnL {
            total_pnl: -0.05,
            by_factor_naive: by_factor,
            by_factor_conditional_shapley: None,
            by_factor_conditional_shapley_explicit: None,
            by_factor_conditional_shapley_grouped: None,
            by_ticker_factor: by_ticker_factor.clone(),
            by_ticker_periphery: by_ticker_peri,
            by_ticker_total: by_ticker_factor,
        },
        narrative_shapley: None,
        adjustment_history: Vec::new(),
        risk_diagnostics: Vec::new(),
        regression_quality: None,
        analog_event_returns: None,
        analog_replay: None,
        pnl_uncertainty: None,
        severity_ladder: None,
        shock_completion: None,
        requested_as_of_date: Some(d(2026, 5, 29)),
        narrative_mode: NarrativeMode::AnalogOnly,
        selected_event_ids: vec!["evt".to_string()],
        portfolio_nav: Some(100_000.0),
        reporting_currency: Some("USD".to_string()),
        position_quantities: None,
        position_values: None,
        mark_prices: None,
        price_date_by_ticker: None,
        fx_rates: None,
        fx_date_by_currency: None,
        benchmark_ticker: None,
        benchmark_pnl: None,
        active_return: None,
        language: SupportedLanguage::En,
    };

    let repro = ScenarioReproducibility {
        model_id: "gemini-4-hydrogen".to_string(),
        prompt_version: "v13".to_string(),
        factor_universe_version: "3d07434f1346".to_string(),
        events_version: "b5690fd2e9ab".to_string(),
        requested_as_of_date: d(2026, 5, 29),
        effective_as_of_date: d(2026, 5, 29),
        narrative_mode: NarrativeMode::AnalogOnly,
        beta_lookback_weeks: 156,
        ridge_alpha: 0.1,
        regression_spec: None,
        selected_event_ids: vec!["evt".to_string()],
        portfolio_holdings: holdings.clone(),
        portfolio_key: "us_tech_growth".to_string(),
        market_data_source: "yfinance".to_string(),
        nami_engine_version: "0.2.0".to_string(),
        portfolio_nav: Some(100_000.0),
        reporting_currency: Some("USD".to_string()),
        position_quantities: None,
        position_values: None,
        mark_prices: None,
        price_date_by_ticker: None,
        fx_rates: None,
        fx_date_by_currency: None,
        privacy_mode: false,
    };

    SavedScenarioRecord {
        id: "pending".to_string(),
        name: name.to_string(),
        tags: tags.into_iter().map(String::from).collect(),
        notes: "note".to_string(),
        created_at,
        created_by: "admin".to_string(),
        owner_label: Some("rs".to_string()),
        scenario_text: "Oil shock".to_string(),
        portfolio_snapshot_ref: None,
        portfolio_holdings: holdings,
        portfolio_key: "us_tech_growth".to_string(),
        portfolio_name: "US Tech Growth".to_string(),
        analog_events_snapshot: analogs_snap,
        result,
        reproducibility: repro,
    }
}

#[test]
fn firestore_codec_roundtrips_all_types_and_preserves_timestamps() {
    let input = serde_json::json!({
        "str_field": "hello",
        "int_field": 42,
        "float_field": -0.125,
        "bool_field": true,
        "null_field": null,
        "created_at": "2026-06-01T12:34:56.789000Z",
        "expires_at": "2026-07-01T00:00:00Z",
        "at": "2026-06-01T12:00:00Z",
        "window_start": "2026-06-01T11:55:00Z",
        "as_of_date": "2026-06-01",
        "empty_arr": [],
        "tags": ["a", "b"],
        "nested": { "empty_map": {}, "k": [1, 2.5, null] }
    });
    let map = input.as_object().unwrap();
    let encoded = json_to_firestore_fields(map);

    assert!(encoded["created_at"].get("timestampValue").is_some());
    assert!(encoded["expires_at"].get("timestampValue").is_some());
    assert!(encoded["at"].get("timestampValue").is_some());
    assert!(encoded["window_start"].get("timestampValue").is_some());
    assert_eq!(encoded["as_of_date"]["stringValue"], "2026-06-01");
    assert_eq!(encoded["int_field"]["integerValue"], "42");
    assert_eq!(encoded["float_field"]["doubleValue"], -0.125);
    assert_eq!(encoded["bool_field"]["booleanValue"], true);
    assert!(encoded["null_field"].get("nullValue").is_some());
    assert_eq!(
        encoded["empty_arr"],
        serde_json::json!({ "arrayValue": {} })
    );

    let decoded = Value::Object(firestore_fields_to_json(&encoded));
    assert_eq!(decoded["str_field"], "hello");
    assert_eq!(decoded["int_field"], 42);
    assert_eq!(decoded["float_field"], -0.125);
    assert_eq!(decoded["bool_field"], true);
    assert_eq!(decoded["null_field"], Value::Null);
    assert_eq!(decoded["empty_arr"], serde_json::json!([]));
    assert_eq!(decoded["tags"], serde_json::json!(["a", "b"]));
    assert_eq!(decoded["nested"]["empty_map"], serde_json::json!({}));
    assert_eq!(decoded["nested"]["k"], serde_json::json!([1, 2.5, null]));
    // Timestamps parse cleanly back to DateTime<Utc>
    assert!(DateTime::parse_from_rfc3339(decoded["created_at"].as_str().unwrap()).is_ok());
}

#[tokio::test]
async fn in_memory_store_enforces_all_invariants() {
    let store = InMemoryFirestoreStore::new();
    let t1 = Utc::now() - chrono::Duration::hours(2);
    let t2 = Utc::now() - chrono::Duration::hours(1);

    let sc1 = store
        .save_scenario(&sample_scenario_record("old", t1, vec!["a"]))
        .await
        .unwrap();
    let sc2 = store
        .save_scenario(&sample_scenario_record("new", t2, vec!["b"]))
        .await
        .unwrap();
    assert_eq!(sc1, "sc_1");
    assert_eq!(sc2, "sc_2");

    let all = store.list_scenarios(None, 50).await.unwrap();
    assert_eq!(
        all.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        vec!["new", "old"]
    );
    let only_a = store.list_scenarios(Some("a"), 50).await.unwrap();
    assert_eq!(only_a.len(), 1);
    assert_eq!(only_a[0].id, sc1);

    // Portfolio + snapshot monotonic IDs
    let pid = store
        .create_portfolio(&SavedPortfolioRecord {
            id: "ignored".to_string(),
            name: "Book".to_string(),
            description: "desc".to_string(),
            created_at: Utc::now(),
            updated_at: None,
            created_by: "admin".to_string(),
            owner_label: None,
            holdings_mode: nami_core::schemas::PortfolioHoldingsMode::Weights,
            holdings: IndexMap::new(),
            position_quantities: None,
            positions: Vec::new(),
            benchmark: None,
            default_nav: None,
            reporting_currency: None,
            tags: Vec::new(),
            is_default: false,
            archived: false,
            account: None,
            brokerage: None,
            tax_wrapper: None,
            sort_order: 0,
            portfolio_role: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(pid, "pf_3");

    let mut h = IndexMap::new();
    h.insert("AAPL".to_string(), 1.0);
    let sn_id = store
        .save_snapshot(
            &pid,
            &PortfolioSnapshotRecord {
                id: "ignored".to_string(),
                portfolio_id: pid.clone(),
                as_of_date: d(2026, 5, 29),
                holdings: h,
                holdings_mode: nami_core::schemas::PortfolioHoldingsMode::Weights,
                position_quantities: None,
                positions: Vec::new(),
                reporting_currency: None,
                nav: None,
                gross_assets: None,
                total_liabilities: None,
                mark_prices: None,
                fx_rates: None,
                cash_flows: Vec::new(),
                valuation_manifest: None,
                notes: String::new(),
                created_at: Utc::now(),
                created_by: "admin".to_string(),
                owner_label: None,
                corporate_action_basis: None,
                snapshot_provenance: None,
                effective_pricing_date: None,
                effective_fx_date: None,
                pricing_complete: None,
                missing_price_tickers: Vec::new(),
                replaces_same_date: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(sn_id, "sn_4");
    assert!(store.get_snapshot(&pid, &sn_id).await.unwrap().is_some());

    // Shared snapshot size guard (> 900KB -> TooLarge) and expiry check
    let rec = sample_scenario_record("s", Utc::now(), vec![]);
    let mut oversized = SharedSnapshotRecord {
        share_id: "too-big".to_string(),
        name: "x".repeat(MAX_FIRESTORE_DOC_BYTES + 100),
        created_at: Utc::now(),
        expires_at: Utc::now() + chrono::Duration::days(30),
        disclaimer: "d".to_string(),
        result: rec.result.clone(),
        analog_events_snapshot: rec.analog_events_snapshot.clone(),
        reproducibility: rec.reproducibility.clone(),
    };
    assert!(matches!(
        store.save_shared_snapshot(&oversized).await,
        Err(NamiError::TooLarge(_))
    ));

    oversized.share_id = "expired-1".to_string();
    oversized.name = "short".to_string();
    oversized.expires_at = Utc::now() - chrono::Duration::seconds(5);
    store.save_shared_snapshot(&oversized).await.unwrap();
    assert!(store
        .get_shared_snapshot("expired-1")
        .await
        .unwrap()
        .is_none());

    oversized.share_id = "live-1".to_string();
    oversized.expires_at = Utc::now() + chrono::Duration::days(30);
    store.save_shared_snapshot(&oversized).await.unwrap();
    assert!(store.get_shared_snapshot("live-1").await.unwrap().is_some());

    // Budget reserve/settle/cap
    assert!(store
        .reserve_budget("2026-06-01", 10.0, 25.0, true)
        .await
        .unwrap());
    assert!(store
        .reserve_budget("2026-06-01", 15.0, 25.0, false)
        .await
        .unwrap());
    assert!(!store
        .reserve_budget("2026-06-01", 0.01, 25.0, false)
        .await
        .unwrap());
    store
        .settle_budget("2026-06-01", 10.0, 4.5, 1000, 500)
        .await
        .unwrap();
    let u = store.usage_daily("2026-06-01").await.unwrap();
    assert!((u.spent - 4.5).abs() < 1e-9);
    assert!((u.reserved - 15.0).abs() < 1e-9);
    assert_eq!(u.runs, 1);
    assert_eq!(u.calls, 1);
    assert_eq!(u.tokens_in, 1000);
    assert_eq!(u.tokens_out, 500);

    // Auth throttle
    assert_eq!(store.unlock_failure_count("ip1", 900).await.unwrap(), 0);
    assert_eq!(store.record_failed_unlock("ip1", 900).await.unwrap(), 1);
    assert_eq!(store.record_failed_unlock("ip1", 900).await.unwrap(), 2);
    assert_eq!(store.unlock_failure_count("ip1", 900).await.unwrap(), 2);
    store.clear_unlock_failures("ip1").await.unwrap();
    assert_eq!(store.unlock_failure_count("ip1", 900).await.unwrap(), 0);

    // Audit survives purge_all
    store
        .write_audit(&AuditEntry {
            action: "save".to_string(),
            target_type: "scenario".to_string(),
            target_id: Some(sc1),
            request_id: None,
            ip_hash: None,
            at: Utc::now(),
        })
        .await
        .unwrap();

    let purged = store.purge_all().await.unwrap();
    assert_eq!(
        purged,
        PurgeResponse {
            scenarios: 2,
            portfolios: 1,
            snapshots: 1,
        }
    );
    assert!(store.get_shared_snapshot("live-1").await.unwrap().is_none());
    assert_eq!(store.list_audit(10).await.unwrap().len(), 1);
    store.ping().await.unwrap();
}

#[tokio::test]
async fn rest_store_handles_missing_index_batch_get_tx_conflict_retry_and_purge() {
    let commit_attempts = Arc::new(AtomicUsize::new(0));
    let ca = commit_attempts.clone();
    let purged_docs = Arc::new(Mutex::new(Vec::<String>::new()));
    let pd = purged_docs.clone();

    let server = MockServer::start(move |req| {
        let p = req.path.as_str();
        if p == "/v1/projects/proj/databases/(default)/documents:runQuery" {
            return MockResponse::json(
                400,
                serde_json::json!({
                    "error": {
                        "status": "FAILED_PRECONDITION",
                        "message": "The query requires an index."
                    }
                }),
            );
        }
        if p == "/v1/projects/proj/databases/(default)/documents:batchGet" {
            return MockResponse::json(
                200,
                serde_json::json!([
                    {
                        "found": {
                            "name": "projects/proj/databases/(default)/documents/usage_daily/2026-06-01",
                            "fields": {
                                "spent": { "doubleValue": 3.25 },
                                "runs": { "integerValue": "7" }
                            }
                        }
                    },
                    {
                        "missing": "projects/proj/databases/(default)/documents/usage_daily/2026-06-02"
                    }
                ]),
            );
        }
        if p == "/v1/projects/proj/databases/(default)/documents:beginTransaction" {
            return MockResponse::json(200, serde_json::json!({ "transaction": "tx+abc==" }));
        }
        if p.starts_with("/v1/projects/proj/databases/(default)/documents/usage_daily/2026-06-01?transaction=") {
            return MockResponse::json(
                200,
                serde_json::json!({
                    "name": "projects/proj/databases/(default)/documents/usage_daily/2026-06-01",
                    "fields": {
                        "spent": { "doubleValue": 5.0 },
                        "reserved": { "doubleValue": 2.0 },
                        "runs": { "integerValue": "3" }
                    }
                }),
            );
        }
        if p == "/v1/projects/proj/databases/(default)/documents:commit" {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            if body.get("transaction").is_some() {
                let n = ca.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // First attempt aborts with 409 -> client MUST retry!
                    return MockResponse::json(
                        409,
                        serde_json::json!({ "error": { "status": "ABORTED" } }),
                    );
                }
                return MockResponse::json(200, serde_json::json!({ "writeResults": [{}] }));
            }
            // Purge commit (no transaction)
            let writes = body["writes"].as_array().unwrap();
            assert!(writes.len() <= BATCH_LIMIT);
            for w in writes {
                pd.lock()
                    .unwrap()
                    .push(w["delete"].as_str().unwrap().to_string());
            }
            return MockResponse::json(200, serde_json::json!({ "writeResults": [] }));
        }
        if p == "/v1/projects/proj/databases/(default)/documents/portfolios?pageSize=1" {
            return MockResponse::json(200, serde_json::json!({ "documents": [] }));
        }
        if p == "/v1/projects/proj/databases/(default)/documents/saved_scenarios?pageSize=300" {
            return MockResponse::json(
                200,
                serde_json::json!({
                    "documents": [{ "name": "projects/proj/databases/(default)/documents/saved_scenarios/s1", "fields": {} }]
                }),
            );
        }
        if p == "/v1/projects/proj/databases/(default)/documents/portfolios?pageSize=300" {
            return MockResponse::json(
                200,
                serde_json::json!({
                    "documents": [{ "name": "projects/proj/databases/(default)/documents/portfolios/p1", "fields": {} }]
                }),
            );
        }
        if p == "/v1/projects/proj/databases/(default)/documents/portfolios/p1/snapshots?pageSize=300" {
            return MockResponse::json(
                200,
                serde_json::json!({
                    "documents": [{ "name": "projects/proj/databases/(default)/documents/portfolios/p1/snapshots/sn1", "fields": {} }]
                }),
            );
        }
        if p == "/v1/projects/proj/databases/(default)/documents/shared_snapshots?pageSize=300" {
            return MockResponse::json(
                200,
                serde_json::json!({
                    "documents": [{ "name": "projects/proj/databases/(default)/documents/shared_snapshots/sh1", "fields": {} }]
                }),
            );
        }
        MockResponse::text(404, "not found")
    })
    .await;

    let auth = Arc::new(StaticTokenProvider::new("tok"));
    let store = FirestoreRestStore::with_base_url("proj", auth, server.base_url())
        .unwrap()
        .with_tx_retry_delay_ms(0);

    // Missing composite index error surfaces exact gcloud command
    let err = store.list_scenarios(Some("macro"), 20).await.unwrap_err();
    assert!(matches!(err, NamiError::StoreUnavailable(_)));
    assert!(err
        .to_string()
        .contains("gcloud firestore indexes composite create"));

    // batchGet decodes found + missing
    let batch = store
        .usage_daily_batch(&["2026-06-01".to_string(), "2026-06-02".to_string()])
        .await
        .unwrap();
    assert!((batch["2026-06-01"].spent - 3.25).abs() < 1e-9);
    assert_eq!(batch["2026-06-01"].runs, 7);
    assert_eq!(batch["2026-06-02"], DailyUsageDoc::default());

    // Transactional reserve retries on HTTP 409 ABORTED and succeeds on attempt 2
    assert!(store
        .reserve_budget("2026-06-01", 3.0, 25.0, true)
        .await
        .unwrap());
    assert_eq!(commit_attempts.load(Ordering::SeqCst), 2);

    // Ping succeeds
    store.ping().await.unwrap();

    // Purge deletes scenarios, snapshots, portfolios, shared_snapshots, NEVER audit_log
    let purged = store.purge_all().await.unwrap();
    assert_eq!(
        purged,
        PurgeResponse {
            scenarios: 1,
            portfolios: 1,
            snapshots: 1,
        }
    );
    let deleted = purged_docs.lock().unwrap();
    assert_eq!(deleted.len(), 4);
    assert!(!deleted.iter().any(|d| d.contains("audit_log")));
}

#[tokio::test]
async fn rest_store_crud_subcollection_query_audit_and_purge_chunking() {
    let batch_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
    let bs = batch_sizes.clone();
    let docs_mem: Arc<Mutex<HashMap<String, Map<String, Value>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let dm = docs_mem.clone();

    let server = MockServer::start(move |req| {
        let p = req.path.as_str();
        let root = "/v1/projects/proj/databases/(default)/documents";

        // POST create portfolio / scenario / snapshot / audit
        if req.method == "POST" && p == format!("{root}/saved_scenarios") {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            let fields = body["fields"].as_object().unwrap().clone();
            dm.lock().unwrap().insert("saved_scenarios/sc99".to_string(), fields.clone());
            return MockResponse::json(
                200,
                serde_json::json!({
                    "name": "projects/proj/databases/(default)/documents/saved_scenarios/sc99",
                    "fields": fields
                }),
            );
        }
        if req.method == "GET" && p == format!("{root}/saved_scenarios/sc99") {
            if let Some(fields) = dm.lock().unwrap().get("saved_scenarios/sc99").cloned() {
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "name": "projects/proj/databases/(default)/documents/saved_scenarios/sc99",
                        "fields": fields
                    }),
                );
            }
            return MockResponse::text(404, "not found");
        }
        if req.method == "POST" && p == format!("{root}/portfolios/p1:runQuery") {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            assert_eq!(body["structuredQuery"]["from"][0]["collectionId"], "snapshots");
            return MockResponse::json(
                200,
                serde_json::json!([
                    {
                        "document": {
                            "name": "projects/proj/databases/(default)/documents/portfolios/p1/snapshots/sn1",
                            "fields": {
                                "portfolio_id": { "stringValue": "p1" },
                                "as_of_date": { "stringValue": "2026-05-29" },
                                "holdings": { "mapValue": { "fields": { "AAPL": { "doubleValue": 1.0 } } } },
                                "notes": { "stringValue": "n" },
                                "created_at": { "timestampValue": "2026-05-29T12:00:00Z" },
                                "created_by": { "stringValue": "admin" }
                            }
                        }
                    }
                ]),
            );
        }
        if req.method == "GET" && p == format!("{root}/saved_scenarios?pageSize=300") {
            // Return 500 scenario docs across 2 pages (300 + 200) to test 450-op batch chunking!
            let docs: Vec<Value> = (0..300)
                .map(|i| {
                    serde_json::json!({
                        "name": format!("projects/proj/databases/(default)/documents/saved_scenarios/d{i}"),
                        "fields": {}
                    })
                })
                .collect();
            return MockResponse::json(
                200,
                serde_json::json!({ "documents": docs, "nextPageToken": "page2" }),
            );
        }
        if req.method == "GET" && p == format!("{root}/saved_scenarios?pageSize=300&pageToken=page2") {
            let docs: Vec<Value> = (300..500)
                .map(|i| {
                    serde_json::json!({
                        "name": format!("projects/proj/databases/(default)/documents/saved_scenarios/d{i}"),
                        "fields": {}
                    })
                })
                .collect();
            return MockResponse::json(200, serde_json::json!({ "documents": docs }));
        }
        if req.method == "GET"
            && (p == format!("{root}/portfolios?pageSize=300")
                || p == format!("{root}/shared_snapshots?pageSize=300"))
        {
            return MockResponse::json(200, serde_json::json!({ "documents": [] }));
        }
        if req.method == "POST" && p == format!("{root}:commit") {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            let n = body["writes"].as_array().unwrap().len();
            bs.lock().unwrap().push(n);
            return MockResponse::json(200, serde_json::json!({ "writeResults": [] }));
        }
        MockResponse::text(404, "not found")
    })
    .await;

    let auth = Arc::new(StaticTokenProvider::new("tok"));
    let store = FirestoreRestStore::with_base_url("proj", auth, server.base_url())
        .unwrap()
        .with_tx_retry_delay_ms(0);

    // Save + Get full SavedScenarioRecord round-trip through typed-value codec
    let rec = sample_scenario_record("Roundtrip", Utc::now(), vec!["macro"]);
    let saved_id = store.save_scenario(&rec).await.unwrap();
    assert_eq!(saved_id, "sc99");
    let loaded = store.get_scenario("sc99").await.unwrap().unwrap();
    assert_eq!(loaded.id, "sc99");
    assert_eq!(loaded.name, "Roundtrip");
    assert_eq!(loaded.tags, vec!["macro"]);

    // Subcollection runQuery on portfolios/p1/snapshots
    let snaps = store.list_snapshots("p1").await.unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].id, "sn1");
    assert_eq!(snaps[0].portfolio_id, "p1");

    // Purge 500 docs -> split into [450, 50] commit batches!
    let purged = store.purge_all().await.unwrap();
    assert_eq!(purged.scenarios, 500);
    assert_eq!(*batch_sizes.lock().unwrap(), vec![450, 50]);
}

#[tokio::test]
async fn rest_store_encrypts_sensitive_portfolio_fields_and_reads_legacy_unencrypted() {
    let stored_fields: Arc<Mutex<HashMap<String, Map<String, Value>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let sf = stored_fields.clone();

    let server = MockServer::start(move |req| {
        let p = req.path.as_str();
        let root = "/v1/projects/proj/databases/(default)/documents";
        if req.method == "POST" && p == format!("{root}/portfolios") {
            let body: Value = serde_json::from_str(&req.body).unwrap();
            let fields = body["fields"].as_object().unwrap().clone();
            sf.lock().unwrap().insert("p_enc".to_string(), fields.clone());
            return MockResponse::json(
                200,
                serde_json::json!({
                    "name": "projects/proj/databases/(default)/documents/portfolios/p_enc",
                    "fields": fields
                }),
            );
        }
        if req.method == "GET" && p == format!("{root}/portfolios/p_enc") {
            if let Some(fields) = sf.lock().unwrap().get("p_enc").cloned() {
                return MockResponse::json(
                    200,
                    serde_json::json!({
                        "name": "projects/proj/databases/(default)/documents/portfolios/p_enc",
                        "fields": fields
                    }),
                );
            }
        }
        if req.method == "GET" && p == format!("{root}/portfolios/p_legacy") {
            return MockResponse::json(
                200,
                serde_json::json!({
                    "name": "projects/proj/databases/(default)/documents/portfolios/p_legacy",
                    "fields": {
                        "name": { "stringValue": "Legacy Plain" },
                        "description": { "stringValue": "plain text" },
                        "created_at": { "timestampValue": "2026-06-01T00:00:00Z" },
                        "created_by": { "stringValue": "admin" },
                        "holdings_mode": { "stringValue": "weights" },
                        "holdings": { "mapValue": { "fields": { "AAPL": { "doubleValue": 1.0 } } } },
                        "tags": { "arrayValue": {} },
                        "is_default": { "booleanValue": false }
                    }
                }),
            );
        }
        MockResponse::text(404, "not found")
    })
    .await;

    let cipher = FieldCipher::from_encoded_key(
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .unwrap();
    let auth = Arc::new(StaticTokenProvider::new("tok"));
    let store_enc = FirestoreRestStore::with_base_url("proj", auth.clone(), server.base_url())
        .unwrap()
        .with_field_cipher(Some(cipher));

    let mut holdings = IndexMap::new();
    holdings.insert("NVDA".to_string(), 1.0);
    let rec = SavedPortfolioRecord {
        id: String::new(),
        name: "Encrypted Book".to_string(),
        description: "sensitive note".to_string(),
        created_at: Utc::now(),
        updated_at: None,
        created_by: "admin".to_string(),
        owner_label: None,
        holdings_mode: nami_core::schemas::PortfolioHoldingsMode::Weights,
        holdings,
        position_quantities: None,
        positions: Vec::new(),
        benchmark: None,
        default_nav: None,
        reporting_currency: Some("JPY".to_string()),
        tags: vec![],
        is_default: false,
        archived: false,
        account: None,
        brokerage: None,
        tax_wrapper: None,
        sort_order: 0,
        portfolio_role: Default::default(),
    };

    let pid = store_enc.create_portfolio(&rec).await.unwrap();
    assert_eq!(pid, "p_enc");

    // Verify stored Firestore fields are encrypted envelopes (no plaintext ticker/note!)
    {
        let raw = stored_fields.lock().unwrap().get("p_enc").unwrap().clone();
        let holdings_wire = raw["holdings"]["stringValue"].as_str().unwrap();
        assert!(is_encrypted_envelope(holdings_wire));
        assert!(!holdings_wire.contains("NVDA"));
        let desc_wire = raw["description"]["stringValue"].as_str().unwrap();
        assert!(is_encrypted_envelope(desc_wire));
    }

    // Reading with the key decrypts seamlessly
    let loaded = store_enc.get_portfolio("p_enc").await.unwrap().unwrap();
    assert_eq!(loaded.description, "sensitive note");
    assert!((loaded.holdings["NVDA"] - 1.0).abs() < 1e-12);

    // Reading legacy unencrypted doc with key enabled still works transparently
    let legacy = store_enc.get_portfolio("p_legacy").await.unwrap().unwrap();
    assert_eq!(legacy.name, "Legacy Plain");
    assert!((legacy.holdings["AAPL"] - 1.0).abs() < 1e-12);

    // Reading encrypted doc WITHOUT key fails closed!
    let store_no_key = FirestoreRestStore::with_base_url("proj", auth, server.base_url()).unwrap();
    assert!(matches!(
        store_no_key.get_portfolio("p_enc").await,
        Err(NamiError::Config(_))
    ));
}

#[tokio::test]
async fn firestore_codec_roundtrips_u64_boundaries_and_isolates_damaged_predictive_runs() {
    // 1. Exact Firestore codec round-trip for 2^53-1, 2^53+1, i64::MAX, i64::MAX+1, u64::MAX
    let boundary_vals: [u64; 6] = [
        0,
        9_007_199_254_740_991, // 2^53 - 1
        9_007_199_254_740_993, // 2^53 + 1
        i64::MAX as u64,       // 2^63 - 1
        (i64::MAX as u64) + 1, // 2^63
        u64::MAX,              // 2^64 - 1
    ];
    for v in boundary_vals {
        let fv = json_to_firestore_value(Some("seed"), &Value::Number(v.into()));
        if v > i64::MAX as u64 {
            assert!(
                fv.get("doubleValue").is_none(),
                "u64 > i64::MAX must never encode to lossy doubleValue"
            );
        }
        let decoded = firestore_value_to_json(&fv);
        assert_eq!(decoded.as_u64(), Some(v), "lossless codec mismatch for {v}");
    }

    // 2. Mixed valid v2, legacy lossy doubleValue (1.6953916012712e+19), and malformed doc
    let store = InMemoryFirestoreStore::new();
    let make_run_obj = |id: &str, seed_val: Value, tail_seed_val: Value| -> Map<String, Value> {
        let rep_path = serde_json::json!({
            "path_index": 50,
            "percentile_rank": 0.995,
            "seed": tail_seed_val,
            "sampler_version": "fhs-mc-v1",
            "portfolio_loss_reporting": 720000.0,
            "portfolio_loss_pct": 0.109
        });
        let baseline = serde_json::json!({
            "label": "FHS Baseline",
            "metric_kind": "fhs_baseline",
            "is_predictive_var": true,
            "num_paths": 10000,
            "var_95_pct": 0.05,
            "var_95_reporting": 330000.0,
            "var_95_se_pct": 0.001,
            "es_95_pct": 0.07,
            "es_95_reporting": 462000.0,
            "es_95_se_pct": 0.002,
            "var_99_pct": 0.09,
            "var_99_reporting": 594000.0,
            "var_99_se_pct": 0.002,
            "es_99_pct": 0.11,
            "es_99_reporting": 726000.0,
            "es_99_se_pct": 0.003,
            "mean_loss_pct": 0.001,
            "mean_loss_reporting": 6600.0,
            "median_loss_pct": 0.0,
            "median_loss_reporting": 0.0,
            "max_loss_pct": 0.18,
            "max_loss_reporting": 1188000.0,
            "tail_drivers": serde_json::to_value(nami_core::predictive_stress::TailDriversBreakdown::default()).unwrap(),
            "representative_tail_path": rep_path,
            "conditioning": serde_json::to_value(nami_core::predictive_stress::ConditioningDiagnostics::default()).unwrap()
        });
        let book = serde_json::json!({
            "book_id": "pf_1",
            "book_name": "Synthetic",
            "scope_kind": "portfolio",
            "is_consolidated": false,
            "nav_reporting": 6600000.0,
            "reporting_currency": "JPY",
            "holdings_snapshot_id": "hold_1",
            "data_quality": {
                "as_of_date": "2026-12-11",
                "latest_factor_date": "2026-12-07",
                "factor_history_weeks": 156,
                "stale_days": 0,
                "is_stale": false,
                "modeled_exposure_pct": 1.0,
                "excluded_exposure_pct": 0.0,
                "excluded_exposure_reporting": 0.0
            },
            "baseline": baseline
        });
        serde_json::json!({
            "job_id": "psjob_1",
            "owner_id": "admin",
            "created_at": "2026-12-12T10:00:00Z",
            "mode": "baseline",
            "market_snapshot_id": "mkt_1",
            "holdings_snapshot_id": "hold_1",
            "result_cache_key": format!("ck_{id}"),
            "market_as_of_date": "2026-12-11",
            "horizon_weeks": 1.0,
            "sampler_version": "fhs-mc-v1",
            "seed": seed_val,
            "settings": {
                "horizon_weeks": 1.0,
                "num_paths": 10000,
                "batch_size": 2500,
                "seed": seed_val,
                "reporting_currency": "JPY"
            },
            "books": [book],
            "runtime_ms": 25,
            "peak_batch_memory_bytes": 1024,
            "excluded_from_automated_optimization": true,
            "disclaimer": "Experimental"
        })
        .as_object()
        .unwrap()
        .clone()
    };

    // Valid v2 run with u64::MAX stream seed
    let v2_obj = make_run_obj(
        "psrun_valid",
        Value::Number(42u64.into()),
        Value::Number(u64::MAX.into()),
    );
    let v2_rec = decode_predictive_run_json({
        let mut m = v2_obj;
        m.insert("id".to_string(), Value::String("psrun_valid".to_string()));
        Value::Object(m)
    })
    .unwrap();
    store.save_predictive_stress_run(&v2_rec).await.unwrap();

    // Legacy Firestore doc with doubleValue 1.6953916012712e+19 (exact observed failure mode!)
    let lossy_num: Value = serde_json::from_str("1.6953916012712e+19").unwrap();
    let legacy_obj = make_run_obj("psrun_legacy_lossy", Value::Number(42u64.into()), lossy_num);
    store.insert_raw_predictive_stress_run_fields(
        "psrun_legacy_lossy",
        json_to_firestore_fields(&legacy_obj),
    );

    // Completely malformed doc
    let mut bad_fields = Map::new();
    bad_fields.insert(
        "owner_id".to_string(),
        serde_json::json!({ "stringValue": "admin" }),
    );
    bad_fields.insert(
        "books".to_string(),
        serde_json::json!({ "stringValue": "corrupt" }),
    );
    store.insert_raw_predictive_stress_run_fields("psrun_malformed", bad_fields);

    // Listing MUST NOT 503: returns both valid & salvaged runs + isolates malformed doc!
    let report = store
        .list_predictive_stress_runs_with_diagnostics("admin", 50)
        .await
        .unwrap();
    assert_eq!(report.total_scanned, 3);
    assert_eq!(report.valid_count, 2);
    assert_eq!(report.degraded_seed_count, 1);
    assert_eq!(report.damaged_count, 1);
    assert_eq!(report.damaged_runs[0].id, "psrun_malformed");

    let valid = report.runs.iter().find(|r| r.id == "psrun_valid").unwrap();
    assert_eq!(
        valid.books[0].baseline.representative_tail_path.seed,
        u64::MAX
    );
    assert_eq!(
        valid.books[0]
            .baseline
            .representative_tail_path
            .seed_str
            .as_deref(),
        Some("18446744073709551615")
    );
    assert_eq!(valid.exact_replay_available, Some(true));

    let salvaged = report
        .runs
        .iter()
        .find(|r| r.id == "psrun_legacy_lossy")
        .unwrap();
    assert_eq!(salvaged.exact_replay_available, Some(false));
    assert_eq!(
        salvaged.books[0]
            .baseline
            .representative_tail_path
            .replay_exact,
        Some(false)
    );
    assert!(salvaged.books[0]
        .baseline
        .representative_tail_path
        .raw_unrecoverable_seed
        .is_some());
}

#[tokio::test]
async fn heavy_collections_use_smaller_page_size_and_accept_large_firestore_list_pages() {
    let seen_paths = Arc::new(Mutex::new(Vec::<String>::new()));
    let sp = Arc::clone(&seen_paths);

    // Build an intentionally large (> 8 MiB, < 32 MiB) page 1 response for `predictive_stress_runs`
    // mimicking production Firestore REST JSON (~17.6 MiB on dense run histories).
    let filler = "x".repeat(9 * 1024 * 1024);
    let big_page = serde_json::json!({
        "documents": [{
            "name": "projects/proj/databases/(default)/documents/predictive_stress_runs/psrun_big",
            "fields": {
                "owner_id": { "stringValue": "admin" },
                "corrupt_note": { "stringValue": filler }
            }
        }]
    });
    let big_page_bytes = serde_json::to_vec(&big_page).unwrap();
    assert!(
        big_page_bytes.len() > MAX_HTTP_BODY_BYTES,
        "test page must exceed general 8 MiB REST cap"
    );
    assert!(
        big_page_bytes.len() < MAX_FIRESTORE_LIST_BODY_BYTES,
        "test page must fit within 32 MiB Firestore list cap"
    );
    let big_page_str = Arc::new(String::from_utf8(big_page_bytes).unwrap());
    let body_ref = Arc::clone(&big_page_str);

    let server = MockServer::start(move |req| {
        let path_with_q = req.path.clone();
        sp.lock().unwrap().push(path_with_q.clone());
        if path_with_q
            == format!(
                "/v1/projects/proj/databases/(default)/documents/{COL_PS_RUNS}?pageSize={HEAVY_DOC_LIST_PAGE_SIZE}"
            )
        {
            return MockResponse {
                status: 200,
                content_type: "application/json".to_string(),
                body: (*body_ref).clone(),
            };
        }
        MockResponse::text(404, "unexpected pageSize or path")
    })
    .await;

    let auth = Arc::new(StaticTokenProvider::new("tok"));
    let store = FirestoreRestStore::with_base_url("proj", auth, server.base_url())
        .unwrap()
        .with_tx_retry_delay_ms(0);

    let report = store
        .list_predictive_stress_runs_with_diagnostics("admin", 20)
        .await
        .expect("list >8 MiB predictive_stress_runs page must succeed without 503");
    assert_eq!(report.total_scanned, 1);
    assert_eq!(report.damaged_count, 1);

    let paths = seen_paths.lock().unwrap();
    assert_eq!(
        paths.as_slice(),
        &[format!(
            "/v1/projects/proj/databases/(default)/documents/{COL_PS_RUNS}?pageSize={HEAVY_DOC_LIST_PAGE_SIZE}"
        )]
    );
}

/// One stored household document whose `updateTime` is `t{revision}`. `rivals` other writers
/// each get in just before one of our commits.
#[tokio::test]
async fn personal_wealth_writes_never_overwrite_a_change_they_have_not_read() {
    let revision = Arc::new(AtomicUsize::new(1));
    let rivals = Arc::new(AtomicUsize::new(0));
    let (stored, waiting) = (revision.clone(), rivals.clone());
    let server = MockServer::start(move |req| {
        let current = stored.load(Ordering::SeqCst);
        if req.path.ends_with(":commit") {
            if waiting.load(Ordering::SeqCst) > 0 {
                waiting.fetch_sub(1, Ordering::SeqCst);
                stored.fetch_add(1, Ordering::SeqCst);
            }
            let body: Value = serde_json::from_str(&req.body).unwrap();
            let read = &body["writes"][0]["currentDocument"]["updateTime"];
            if *read != format!("t{}", stored.load(Ordering::SeqCst)) {
                return MockResponse::text(400, r#"{"error": {"status": "FAILED_PRECONDITION"}}"#);
            }
            stored.fetch_add(1, Ordering::SeqCst);
            return MockResponse::json(200, serde_json::json!({ "writeResults": [{}] }));
        }
        MockResponse::json(
            200,
            serde_json::json!({
                "name": "projects/proj/databases/(default)/documents/pw_accounts/o__h__a",
                "updateTime": format!("t{current}"),
                "fields": {
                    "owner_id": { "stringValue": "o" },
                    "household_id": { "stringValue": "h" },
                    "revision": { "integerValue": current.to_string() },
                }
            }),
        )
    })
    .await;
    let key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let auth = Arc::new(StaticTokenProvider::new("tok"));
    let store = FirestoreRestStore::with_base_url("proj", auth, server.base_url())
        .unwrap()
        .with_field_cipher(Some(FieldCipher::from_encoded_key(key).unwrap()))
        .with_tx_retry_delay_ms(0);
    let accounts = nami_core::personal_wealth::PersonalWealthCollection::Accounts;
    let payload = serde_json::json!({ "name": "Bank" });
    let save = |expected| store.pw_upsert_doc(accounts, "a", "o", "h", expected, &payload);

    // Two rivals get in first, so the write is repeated on top of theirs.
    rivals.store(2, Ordering::SeqCst);
    assert_eq!(save(None).await.unwrap(), 4);
    // A writer that relies on revision 4 is told that a rival changed it meanwhile.
    rivals.store(1, Ordering::SeqCst);
    assert!(matches!(save(Some(4)).await, Err(NamiError::Conflict(_))));
    rivals.store(1, Ordering::SeqCst);
    let delete = store.pw_delete_doc(accounts, "a", "o", "h", Some(5)).await;
    assert!(matches!(delete, Err(NamiError::Conflict(_))));
    assert_eq!(revision.load(Ordering::SeqCst), 6);
    assert!(store
        .pw_delete_doc(accounts, "a", "o", "h", Some(6))
        .await
        .unwrap());
}

#[tokio::test]
async fn personal_wealth_lists_refuse_to_return_part_of_a_collection() {
    let server = MockServer::start(|_| {
        MockResponse::json(
            200,
            serde_json::json!({ "documents": [], "nextPageToken": "more" }),
        )
    })
    .await;
    let auth = Arc::new(StaticTokenProvider::new("tok"));
    let store = FirestoreRestStore::with_base_url("proj", auth, server.base_url()).unwrap();
    let accounts = nami_core::personal_wealth::PersonalWealthCollection::Accounts;
    let listed = store.pw_list_docs(accounts, "o", "h", usize::MAX).await;
    assert!(matches!(listed, Err(NamiError::StoreUnavailable(_))));
}

fn ts(rfc3339: &str) -> DateTime<Utc> {
    rfc3339.parse().unwrap()
}

fn dated_snapshot(as_of: NaiveDate, created_at: &str, notes: &str) -> PortfolioSnapshotRecord {
    serde_json::from_value(serde_json::json!({
        "id": "ignored",
        "portfolio_id": "ignored",
        "as_of_date": as_of,
        "notes": notes,
        "created_at": created_at,
    }))
    .unwrap()
}

fn dated_group_snapshot(as_of: NaiveDate, created_at: &str, notes: &str) -> GroupSnapshotRecord {
    GroupSnapshotRecord {
        id: "ignored".to_string(),
        group_id: "ignored".to_string(),
        as_of_date: as_of,
        reporting_currency: "USD".to_string(),
        nav: 1.0,
        gross_assets: 1.0,
        total_liabilities: 0.0,
        member_portfolio_ids: Vec::new(),
        holdings: IndexMap::new(),
        notes: notes.to_string(),
        created_at: ts(created_at),
    }
}

/// Saved in neither creation order nor its reverse, so no ID-derived order can pass by luck.
const SAME_DATE_SAVES: [(&str, &str); 3] = [
    ("2026-12-25T01:00:00Z", "first"),
    ("2026-12-25T03:00:00Z", "third"),
    ("2026-12-25T02:00:00Z", "second"),
];

#[tokio::test]
async fn in_memory_same_date_snapshots_list_newest_created_first() {
    let store = InMemoryFirestoreStore::new();
    let portfolio: SavedPortfolioRecord = serde_json::from_value(serde_json::json!({
        "id": "ignored",
        "name": "Book",
        "holdings": { "AAPL": 1.0 },
        "created_at": "2026-12-01T00:00:00Z",
    }))
    .unwrap();
    let pid = store.create_portfolio(&portfolio).await.unwrap();
    let group: PortfolioGroupRecord = serde_json::from_value(serde_json::json!({
        "id": "ignored",
        "name": "Household",
        "member_portfolio_ids": [pid.clone()],
    }))
    .unwrap();
    let gid = store.create_group(&group).await.unwrap();

    for (created_at, notes) in SAME_DATE_SAVES {
        let day = d(2026, 12, 24);
        store
            .save_snapshot(&pid, &dated_snapshot(day, created_at, notes))
            .await
            .unwrap();
        store
            .save_group_snapshot(&gid, &dated_group_snapshot(day, created_at, notes))
            .await
            .unwrap();
    }
    // Created last but dated earlier: `as_of_date` stays the primary key.
    let earlier = d(2026, 12, 23);
    store
        .save_snapshot(
            &pid,
            &dated_snapshot(earlier, "2026-12-25T09:00:00Z", "earlier date"),
        )
        .await
        .unwrap();
    store
        .save_group_snapshot(
            &gid,
            &dated_group_snapshot(earlier, "2026-12-25T09:00:00Z", "earlier date"),
        )
        .await
        .unwrap();

    let want = ["third", "second", "first", "earlier date"];
    let snaps = store.list_snapshots(&pid).await.unwrap();
    assert_eq!(
        snaps.iter().map(|s| s.notes.as_str()).collect::<Vec<_>>(),
        want
    );
    let group_snaps = store.list_group_snapshots(&gid).await.unwrap();
    assert_eq!(
        group_snaps
            .iter()
            .map(|s| s.notes.as_str())
            .collect::<Vec<_>>(),
        want
    );
}

#[tokio::test]
async fn rest_store_same_date_snapshots_list_newest_created_first() {
    let server = MockServer::start(move |req| {
        let root = "projects/proj/databases/(default)/documents";
        let docs = |parent: &str| -> Vec<Value> {
            SAME_DATE_SAVES
                .iter()
                .enumerate()
                .map(|(i, (created_at, notes))| {
                    serde_json::json!({
                        "name": format!("{root}/{parent}/snapshots/doc{i}"),
                        "fields": {
                            "as_of_date": { "stringValue": "2026-12-24" },
                            "reporting_currency": { "stringValue": "USD" },
                            "nav": { "doubleValue": 1.0 },
                            "gross_assets": { "doubleValue": 1.0 },
                            "total_liabilities": { "doubleValue": 0.0 },
                            "notes": { "stringValue": notes },
                            "created_at": { "timestampValue": created_at }
                        }
                    })
                })
                .collect()
        };
        if req.path == format!("/v1/{root}/portfolios/p1:runQuery") {
            let rows: Vec<Value> = docs("portfolios/p1")
                .into_iter()
                .map(|doc| serde_json::json!({ "document": doc }))
                .collect();
            return MockResponse::json(200, Value::Array(rows));
        }
        if req.path.starts_with(&format!("/v1/{root}/")) && req.path.contains("/g1/snapshots?") {
            return MockResponse::json(
                200,
                serde_json::json!({ "documents": docs("portfolio_groups/g1") }),
            );
        }
        MockResponse::text(404, "unexpected path")
    })
    .await;
    let store = FirestoreRestStore::with_base_url(
        "proj",
        Arc::new(StaticTokenProvider::new("tok")),
        server.base_url(),
    )
    .unwrap();

    let want = ["third", "second", "first"];
    let snaps = store.list_snapshots("p1").await.unwrap();
    assert_eq!(
        snaps.iter().map(|s| s.notes.as_str()).collect::<Vec<_>>(),
        want
    );
    let group_snaps = store.list_group_snapshots("g1").await.unwrap();
    assert_eq!(
        group_snaps
            .iter()
            .map(|s| s.notes.as_str())
            .collect::<Vec<_>>(),
        want
    );
}
