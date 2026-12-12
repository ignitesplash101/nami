use std::collections::{HashMap, VecDeque};
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nami_core::errors::{NamiError, Result};

pub const RATE_LIMIT_EXCEEDED_DETAIL: &str = "Rate limit exceeded; slow down and retry shortly.";

/// Prune idle IP entries periodically so memory stays bounded under rotating source IPs
/// without risking O(N^2) mutex starvation when active distinct IPs exceed `PRUNE_SIZE_THRESHOLD`.
const PRUNE_EVERY_N_CHECKS: usize = 256;
const PRUNE_SIZE_THRESHOLD: usize = 1024;
const MIN_PRUNE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_TRACKED_KEYS: usize = 10_000;

/// Parsed slowapi-compatible rate-limit specification (`"<count>/<period>"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimitSpec {
    pub max_requests: usize,
    pub window_secs: u64,
}

impl RateLimitSpec {
    /// Parse slowapi syntax such as `"10/minute"`, `"5/minutes"`, `"1/second"`,
    /// `"100/hour"`, `"1000/day"`, or `"5/15 minutes"`.
    pub fn parse(spec: &str) -> Result<Self> {
        let trimmed = spec.trim();
        let Some((count_part, period_part)) = trimmed.split_once('/') else {
            return Err(NamiError::Config(format!(
                "Invalid rate limit spec '{spec}': expected '<count>/<period>'"
            )));
        };

        let max_requests = count_part.trim().parse::<usize>().map_err(|_| {
            NamiError::Config(format!(
                "Invalid rate limit count in '{spec}': expected positive integer"
            ))
        })?;
        if max_requests == 0 {
            return Err(NamiError::Config(format!(
                "Invalid rate limit count in '{spec}': must be greater than zero"
            )));
        }

        let period_tokens: Vec<&str> = period_part.split_whitespace().collect();
        let (multiplier, unit) = match period_tokens.as_slice() {
            [unit] => (1_u64, *unit),
            [mult, unit] => {
                let parsed_mult = mult.parse::<u64>().map_err(|_| {
                    NamiError::Config(format!("Invalid rate limit period multiplier in '{spec}'"))
                })?;
                if parsed_mult == 0 {
                    return Err(NamiError::Config(format!(
                        "Invalid rate limit period multiplier in '{spec}': must be > 0"
                    )));
                }
                (parsed_mult, *unit)
            }
            _ => {
                return Err(NamiError::Config(format!(
                    "Invalid rate limit period in '{spec}'"
                )));
            }
        };

        let unit_secs: u64 = match unit.to_ascii_lowercase().as_str() {
            "second" | "seconds" | "sec" | "secs" => 1,
            "minute" | "minutes" | "min" | "mins" => 60,
            "hour" | "hours" | "hr" | "hrs" => 3_600,
            "day" | "days" => 86_400,
            _ => {
                return Err(NamiError::Config(format!(
                    "Unknown rate limit period '{unit}' in '{spec}'"
                )));
            }
        };

        let window_secs = multiplier
            .checked_mul(unit_secs)
            .ok_or_else(|| NamiError::Config(format!("Rate limit window overflow in '{spec}'")))?;

        Ok(Self {
            max_requests,
            window_secs,
        })
    }
}

impl FromStr for RateLimitSpec {
    type Err = NamiError;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

#[derive(Debug, Default)]
struct BucketState {
    entries: HashMap<String, VecDeque<Instant>>,
    checks_since_prune: usize,
    last_pruned_at: Option<Instant>,
}

/// Per-instance in-memory sliding-window rate limiter keyed by trusted client IP.
#[derive(Debug)]
pub struct InMemoryRateLimiter {
    spec: RateLimitSpec,
    pub disabled: bool,
    state: Mutex<BucketState>,
}

impl InMemoryRateLimiter {
    pub fn new(spec: RateLimitSpec) -> Self {
        Self {
            spec,
            disabled: false,
            state: Mutex::new(BucketState::default()),
        }
    }

    pub fn with_disabled(spec: RateLimitSpec, disabled: bool) -> Self {
        Self {
            spec,
            disabled,
            state: Mutex::new(BucketState::default()),
        }
    }

    pub fn from_spec_str(spec: &str) -> Result<Self> {
        Ok(Self::new(RateLimitSpec::parse(spec)?))
    }

    pub fn spec(&self) -> RateLimitSpec {
        self.spec
    }

    /// Record a request for `ip` at the current instant, returning `NamiError::RateLimited`
    /// if the sliding window quota has been exhausted.
    pub fn check(&self, ip: &str) -> Result<()> {
        self.check_at(ip, Instant::now())
    }

    /// Deterministic clock-injected variant of [`Self::check`].
    pub fn check_at(&self, ip: &str, now: Instant) -> Result<()> {
        if self.disabled {
            return Ok(());
        }

        let window = Duration::from_secs(self.spec.window_secs);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.checks_since_prune += 1;

        let due_for_interval_prune = guard
            .last_pruned_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= MIN_PRUNE_INTERVAL);
        if guard.checks_since_prune >= PRUNE_EVERY_N_CHECKS
            || (guard.entries.len() > PRUNE_SIZE_THRESHOLD && due_for_interval_prune)
        {
            Self::prune_locked(&mut guard, now, window);
        }

        if !guard.entries.contains_key(ip) && guard.entries.len() >= MAX_TRACKED_KEYS {
            Self::prune_locked(&mut guard, now, window);
            if guard.entries.len() >= MAX_TRACKED_KEYS {
                // Hard ceiling reached under unique-IP flood: fail closed to protect 512 MiB RAM.
                return Err(NamiError::RateLimited(
                    RATE_LIMIT_EXCEEDED_DETAIL.to_string(),
                ));
            }
        }

        let queue = guard.entries.entry(ip.to_string()).or_default();
        while let Some(&front) = queue.front() {
            if now.saturating_duration_since(front) >= window {
                queue.pop_front();
            } else {
                break;
            }
        }

        if queue.len() >= self.spec.max_requests {
            return Err(NamiError::RateLimited(
                RATE_LIMIT_EXCEEDED_DETAIL.to_string(),
            ));
        }

        queue.push_back(now);
        Ok(())
    }

    /// Clear all recorded IP windows (useful in test harnesses).
    pub fn reset(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.entries.clear();
        guard.checks_since_prune = 0;
        guard.last_pruned_at = None;
    }

    /// Number of currently tracked IPs in memory (exposed for observability/tests).
    pub fn tracked_ip_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
    }

    fn prune_locked(state: &mut BucketState, now: Instant, window: Duration) {
        state.entries.retain(|_, queue| {
            while let Some(&front) = queue.front() {
                if now.saturating_duration_since(front) >= window {
                    queue.pop_front();
                } else {
                    break;
                }
            }
            !queue.is_empty()
        });
        if state.entries.capacity() > PRUNE_SIZE_THRESHOLD * 4
            && state.entries.len() < state.entries.capacity() / 4
        {
            state
                .entries
                .shrink_to(state.entries.len().max(PRUNE_SIZE_THRESHOLD));
        }
        state.checks_since_prune = 0;
        state.last_pruned_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_slowapi_rate_limit_specs() {
        assert_eq!(
            RateLimitSpec::parse("10/minute").unwrap(),
            RateLimitSpec {
                max_requests: 10,
                window_secs: 60
            }
        );
        assert_eq!(
            RateLimitSpec::parse("5/minutes").unwrap(),
            RateLimitSpec {
                max_requests: 5,
                window_secs: 60
            }
        );
        assert_eq!(
            RateLimitSpec::parse("3 / SECOND").unwrap(),
            RateLimitSpec {
                max_requests: 3,
                window_secs: 1
            }
        );
        assert_eq!(
            RateLimitSpec::parse("100/hours").unwrap(),
            RateLimitSpec {
                max_requests: 100,
                window_secs: 3600
            }
        );
        assert_eq!(
            RateLimitSpec::parse("500/day").unwrap(),
            RateLimitSpec {
                max_requests: 500,
                window_secs: 86400
            }
        );
        assert_eq!(
            RateLimitSpec::parse("5/15 minutes").unwrap(),
            RateLimitSpec {
                max_requests: 5,
                window_secs: 900
            }
        );
    }

    #[test]
    fn rejects_invalid_rate_limit_specs() {
        assert!(RateLimitSpec::parse("10").is_err());
        assert!(RateLimitSpec::parse("0/minute").is_err());
        assert!(RateLimitSpec::parse("-1/minute").is_err());
        assert!(RateLimitSpec::parse("5/century").is_err());
        assert!(RateLimitSpec::parse("5/0 minutes").is_err());
    }

    #[test]
    fn sliding_window_enforces_limit_and_recovers_after_window() {
        let limiter = InMemoryRateLimiter::from_spec_str("3/minute").unwrap();
        let t0 = Instant::now();

        assert!(limiter.check_at("9.9.9.9", t0).is_ok());
        assert!(limiter
            .check_at("9.9.9.9", t0 + Duration::from_secs(10))
            .is_ok());
        assert!(limiter
            .check_at("9.9.9.9", t0 + Duration::from_secs(20))
            .is_ok());

        let err = limiter
            .check_at("9.9.9.9", t0 + Duration::from_secs(30))
            .unwrap_err();
        match err {
            NamiError::RateLimited(msg) => assert_eq!(msg, RATE_LIMIT_EXCEEDED_DETAIL),
            other => panic!("expected RateLimited, got {other:?}"),
        }

        // Different IP has an independent bucket.
        assert!(limiter
            .check_at("8.8.8.8", t0 + Duration::from_secs(30))
            .is_ok());

        // Once t0 expires (>= 60s elapsed), one slot opens up again.
        assert!(limiter
            .check_at("9.9.9.9", t0 + Duration::from_secs(60))
            .is_ok());
        // Still at 3 within [t0+10, t0+60], so another immediately at t0+61 is rejected.
        assert!(limiter
            .check_at("9.9.9.9", t0 + Duration::from_secs(61))
            .is_err());
    }

    #[test]
    fn disabled_flag_bypasses_limiting() {
        let limiter =
            InMemoryRateLimiter::with_disabled(RateLimitSpec::parse("1/minute").unwrap(), true);
        for _ in 0..10 {
            assert!(limiter.check("1.2.3.4").is_ok());
        }
        assert_eq!(limiter.tracked_ip_count(), 0);
    }

    #[test]
    fn periodic_pruning_reclaims_expired_ips() {
        let limiter = InMemoryRateLimiter::from_spec_str("2/second").unwrap();
        let t0 = Instant::now();
        for i in 0..300 {
            limiter
                .check_at(&format!("203.0.114.{}", i % 250), t0)
                .unwrap();
        }
        assert!(limiter.tracked_ip_count() >= 200);

        // Advance past window and trigger periodic prune.
        let t1 = t0 + Duration::from_secs(5);
        for _ in 0..PRUNE_EVERY_N_CHECKS {
            let _ = limiter.check_at("8.8.8.8", t1);
        }
        assert_eq!(limiter.tracked_ip_count(), 1);
    }

    #[test]
    fn unique_ip_flood_hits_hard_ceiling_and_fails_closed() {
        let limiter = InMemoryRateLimiter::from_spec_str("2/minute").unwrap();
        let t0 = Instant::now();
        for i in 0..MAX_TRACKED_KEYS {
            let a = (i / 256) % 256;
            let b = i % 256;
            assert!(
                limiter.check_at(&format!("198.18.{a}.{b}"), t0).is_ok(),
                "slot {i} should succeed before ceiling"
            );
        }
        assert_eq!(limiter.tracked_ip_count(), MAX_TRACKED_KEYS);
        // Any brand-new IP beyond MAX_TRACKED_KEYS must fail closed instead of growing unbounded.
        let overflow = limiter.check_at("8.8.4.4", t0);
        assert!(matches!(overflow, Err(NamiError::RateLimited(_))));
        // Existing tracked IPs still retain their remaining quota.
        assert!(limiter.check_at("198.18.0.0", t0).is_ok());
    }
}
