use std::env;

use hmac::{Hmac, Mac};
use http::{header, HeaderMap, HeaderValue};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::context::RequestContext;

pub const COOKIE_NAME: &str = "nami_admin";
pub const COOKIE_MAX_AGE_SECONDS: u64 = 604_800;
pub const ADMIN_PAYLOAD: &str = "admin";

type HmacSha256 = Hmac<Sha256>;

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

/// Constant-time verification of a candidate passcode against `expected` (or `PASSCODE` env).
pub fn verify_passcode(candidate: &str, expected: Option<&str>) -> bool {
    let Some(expected_passcode) = resolve_secret(expected) else {
        return false;
    };
    let candidate_passcode = candidate.trim();
    if candidate_passcode.is_empty() {
        return false;
    }
    bool::from(
        candidate_passcode
            .as_bytes()
            .ct_eq(expected_passcode.as_bytes()),
    )
}

fn signature(payload: &str, secret: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(payload.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Create a signed admin cookie token `"admin.<hex-hmac-sha256>"`.
pub fn create_admin_token(secret: Option<&str>) -> Option<String> {
    let secret_value = resolve_secret(secret)?;
    Some(format!(
        "{ADMIN_PAYLOAD}.{}",
        signature(ADMIN_PAYLOAD, &secret_value)
    ))
}

/// Constant-time verification of an admin cookie token against `secret` (or `PASSCODE` env).
pub fn verify_admin_token(token: Option<&str>, secret: Option<&str>) -> bool {
    let Some(secret_value) = resolve_secret(secret) else {
        return false;
    };
    let Some(raw_token) = token.filter(|t| !t.is_empty()) else {
        return false;
    };
    let Some((payload, supplied_sig)) = raw_token.split_once('.') else {
        return false;
    };
    if payload != ADMIN_PAYLOAD {
        return false;
    }
    let expected_sig = signature(payload, &secret_value);
    bool::from(supplied_sig.as_bytes().ct_eq(expected_sig.as_bytes()))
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
    let token = extract_cookie(headers, COOKIE_NAME);
    let mode = if verify_admin_token(token.as_deref(), secret_override) {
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
        assert!(token.starts_with("admin."));
        assert_eq!(token.len(), "admin.".len() + 64);

        assert!(verify_admin_token(Some(&token), Some("secret-a")));
        assert!(!verify_admin_token(Some(&token), Some("secret-b")));
        assert!(!verify_admin_token(Some(&token), Some("")));
        assert!(!verify_admin_token(None, Some("secret-a")));
        assert!(!verify_admin_token(Some("admin"), Some("secret-a")));

        // Flip the final hex character to simulate tampering.
        let mut tampered = token.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == '0' { '1' } else { '0' });
        assert!(!verify_admin_token(Some(&tampered), Some("secret-a")));

        // Wrong payload prefix with matching signature must also fail.
        let wrong_payload = format!("visitor.{}", token.split_once('.').unwrap().1);
        assert!(!verify_admin_token(Some(&wrong_payload), Some("secret-a")));

        // Empty secret refuses to issue a token.
        assert!(create_admin_token(Some("")).is_none());
        assert!(create_admin_token(Some("   ")).is_none());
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
}
