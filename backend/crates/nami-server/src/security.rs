use std::collections::HashMap;
use std::env;
use std::sync::{Mutex, OnceLock};

use chrono::Utc;
use hmac::{Hmac, Mac};
use http::{header, HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::context::RequestContext;

pub const COOKIE_NAME: &str = "nami_admin";
pub const COOKIE_MAX_AGE_SECONDS: u64 = 604_800;
pub const ADMIN_PAYLOAD: &str = "admin";

type HmacSha256 = Hmac<Sha256>;

/// Strictly length-independent constant-time equality check over secrets: hashes both
/// inputs with SHA-256 so `subtle::ConstantTimeEq` always compares fixed 32-byte digests.
pub fn constant_time_secret_eq(candidate: &str, expected: &str) -> bool {
    let a = Sha256::digest(candidate.as_bytes());
    let b = Sha256::digest(expected.as_bytes());
    bool::from(a.as_slice().ct_eq(b.as_slice()))
}

/// Return the trimmed `PASSCODE` env var if set and non-empty.
pub fn configured_passcode() -> Option<String> {
    env::var("PASSCODE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_secret(secret: Option<&str>) -> Option<String> {
    match secret {
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        None => configured_passcode(),
    }
}

/// Constant-time, length-independent verification of a candidate passcode against
/// `expected` (or `PASSCODE` env).
pub fn verify_passcode(candidate: &str, expected: Option<&str>) -> bool {
    let Some(expected_passcode) = resolve_secret(expected) else {
        return false;
    };
    let candidate_passcode = candidate.trim();
    if candidate_passcode.is_empty() {
        return false;
    }
    constant_time_secret_eq(candidate_passcode, &expected_passcode)
}

fn signature(payload: &str, secret: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(payload.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Create a signed, server-expiring admin cookie token `"admin.<exp_unix>.<nonce>.<hex-hmac-sha256>"`
/// with a unique per-session random nonce so revoking one session never collides with another.
pub fn create_admin_token(secret: Option<&str>) -> Option<String> {
    let secret_value = resolve_secret(secret)?;
    let exp_unix = Utc::now().timestamp() + COOKIE_MAX_AGE_SECONDS as i64;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let signing_input = format!("{ADMIN_PAYLOAD}.{exp_unix}.{nonce}");
    Some(format!(
        "{signing_input}.{}",
        signature(&signing_input, &secret_value)
    ))
}

/// Deterministic helper for creating a signed admin cookie token with an explicit Unix expiry.
pub fn create_admin_token_with_exp(secret: Option<&str>, exp_unix: i64) -> Option<String> {
    let secret_value = resolve_secret(secret)?;
    let signing_input = format!("{ADMIN_PAYLOAD}.{exp_unix}");
    Some(format!(
        "{signing_input}.{}",
        signature(&signing_input, &secret_value)
    ))
}

/// Constant-time verification of a signed, non-expired admin cookie token against `secret`
/// (or `PASSCODE` env). Enforces server-side expiration so captured cookies cannot replay
/// indefinitely past `COOKIE_MAX_AGE_SECONDS`.
pub fn verify_admin_token(token: Option<&str>, secret: Option<&str>) -> bool {
    verify_admin_token_at(token, secret, Utc::now().timestamp())
}

/// Process-wide single-use TOTP step replay guard keyed by SHA-256(secret) -> last accepted 30s step.
/// Prevents replaying a captured 6-digit authenticator code within the 90-second skew window.
fn totp_replay_guard() -> &'static Mutex<HashMap<String, u64>> {
    static GUARD: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    GUARD.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Verify a TOTP code and atomically claim its 30s time step so the same code cannot be replayed.
pub fn verify_and_claim_totp_code(secret_b32: &str, submitted_code: &str, now_unix: u64) -> bool {
    let Some(step) =
        nami_core::security::verify_totp_code_with_step(secret_b32, submitted_code, now_unix, 1)
    else {
        return false;
    };
    let secret_fp = hex::encode(Sha256::digest(secret_b32.trim().as_bytes()));
    let mut guard = totp_replay_guard()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.len() > 256 && !guard.contains_key(&secret_fp) {
        guard.clear();
    }
    if let Some(&last_step) = guard.get(&secret_fp) {
        if step <= last_step {
            return false;
        }
    }
    guard.insert(secret_fp, step);
    true
}

/// Bounded in-memory set of explicitly revoked admin cookie digests (`POST /api/auth/lock`)
/// mapping `sha256(token) -> exp_unix`.
fn revoked_cookie_digests() -> &'static Mutex<HashMap<String, i64>> {
    static REVOKED: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    REVOKED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Immediately revoke a signed admin cookie token server-side so a copied cookie cannot be reused
/// after `POST /api/auth/lock`.
pub fn revoke_admin_token(token: &str) {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return;
    }
    let exp_unix = trimmed
        .split('.')
        .nth(1)
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_else(|| Utc::now().timestamp() + COOKIE_MAX_AGE_SECONDS as i64);
    let now = Utc::now().timestamp();
    let digest = hex::encode(Sha256::digest(trimmed.as_bytes()));
    let mut guard = revoked_cookie_digests()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if guard.len() >= 1024 {
        guard.retain(|_, &mut exp| exp > now);
        if guard.len() >= 1024 {
            if let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, exp)| **exp)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }
    }
    guard.insert(digest, exp_unix);
}

fn is_admin_token_revoked(token: &str, now_unix: i64) -> bool {
    let digest = hex::encode(Sha256::digest(token.as_bytes()));
    let guard = revoked_cookie_digests()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard
        .get(&digest)
        .is_some_and(|&exp_unix| exp_unix >= now_unix)
}

/// Verify an admin cookie token against either the primary secret or an optional previous secret
/// (`PASSCODE_PREVIOUS`) for zero-downtime secret rotation.
pub fn verify_admin_token_with_fallback(
    token: Option<&str>,
    primary_secret: Option<&str>,
    previous_secret: Option<&str>,
) -> bool {
    let now = Utc::now().timestamp();
    if verify_admin_token_at(token, primary_secret, now) {
        return true;
    }
    if let Some(prev) = previous_secret.map(str::trim).filter(|s| !s.is_empty()) {
        return verify_admin_token_at(token, Some(prev), now);
    }
    false
}

pub fn verify_admin_token_at(token: Option<&str>, secret: Option<&str>, now_unix: i64) -> bool {
    let Some(secret_value) = resolve_secret(secret) else {
        return false;
    };
    let Some(raw_token) = token.filter(|t| !t.is_empty()) else {
        return false;
    };
    if is_admin_token_revoked(raw_token, now_unix) {
        return false;
    }
    let parts: Vec<&str> = raw_token.split('.').collect();
    let (payload, exp_str, signing_input, supplied_sig) = match parts.as_slice() {
        [payload, exp_str, sig] => (*payload, *exp_str, format!("{payload}.{exp_str}"), *sig),
        [payload, exp_str, nonce, sig] if !nonce.is_empty() => (
            *payload,
            *exp_str,
            format!("{payload}.{exp_str}.{nonce}"),
            *sig,
        ),
        _ => return false,
    };
    if payload != ADMIN_PAYLOAD || supplied_sig.is_empty() {
        return false;
    }
    let Ok(exp_unix) = exp_str.parse::<i64>() else {
        return false;
    };
    if now_unix > exp_unix {
        return false;
    }
    let expected_sig = signature(&signing_input, &secret_value);
    constant_time_secret_eq(supplied_sig, &expected_sig)
}

/// Defense-in-depth CSRF check for cookie-authenticated state-changing `/api/*` requests.
/// Rejects browser requests with `Sec-Fetch-Site: cross-site` / `same-site` or a mismatched
/// `Origin` header, while allowing same-origin browser calls and non-browser API clients.
pub fn verify_same_origin_csrf(
    headers: &HeaderMap,
    expected_origin: &str,
    allowed_origins: &[String],
) -> std::result::Result<(), &'static str> {
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        let val = sfs.trim().to_ascii_lowercase();
        if !val.is_empty() && val != "same-origin" && val != "none" {
            // Allow explicitly configured CORS origins if Origin matches one.
            let origin_allowed = headers
                .get(header::ORIGIN)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .is_some_and(|orig| {
                    allowed_origins
                        .iter()
                        .any(|a| a.trim().eq_ignore_ascii_case(orig))
                });
            if !origin_allowed {
                return Err("Cross-site state-changing request rejected.");
            }
        }
    }

    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let orig = origin.trim().trim_end_matches('/');
        if orig.is_empty() || orig.eq_ignore_ascii_case("null") {
            return Err("Invalid request Origin header.");
        }
        let expected = expected_origin.trim().trim_end_matches('/');
        let matches_expected = orig.eq_ignore_ascii_case(expected);
        let matches_allowed = allowed_origins
            .iter()
            .any(|a| a.trim().trim_end_matches('/').eq_ignore_ascii_case(orig));
        if !matches_expected && !matches_allowed {
            return Err("Cross-origin state-changing request rejected.");
        }
    }
    Ok(())
}

/// Extract a named cookie from one or more `Cookie` request headers.
pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for raw_header in headers.get_all(header::COOKIE) {
        let Ok(header_str) = raw_header.to_str() else {
            continue;
        };
        for pair in header_str.split(';') {
            let trimmed = pair.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            if k.trim() == name {
                let val = v.trim();
                let unquoted = val
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(val);
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

/// Resolve `"admin"` or `"visitor"` for the request and tag `RequestContext` when present.
pub fn access_mode_for_request(
    headers: &HeaderMap,
    ctx: Option<&RequestContext>,
    secret_override: Option<&str>,
) -> &'static str {
    access_mode_for_request_with_fallback(headers, ctx, secret_override, None)
}

pub fn access_mode_for_request_with_fallback(
    headers: &HeaderMap,
    ctx: Option<&RequestContext>,
    secret_override: Option<&str>,
    previous_secret: Option<&str>,
) -> &'static str {
    let token = extract_cookie(headers, COOKIE_NAME);
    let mode =
        if verify_admin_token_with_fallback(token.as_deref(), secret_override, previous_secret) {
            "admin"
        } else {
            "visitor"
        };
    if let Some(request_ctx) = ctx {
        request_ctx.tag_access_mode(mode);
    }
    mode
}

/// Build the `Set-Cookie` header value granting an HTTP-only signed admin session.
pub fn build_set_admin_cookie_header(
    is_https: bool,
    is_prod: bool,
    secret_override: Option<&str>,
) -> Option<HeaderValue> {
    let token = create_admin_token(secret_override)?;
    let secure_suffix = if is_https || is_prod { "; Secure" } else { "" };
    let header = format!(
        "{COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={COOKIE_MAX_AGE_SECONDS}{secure_suffix}"
    );
    HeaderValue::from_str(&header).ok()
}

/// Build the `Set-Cookie` header value expiring the admin cookie immediately (`Max-Age=0`).
pub fn build_clear_admin_cookie_header(is_https: bool, is_prod: bool) -> HeaderValue {
    let secure_suffix = if is_https || is_prod { "; Secure" } else { "" };
    let header =
        format!("{COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{secure_suffix}");
    HeaderValue::from_str(&header).expect("clear-cookie header contains valid ASCII")
}

pub fn can_use_custom_portfolio(mode: &str) -> bool {
    mode == "admin"
}

pub fn can_use_free_text_scenario(mode: &str) -> bool {
    mode == "admin"
}

pub fn can_use_narrative_decomposition(mode: &str) -> bool {
    mode == "admin"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_passcode_accepts_trimmed_match_and_rejects_empty_or_wrong() {
        assert!(verify_passcode(
            "correct horse battery staple",
            Some("correct horse battery staple")
        ));
        assert!(verify_passcode("  secret  ", Some("secret")));
        assert!(!verify_passcode("wrong", Some("secret")));
        assert!(!verify_passcode("", Some("secret")));
        assert!(!verify_passcode("   ", Some("secret")));
        assert!(!verify_passcode("secret", Some("")));
        assert!(!verify_passcode("secret", Some("   ")));
    }

    #[test]
    fn admin_token_create_verify_and_tamper_rejection() {
        let token = create_admin_token(Some("secret-a")).expect("token generated");
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], "admin");
        let exp: i64 = parts[1].parse().expect("numeric expiry");
        assert!(exp > 0);
        assert_eq!(parts[2].len(), 32);
        assert_eq!(parts[3].len(), 64);

        // Consecutive tokens minted in the same second get distinct nonces.
        let token2 = create_admin_token(Some("secret-a")).expect("second token");
        assert_ne!(token, token2);

        assert!(verify_admin_token(Some(&token), Some("secret-a")));
        assert!(!verify_admin_token(Some(&token), Some("secret-b")));
        assert!(!verify_admin_token(Some(&token), Some("")));
        assert!(!verify_admin_token(None, Some("secret-a")));
        assert!(!verify_admin_token(Some("admin"), Some("secret-a")));
        // Legacy non-expiring 2-part format must be rejected.
        assert!(!verify_admin_token(
            Some(&format!("admin.{}", parts[3])),
            Some("secret-a")
        ));

        // Server-side expiry enforcement & legacy 3-part token compatibility.
        let past_token =
            create_admin_token_with_exp(Some("secret-a"), 1_700_000_000).expect("token");
        assert_eq!(past_token.split('.').count(), 3);
        assert!(verify_admin_token_at(
            Some(&past_token),
            Some("secret-a"),
            1_700_000_000
        ));
        assert!(!verify_admin_token_at(
            Some(&past_token),
            Some("secret-a"),
            1_700_000_001
        ));

        // Flip the final hex character to simulate tampering.
        let mut tampered = token.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == '0' { '1' } else { '0' });
        assert!(!verify_admin_token(Some(&tampered), Some("secret-a")));

        // Tampering with expiry or nonce invalidates the signature.
        let extended_exp = format!("admin.{}.{}.{}", exp + 60, parts[2], parts[3]);
        assert!(!verify_admin_token(Some(&extended_exp), Some("secret-a")));

        // Wrong payload prefix with matching signature must also fail.
        let wrong_payload = format!("visitor.{}.{}.{}", parts[1], parts[2], parts[3]);
        assert!(!verify_admin_token(Some(&wrong_payload), Some("secret-a")));

        // Empty secret refuses to issue a token.
        assert!(create_admin_token(Some("")).is_none());
        assert!(create_admin_token(Some("   ")).is_none());
    }

    #[test]
    fn constant_time_secret_eq_and_same_origin_csrf_guards() {
        assert!(constant_time_secret_eq("abc", "abc"));
        assert!(!constant_time_secret_eq("abc", "abcd"));
        assert!(!constant_time_secret_eq("", "a"));

        let expected = "https://nami.example.com";
        let allowed: Vec<String> = vec!["https://allowed.example.com".to_string()];

        let mut headers = HeaderMap::new();
        // Non-browser client without Fetch/Origin headers is allowed.
        assert!(verify_same_origin_csrf(&headers, expected, &allowed).is_ok());

        // Same-origin browser fetch is allowed.
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        assert!(verify_same_origin_csrf(&headers, expected, &allowed).is_ok());

        // Cross-site fetch without allowed origin is rejected.
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(verify_same_origin_csrf(&headers, expected, &allowed).is_err());

        // Foreign Origin is rejected even if Sec-Fetch-Site is absent.
        headers.remove("sec-fetch-site");
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example.com"),
        );
        assert!(verify_same_origin_csrf(&headers, expected, &allowed).is_err());

        // Matching expected Origin is allowed.
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://nami.example.com"),
        );
        assert!(verify_same_origin_csrf(&headers, expected, &allowed).is_ok());

        // Explicitly allowlisted CORS Origin is allowed even on cross-site fetch.
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://allowed.example.com"),
        );
        assert!(verify_same_origin_csrf(&headers, expected, &allowed).is_ok());
    }

    #[test]
    fn extract_cookie_handles_multiple_cookies_quotes_and_multi_headers() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("theme=dark; foo=bar"),
        );
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("nami_admin=\"admin.deadbeef\"; extra=1"),
        );

        assert_eq!(extract_cookie(&headers, "theme").as_deref(), Some("dark"));
        assert_eq!(
            extract_cookie(&headers, COOKIE_NAME).as_deref(),
            Some("admin.deadbeef")
        );
        assert_eq!(extract_cookie(&headers, "missing"), None);
    }

    #[test]
    fn access_mode_for_request_tags_context() {
        let secret = "top-secret";
        let token = create_admin_token(Some(secret)).unwrap();

        let mut admin_headers = HeaderMap::new();
        admin_headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{COOKIE_NAME}={token}")).unwrap(),
        );
        let admin_ctx = RequestContext::new("r1".to_string(), "1.1.1.1".to_string());
        assert_eq!(
            access_mode_for_request(&admin_headers, Some(&admin_ctx), Some(secret)),
            "admin"
        );
        assert_eq!(
            admin_ctx.snapshot_tags().access_mode.as_deref(),
            Some("admin")
        );

        let visitor_headers = HeaderMap::new();
        let visitor_ctx = RequestContext::new("r2".to_string(), "1.1.1.1".to_string());
        assert_eq!(
            access_mode_for_request(&visitor_headers, Some(&visitor_ctx), Some(secret)),
            "visitor"
        );
        assert_eq!(
            visitor_ctx.snapshot_tags().access_mode.as_deref(),
            Some("visitor")
        );
    }

    #[test]
    fn set_and_clear_cookie_headers_respect_secure_flags() {
        let dev_http = build_set_admin_cookie_header(false, false, Some("pw"))
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(dev_http.starts_with("nami_admin=admin."));
        assert!(dev_http.contains("HttpOnly"));
        assert!(dev_http.contains("SameSite=Lax"));
        assert!(dev_http.contains("Path=/"));
        assert!(dev_http.contains("Max-Age=604800"));
        assert!(!dev_http.contains("Secure"));

        let prod_http = build_set_admin_cookie_header(false, true, Some("pw"))
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(prod_http.ends_with("; Secure"));

        let dev_https = build_set_admin_cookie_header(true, false, Some("pw"))
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(dev_https.ends_with("; Secure"));

        assert!(build_set_admin_cookie_header(true, true, Some("")).is_none());

        let cleared_dev = build_clear_admin_cookie_header(false, false);
        assert_eq!(
            cleared_dev.to_str().unwrap(),
            "nami_admin=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0"
        );

        let cleared_prod = build_clear_admin_cookie_header(false, true);
        assert_eq!(
            cleared_prod.to_str().unwrap(),
            "nami_admin=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0; Secure"
        );
    }

    #[test]
    fn permission_helpers_gate_visitor_vs_admin() {
        assert!(!can_use_custom_portfolio("visitor"));
        assert!(!can_use_free_text_scenario("visitor"));
        assert!(!can_use_narrative_decomposition("visitor"));
        assert!(can_use_custom_portfolio("admin"));
        assert!(can_use_free_text_scenario("admin"));
        assert!(can_use_narrative_decomposition("admin"));
    }

    #[test]
    fn admin_cookie_revocation_and_passcode_rotation_work() {
        let old_pw = "old-passcode-alpha";
        let new_pw = "new-passcode-beta";
        let old_tok = create_admin_token(Some(old_pw)).unwrap();
        assert!(verify_admin_token_with_fallback(
            Some(&old_tok),
            Some(new_pw),
            Some(old_pw)
        ));
        assert!(!verify_admin_token_with_fallback(
            Some(&old_tok),
            Some(new_pw),
            None
        ));

        let fresh_tok = create_admin_token(Some(new_pw)).unwrap();
        assert!(verify_admin_token(Some(&fresh_tok), Some(new_pw)));
        revoke_admin_token(&fresh_tok);
        assert!(!verify_admin_token(Some(&fresh_tok), Some(new_pw)));
    }

    #[test]
    fn totp_single_use_replay_guard_rejects_reuse_in_same_window() {
        let secret = "JBSWY3DPEHPK3PXP";
        let secret_bytes = nami_core::security::decode_base32(secret).unwrap();
        let now_unix = 1_700_000_000u64;
        let code = nami_core::security::compute_totp_code(&secret_bytes, now_unix, 30).unwrap();
        assert!(verify_and_claim_totp_code(secret, &code, now_unix));
        assert!(
            !verify_and_claim_totp_code(secret, &code, now_unix),
            "reusing the same TOTP code within the same step window must fail closed"
        );
    }
}
