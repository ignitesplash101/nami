//! Who may reach what: the public authorization page, client registration, session
//! revocation, and the scopes each tool needs before it touches a saved book.

mod common;

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration, Utc};
use common::{
    build_analysis_test_state, mcp_call, mint_admin_cookie, mint_oauth_token_with_scope,
    CountingNoCallGemini, SyntheticMarket, TEST_HOST,
};
use hmac::{Hmac, Mac};
use nami_core::schemas::OAuthClientRecord;
use nami_server::build_router;
use nami_server::ratelimit::InMemoryRateLimiter;
use nami_server::state::AppState;
use serde_json::{json, Value};
use sha2::Sha256;
use tower::ServiceExt;

const PASSCODE: &str = "access-boundaries-passcode";

fn test_state() -> AppState {
    let gemini = Arc::new(CountingNoCallGemini {
        calls: Arc::new(AtomicUsize::new(0)),
    });
    let mut state = build_analysis_test_state(Arc::new(SyntheticMarket), gemini, PASSCODE);
    state.llm_limiter = Arc::new(InMemoryRateLimiter::with_disabled(
        state.llm_limiter.spec(),
        true,
    ));
    state
}

struct Reply {
    status: StatusCode,
    cookie: String,
    cache_control: String,
    body: String,
}

async fn send(app: &axum::Router, request: Request<Body>) -> Reply {
    let response = app.clone().oneshot(request).await.unwrap();
    let text = |name: header::HeaderName| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let cookie = text(header::SET_COOKIE);
    let cache_control = text(header::CACHE_CONTROL);
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Reply {
        status,
        cookie: cookie.split(';').next().unwrap_or("").to_string(),
        cache_control,
        body: String::from_utf8_lossy(&bytes).to_string(),
    }
}

fn request(method: Method, uri: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, TEST_HOST)
        .header(header::ORIGIN, format!("https://{TEST_HOST}"))
}

fn client_record(id: &str, age_minutes: i64, pending: bool) -> OAuthClientRecord {
    OAuthClientRecord {
        client_id: id.to_string(),
        client_name: "Test client".to_string(),
        redirect_uris: vec!["https://client.example/cb".to_string()],
        token_endpoint_auth_method: "none".to_string(),
        client_secret_hash: None,
        created_at: Utc::now() - Duration::minutes(age_minutes),
        pending,
    }
}

async fn open_consent(app: &axum::Router, scope: &str) -> Reply {
    let uri = format!(
        "/oauth/authorize?response_type=code&client_id=known&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope={}&state=s1&code_challenge={}&code_challenge_method=S256&resource=https%3A%2F%2F{TEST_HOST}%2Fmcp",
        scope.replace(':', "%3A").replace(' ', "+"),
        "A".repeat(43)
    );
    let page = send(app, request(Method::GET, &uri).body(Body::empty()).unwrap()).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    page
}

fn form_token(page: &str) -> &str {
    page.split("name=\"csrf_token\" value=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("form token")
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

#[tokio::test]
async fn the_public_consent_page_carries_nothing_derived_from_the_passcode() {
    let state = test_state();
    state
        .store
        .save_oauth_client(&client_record("known", 0, false))
        .await
        .unwrap();
    let app = build_router(state);
    let page = open_consent(&app, "nami:admin").await;
    let token = form_token(&page.body);
    let (claims, signature) = token
        .strip_prefix("csrf_")
        .and_then(|t| t.split_once('.'))
        .unwrap();
    let signed_with = |secret: &str| {
        let key = hmac_sha256(secret.as_bytes(), b"nami.oauth.v1.csrf");
        hex::encode(hmac_sha256(&key, claims.as_bytes()))
    };
    let nonce = page.cookie.split_once('=').unwrap().1;
    assert_eq!(signature, signed_with(nonce));
    assert_ne!(signature, signed_with(PASSCODE));
    let readable = URL_SAFE_NO_PAD.decode(claims).unwrap();
    assert!(!String::from_utf8_lossy(&readable).contains(nonce));

    // The form still works only with the cookie it was issued with.
    let other = open_consent(&app, "nami:admin").await;
    for (cookie, expected) in [
        (&other.cookie, StatusCode::BAD_REQUEST),
        (&page.cookie, StatusCode::FOUND),
    ] {
        let form = format!(
            "response_type=code&client_id=known&redirect_uri=https%3A%2F%2Fclient.example%2Fcb&scope=nami%3Aadmin&state=s1&code_challenge={}&code_challenge_method=S256&resource=https%3A%2F%2F{TEST_HOST}%2Fmcp&csrf_token={token}&passcode={PASSCODE}&decision=approve",
            "A".repeat(43)
        );
        let reply = send(
            &app,
            request(Method::POST, "/oauth/authorize")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::COOKIE, cookie)
                .body(Body::from(form))
                .unwrap(),
        )
        .await;
        assert_eq!(reply.status, expected, "{}", reply.body);
    }
}

#[tokio::test]
async fn the_consent_page_lists_only_what_was_requested() {
    let state = test_state();
    state
        .store
        .save_oauth_client(&client_record("known", 0, false))
        .await
        .unwrap();
    let app = build_router(state);
    let narrow = open_consent(&app, "portfolio:read").await.body;
    assert!(narrow.contains("<li>Read your saved portfolios"));
    assert!(!narrow.contains("delete") && !narrow.contains("paid AI budget"));
    let full = open_consent(&app, "nami:admin").await.body;
    assert!(full.contains("change and delete") && full.contains("paid AI budget"));
}

#[tokio::test]
async fn abandoned_registrations_do_not_block_new_clients() {
    let register = |app: axum::Router| async move {
        send(
            &app,
            request(Method::POST, "/oauth/register")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"client_name":"New","redirect_uris":["https://client.example/cb"],
                        "token_endpoint_auth_method":"none"})
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .status
    };
    for (pending, age, expected) in [
        (true, 60, StatusCode::CREATED),
        (true, 1, StatusCode::TOO_MANY_REQUESTS),
        (false, 60, StatusCode::TOO_MANY_REQUESTS),
    ] {
        let state = test_state();
        for i in 0..64 {
            state
                .store
                .save_oauth_client(&client_record(&format!("c{i}"), age, pending))
                .await
                .unwrap();
        }
        let store = state.store.clone();
        assert_eq!(register(build_router(state)).await, expected);
        assert_eq!(store.count_oauth_clients().await.unwrap(), 64);
    }
}

#[tokio::test]
async fn approving_a_client_keeps_its_slot_and_revocation_reports_failure() {
    let state = test_state();
    let store = state.store.clone();
    let app = build_router(state);
    let token = mint_oauth_token_with_scope(&app, PASSCODE, "portfolio:read").await;
    let clients = store.list_oauth_clients().await.unwrap();
    assert!(
        !clients[0].pending,
        "an approved client must not be dropped"
    );

    let mut confidential = clients[0].clone();
    confidential.token_endpoint_auth_method = "client_secret_post".to_string();
    confidential.client_secret_hash = Some("0".repeat(64));
    store.save_oauth_client(&confidential).await.unwrap();
    let revoke = |secret: &str| {
        request(Method::POST, "/oauth/revoke")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("token={token}&client_secret={secret}")))
            .unwrap()
    };
    assert_eq!(
        send(&app, revoke("wrong")).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(store.count_oauth_clients().await.unwrap(), 1);
    store.save_oauth_client(&clients[0]).await.unwrap();
    assert_eq!(send(&app, revoke("")).await.status, StatusCode::OK);
    assert_eq!(store.count_oauth_clients().await.unwrap(), 0);
}

#[tokio::test]
async fn rejected_mcp_tokens_do_not_lock_the_owner_out() {
    let app = build_router(test_state());
    for _ in 0..15 {
        let reply = send(
            &app,
            request(Method::POST, "/mcp")
                .header(header::AUTHORIZATION, "Bearer nami_oat_stale.token")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
        assert!(matches!(
            reply.status,
            StatusCode::UNAUTHORIZED | StatusCode::TOO_MANY_REQUESTS
        ));
    }
    mint_admin_cookie(&app, PASSCODE).await;
}

#[tokio::test]
async fn made_up_cookies_cannot_push_a_locked_session_off_the_list() {
    let app = build_router(test_state());
    let cookie = mint_admin_cookie(&app, PASSCODE).await;
    // Each request comes from its own address, so the per-address limit doesn't stop them.
    let lock = |cookie: String, i: usize| {
        request(Method::POST, "/api/auth/lock")
            .header("x-forwarded-for", format!("8.{}.{}.1", i / 256, i % 256))
            .header(header::COOKIE, cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap()
    };
    let saved_books = || {
        request(Method::GET, "/api/portfolios")
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap()
    };
    let open = send(&app, saved_books()).await;
    assert_eq!(open.status, StatusCode::OK);
    assert_eq!(open.cache_control, "no-store");
    send(&app, lock(cookie.clone(), 0)).await;
    for i in 0..1100 {
        send(
            &app,
            lock(
                format!("nami_admin=admin.99999999999.{i:032x}.{}", "0".repeat(64)),
                i + 1,
            ),
        )
        .await;
    }
    assert_eq!(
        send(&app, saved_books()).await.status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn narrow_tokens_cannot_reach_saved_books_or_delete_records() {
    let app = build_router(test_state());
    let admin = mint_oauth_token_with_scope(&app, PASSCODE, "nami:admin").await;
    let made = mcp_call(
        &app,
        &admin,
        "create_portfolio",
        json!({"name":"Private","position_quantities":{"NVDA":10}}),
    )
    .await;
    let id = made["structuredContent"]["portfolio"]["id"]
        .as_str()
        .unwrap();
    let call = |scope: &'static str, tool: &'static str, args: Value| {
        let app = app.clone();
        async move {
            let token = mint_oauth_token_with_scope(&app, PASSCODE, scope).await;
            let reply = mcp_call(&app, &token, tool, args).await;
            let text = reply["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string();
            (
                reply["isError"] == true && text.contains("Insufficient OAuth scope"),
                text,
            )
        }
    };
    for (scope, tool, args, refused) in [
        ("market:read", "get_mtm_valuation", json!({}), true),
        (
            "analytics:run",
            "get_risk_analytics",
            json!({"portfolio_id":id}),
            true,
        ),
        (
            "analytics:run",
            "run_stress_pack",
            json!({"portfolio_id":id}),
            true,
        ),
        (
            "analytics:run",
            "run_stress_pack",
            json!({"portfolio_name":"Private"}),
            true,
        ),
        ("analytics:run", "run_stress_pack", json!({}), true),
        (
            "analytics:run",
            "run_stress_pack",
            json!({"portfolio_key":"msci_world"}),
            false,
        ),
        (
            "analytics:run",
            "run_stress_pack",
            json!({"portfolio_holdings":{"NVDA":1.0},"portfolio_name":"Idea"}),
            false,
        ),
        (
            "analytics:run",
            "ask_analysis",
            json!({"prompt":"What if SPY drops 20%?","portfolio_key":format!("saved:{id}")}),
            true,
        ),
        (
            "portfolio:read analytics:run",
            "run_stress_pack",
            json!({"portfolio_id":id}),
            false,
        ),
        (
            "portfolio:read analytics:run",
            "simulate_what_if",
            json!({"action":"delete","what_if_id":"w1"}),
            true,
        ),
        (
            "portfolio:write optimize:run",
            "manage_optimizations",
            json!({"action":"delete","optimization_id":"o1"}),
            true,
        ),
        (
            "portfolio:write",
            "manage_transactions",
            json!({"action":"delete","transaction_id":"t1"}),
            true,
        ),
        (
            "portfolio:write",
            "manage_tags",
            json!({"action":"create","tag":{"name":"Core"}}),
            false,
        ),
    ] {
        let shown = args.to_string();
        let (was_refused, text) = call(scope, tool, args).await;
        assert_eq!(was_refused, refused, "{scope} {tool} {shown}: {text}");
    }
}
