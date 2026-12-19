//! Administrative MFA (RFC 6238 TOTP) and granular OAuth 2.1 / MCP permission scopes.

use hmac::{Hmac, Mac};
use sha1::Sha1;
use subtle::ConstantTimeEq;

type HmacSha1 = Hmac<Sha1>;

/// Legacy full-privilege admin scope (preserved as default for existing MCP client compatibility).
pub const OAUTH_SCOPE_ADMIN: &str = "nami:admin";

/// Granular MCP & API scopes.
pub const SCOPE_PORTFOLIO_READ: &str = "portfolio:read";
pub const SCOPE_PORTFOLIO_WRITE: &str = "portfolio:write";
pub const SCOPE_PORTFOLIO_ADMIN: &str = "portfolio:admin";
pub const SCOPE_MARKET_READ: &str = "market:read";
pub const SCOPE_ANALYTICS_RUN: &str = "analytics:run";
pub const SCOPE_OPTIMIZE_RUN: &str = "optimize:run";
pub const SCOPE_SCENARIO_RUN: &str = "scenario:run";
pub const SCOPE_REPORTS_READ: &str = "reports:read";
pub const SCOPE_OPS_ADMIN: &str = "ops:admin";

pub const ALL_SUPPORTED_SCOPES: [&str; 10] = [
    OAUTH_SCOPE_ADMIN,
    SCOPE_PORTFOLIO_READ,
    SCOPE_PORTFOLIO_WRITE,
    SCOPE_PORTFOLIO_ADMIN,
    SCOPE_MARKET_READ,
    SCOPE_ANALYTICS_RUN,
    SCOPE_OPTIMIZE_RUN,
    SCOPE_SCENARIO_RUN,
    SCOPE_REPORTS_READ,
    SCOPE_OPS_ADMIN,
];

/// Validate and canonicalize a space-delimited OAuth scope string.
/// Empty or omitted scope defaults to `nami:admin` for backward compatibility.
pub fn normalize_and_validate_scopes(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(OAUTH_SCOPE_ADMIN.to_string());
    }
    let mut accepted: Vec<&str> = Vec::new();
    for token in trimmed.split_whitespace() {
        if !ALL_SUPPORTED_SCOPES.contains(&token) {
            return Err(format!("Unsupported scope '{token}'."));
        }
        if !accepted.contains(&token) {
            accepted.push(token);
        }
    }
    if accepted.is_empty() {
        return Ok(OAUTH_SCOPE_ADMIN.to_string());
    }
    Ok(accepted.join(" "))
}

/// Return true if `granted_scope` (space-delimited) satisfies `required_scope`.
///
/// `nami:admin` is the full superset (keeping existing OAuth tokens and remote MCP connectors
/// 100% compatible). `portfolio:admin` implies `portfolio:write` and `portfolio:read`;
/// `portfolio:write` implies `portfolio:read`.
pub fn scope_grants(granted_scope: &str, required_scope: &str) -> bool {
    let tokens: Vec<&str> = granted_scope.split_whitespace().collect();
    if tokens.contains(&OAUTH_SCOPE_ADMIN) || tokens.contains(&required_scope) {
        return true;
    }
    match required_scope {
        SCOPE_PORTFOLIO_READ => {
            tokens.contains(&SCOPE_PORTFOLIO_WRITE) || tokens.contains(&SCOPE_PORTFOLIO_ADMIN)
        }
        SCOPE_PORTFOLIO_WRITE => tokens.contains(&SCOPE_PORTFOLIO_ADMIN),
        _ => false,
    }
}

/// Decode an RFC 4648 Base32 secret (case-insensitive, ignoring spaces and `=` padding).
pub fn decode_base32(input: &str) -> Option<Vec<u8>> {
    let mut buffer: u32 = 0;
    let mut bits_left: u8 = 0;
    let mut out = Vec::new();

    for ch in input.bytes() {
        if matches!(ch, b' ' | b'-' | b'\t' | b'\r' | b'\n' | b'=') {
            continue;
        }
        let val = match ch.to_ascii_uppercase() {
            b'A'..=b'Z' => ch.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => (ch - b'2') + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(val);
        bits_left += 5;
        if bits_left >= 8 {
            bits_left -= 8;
            out.push(((buffer >> bits_left) & 0xff) as u8);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Compute a 6-digit RFC 6238 TOTP code (HMAC-SHA1, 30s period) for a given Unix timestamp.
pub fn compute_totp_code(secret_bytes: &[u8], unix_secs: u64, period_secs: u64) -> Option<String> {
    if secret_bytes.is_empty() || period_secs == 0 {
        return None;
    }
    let counter = unix_secs / period_secs;
    let mut mac = HmacSha1::new_from_slice(secret_bytes).ok()?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    let binary = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    let otp = binary % 1_000_000;
    Some(format!("{otp:06}"))
}

/// Constant-time verification of a 6-digit RFC 6238 TOTP code allowing `±skew_steps` (30s steps),
/// returning `Some(matched_step)` so callers can enforce single-use replay protection.
pub fn verify_totp_code_with_step(
    secret_b32: &str,
    submitted_code: &str,
    now_unix: u64,
    skew_steps: u64,
) -> Option<u64> {
    let cleaned: String = submitted_code
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != '-')
        .collect();
    if cleaned.len() != 6 || !cleaned.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secret_bytes = decode_base32(secret_b32)?;
    let period = 30_u64;
    let base_step = now_unix / period;
    let start_step = base_step.saturating_sub(skew_steps);
    let end_step = base_step.saturating_add(skew_steps);

    let mut matched_step: Option<u64> = None;
    for step in start_step..=end_step {
        if let Some(expected) =
            compute_totp_code(&secret_bytes, step.saturating_mul(period), period)
        {
            if bool::from(expected.as_bytes().ct_eq(cleaned.as_bytes())) {
                matched_step = Some(step);
            }
        }
    }
    matched_step
}

/// Constant-time verification of a 6-digit RFC 6238 TOTP code allowing `±skew_steps` (30s steps).
pub fn verify_totp_code(
    secret_b32: &str,
    submitted_code: &str,
    now_unix: u64,
    skew_steps: u64,
) -> bool {
    verify_totp_code_with_step(secret_b32, submitted_code, now_unix, skew_steps).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_base32_and_rfc6238_sha1_totp_vectors() {
        // RFC 6238 SHA-1 test seed "12345678901234567890" in Base32
        let secret_b32 = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        let decoded = decode_base32(secret_b32).unwrap();
        assert_eq!(decoded, b"12345678901234567890");
        // At t = 59s, RFC 6238 Appendix B 8-digit SHA-1 value is 94287082 -> 6-digit is 287082.
        assert_eq!(
            compute_totp_code(&decoded, 59, 30).as_deref(),
            Some("287082")
        );
        assert!(verify_totp_code(secret_b32, "287082", 59, 1));
        assert!(verify_totp_code(secret_b32, "287 082", 89, 1));
        assert!(!verify_totp_code(secret_b32, "000000", 59, 1));
        assert!(!verify_totp_code(secret_b32, "28708", 59, 1));
    }

    #[test]
    fn scope_normalization_and_hierarchy() {
        assert_eq!(normalize_and_validate_scopes("").unwrap(), "nami:admin");
        assert_eq!(
            normalize_and_validate_scopes("portfolio:read analytics:run portfolio:read").unwrap(),
            "portfolio:read analytics:run"
        );
        assert!(normalize_and_validate_scopes("unknown:scope").is_err());

        assert!(scope_grants("nami:admin", SCOPE_OPTIMIZE_RUN));
        assert!(scope_grants("portfolio:admin", SCOPE_PORTFOLIO_WRITE));
        assert!(scope_grants("portfolio:admin", SCOPE_PORTFOLIO_READ));
        assert!(scope_grants("portfolio:write", SCOPE_PORTFOLIO_READ));
        assert!(!scope_grants("portfolio:read", SCOPE_PORTFOLIO_WRITE));
        assert!(!scope_grants("portfolio:read", SCOPE_OPTIMIZE_RUN));
    }
}
