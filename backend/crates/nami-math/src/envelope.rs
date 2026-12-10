use indexmap::IndexMap;

use nami_core::matrix::{EnvelopeRow, EventReturnsMatrix, FactorEnvelope};

/// Hyndman-Fan Type-7 linear interpolation quantile on an already-sorted non-empty slice
/// of finite values (identical to `pandas.Series.quantile(q)` / `numpy.quantile(q, "linear")`).
pub fn linear_quantile(sorted: &[f64], q: f64) -> Option<f64> {
    if sorted.is_empty() || !(0.0..=1.0).contains(&q) {
        return None;
    }
    if sorted.len() == 1 {
        return Some(sorted[0]);
    }
    let pos = q * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - lo as f64;
    Some(sorted[lo] + frac * (sorted[hi] - sorted[lo]))
}

/// Aggregate an `events x factors` return matrix into a per-factor empirical envelope
/// (`mean`, `p10`, `p90`, `count`) using NaN-skipping mean and Hyndman-Fan Type-7 quantiles.
pub fn compute_envelope_from_matrix(matrix: &EventReturnsMatrix) -> FactorEnvelope {
    let mut envelope = FactorEnvelope::with_capacity(matrix.factors.len());

    for (fi, factor) in matrix.factors.iter().enumerate() {
        let mut vals: Vec<f64> = matrix
            .rows
            .iter()
            .map(|r| r[fi])
            .filter(|v| v.is_finite())
            .collect();
        let count = vals.len();
        if count == 0 {
            envelope.insert(
                factor.clone(),
                EnvelopeRow {
                    mean: None,
                    p10: None,
                    p90: None,
                    count: 0,
                },
            );
        } else {
            let mean = vals.iter().sum::<f64>() / count as f64;
            vals.sort_by(|a, b| a.total_cmp(b));
            let p10 = linear_quantile(&vals, 0.10);
            let p90 = linear_quantile(&vals, 0.90);
            envelope.insert(
                factor.clone(),
                EnvelopeRow {
                    mean: Some(mean),
                    p10,
                    p90,
                    count,
                },
            );
        }
    }

    envelope
}

/// Convert a `FactorEnvelope` into the canonical JSON-safe map stored in `ScenarioResult.factor_envelope`
/// (`0.0` for `mean`/`p10`/`p90` when `count == 0`, exact keys `mean`, `p10`, `p90`, `count`).
pub fn envelope_to_map(envelope: &FactorEnvelope) -> IndexMap<String, IndexMap<String, f64>> {
    let mut out = IndexMap::with_capacity(envelope.len());
    for (name, row) in envelope {
        let mut inner = IndexMap::with_capacity(4);
        let has_data = row.count > 0;
        inner.insert(
            "mean".to_string(),
            if has_data {
                row.mean.filter(|v| v.is_finite()).unwrap_or(0.0)
            } else {
                0.0
            },
        );
        inner.insert(
            "p10".to_string(),
            if has_data {
                row.p10.filter(|v| v.is_finite()).unwrap_or(0.0)
            } else {
                0.0
            },
        );
        inner.insert(
            "p90".to_string(),
            if has_data {
                row.p90.filter(|v| v.is_finite()).unwrap_or(0.0)
            } else {
                0.0
            },
        );
        inner.insert("count".to_string(), row.count as f64);
        out.insert(name.clone(), inner);
    }
    out
}

/// Reconstruct a `FactorEnvelope` from the canonical `ScenarioResult.factor_envelope` map.
pub fn envelope_from_map(map: &IndexMap<String, IndexMap<String, f64>>) -> FactorEnvelope {
    let mut out = FactorEnvelope::with_capacity(map.len());
    for (name, inner) in map {
        let count = inner
            .get("count")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|c| c.round() as usize)
            .unwrap_or(0);
        let (mean, p10, p90) = if count > 0 {
            (
                inner.get("mean").copied().filter(|v| v.is_finite()),
                inner.get("p10").copied().filter(|v| v.is_finite()),
                inner.get("p90").copied().filter(|v| v.is_finite()),
            )
        } else {
            (None, None, None)
        };
        out.insert(
            name.clone(),
            EnvelopeRow {
                mean,
                p10,
                p90,
                count,
            },
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_type7_quantiles_and_nan_skipping() {
        // Values for SPY: [-0.30, -0.20, -0.10, 0.00]
        // pos(0.10) = 0.3 -> -0.30 + 0.3 * 0.10 = -0.27
        // pos(0.90) = 2.7 -> -0.10 + 0.7 * 0.10 = -0.03
        // XLC: all NaN -> count = 0
        let matrix = EventReturnsMatrix {
            event_ids: vec!["e1".into(), "e2".into(), "e3".into(), "e4".into()],
            factors: vec!["SPY".into(), "XLC".into(), "GLD".into()],
            rows: vec![
                vec![-0.10, f64::NAN, 0.05],
                vec![-0.30, f64::NAN, f64::NAN],
                vec![0.00, f64::NAN, 0.15],
                vec![-0.20, f64::NAN, f64::NAN],
            ],
        };

        let env = compute_envelope_from_matrix(&matrix);
        assert_eq!(env["SPY"].count, 4);
        assert!((env["SPY"].mean.unwrap() - (-0.15)).abs() < 1e-12);
        assert!((env["SPY"].p10.unwrap() - (-0.27)).abs() < 1e-12);
        assert!((env["SPY"].p90.unwrap() - (-0.03)).abs() < 1e-12);

        assert_eq!(env["XLC"].count, 0);
        assert!(env["XLC"].mean.is_none());
        assert!(env["XLC"].p10.is_none());
        assert!(env["XLC"].p90.is_none());

        // GLD has 2 values: [0.05, 0.15] -> p10 = 0.06, p90 = 0.14
        assert_eq!(env["GLD"].count, 2);
        assert!((env["GLD"].p10.unwrap() - 0.06).abs() < 1e-12);
        assert!((env["GLD"].p90.unwrap() - 0.14).abs() < 1e-12);

        let map = envelope_to_map(&env);
        assert_eq!(map["XLC"]["mean"], 0.0);
        assert_eq!(map["XLC"]["p10"], 0.0);
        assert_eq!(map["XLC"]["p90"], 0.0);
        assert_eq!(map["XLC"]["count"], 0.0);
        assert_eq!(
            map["SPY"].keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["mean", "p10", "p90", "count"]
        );

        let round_trip = envelope_from_map(&map);
        assert_eq!(round_trip, env);
    }
}
