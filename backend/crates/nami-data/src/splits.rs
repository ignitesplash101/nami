//! Share-split handling for quantities written down on an earlier date.
//!
//! The provider restates every historical close for later splits, so a close only prices
//! today's share count. A quantity recorded before a split has to be multiplied by the split
//! ratio first, which is done only when its basis is known.

use chrono::NaiveDate;

use nami_core::errors::{NamiError, Result};
use nami_core::schemas::PortfolioSnapshotRecord;
use nami_core::traits::{MarketDataProvider, SplitEvent};
use nami_core::wealth::PositionRecord;

use crate::valuation::needs_market_price;

/// `corporate_action_basis` of quantities counted in the shares that existed on the as-of date.
pub const UNADJUSTED_AS_OF_DATE: &str = "unadjusted_as_of_date";

pub(crate) fn describe_split(split: &SplitEvent) -> String {
    format!(
        "a {}-for-{} split on {}",
        split.numerator, split.denominator, split.date
    )
}

/// Date from which a snapshot's quantities need checking for later splits, or `None` when they
/// are stated in as-of-date shares and [`restate_for_splits`] applies instead.
pub fn units_recorded_on(snapshot: &PortfolioSnapshotRecord) -> Option<NaiveDate> {
    match snapshot.corporate_action_basis.as_deref() {
        Some(UNADJUSTED_AS_OF_DATE) => None,
        // "Current" shares are those of the day the snapshot was saved.
        Some("split_adjusted_current" | "split_adjusted" | "total_return_adjusted") => {
            Some(snapshot.created_at.date_naive())
        }
        _ => Some(snapshot.as_of_date),
    }
}

/// Restate market-priced share counts held on `counted_on` into today's shares, moving per-share
/// prices inversely so cost basis is unchanged. Returns one note per restated position; fails
/// closed when a ticker's splits cannot be looked up.
pub async fn restate_for_splits(
    positions: &mut [PositionRecord],
    counted_on: NaiveDate,
    market: &dyn MarketDataProvider,
) -> Result<Vec<String>> {
    let ticker_of = |pos: &PositionRecord| pos.ticker.trim().to_ascii_uppercase();
    let tickers: Vec<String> = positions
        .iter()
        .filter(|p| needs_market_price(p))
        .map(ticker_of)
        .collect();
    if tickers.is_empty() {
        return Ok(Vec::new());
    }
    let splits = market.fetch_splits(&tickers, counted_on).await;

    let mut notes = Vec::new();
    for pos in positions.iter_mut().filter(|p| needs_market_price(p)) {
        let ticker = ticker_of(pos);
        let later = splits.get(&ticker).ok_or_else(|| {
            NamiError::MarkingUnavailable(format!(
                "Splits of {ticker} since {counted_on} could not be looked up, so units recorded on that date cannot be valued."
            ))
        })?;
        if later.is_empty() {
            continue;
        }
        let factor: f64 = later.iter().map(SplitEvent::ratio).product();
        let recorded = pos.quantity;
        pos.quantity *= factor;
        pos.avg_acquisition_price = pos.avg_acquisition_price.map(|p| p / factor);
        for lot in &mut pos.tax_lots {
            lot.quantity *= factor;
            lot.acquisition_price = lot.acquisition_price.map(|p| p / factor);
        }
        notes.push(format!(
            "{ticker}: {recorded} units recorded on {counted_on} count as {} after {}.",
            pos.quantity,
            later
                .iter()
                .map(describe_split)
                .collect::<Vec<_>>()
                .join(" and ")
        ));
    }
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_market::{day, FactsMarket};
    use chrono::Utc;
    use nami_core::schemas::PortfolioHoldingsMode;

    fn shares(ticker: &str, quantity: f64) -> PositionRecord {
        PositionRecord::from_legacy_entry(
            "pf",
            ticker,
            quantity,
            PortfolioHoldingsMode::Shares,
            None,
            None,
            Utc::now(),
        )
    }

    #[tokio::test]
    async fn as_of_date_shares_are_multiplied_by_later_splits_at_unchanged_cost() {
        let market = FactsMarket::default()
            .with_split("NVDA", "2021-07-20", 4.0, 1.0)
            .with_split("NVDA", "2024-06-10", 10.0, 1.0)
            .with_split("GE", "2021-08-02", 1.0, 8.0);
        // (ticker, counted on, units held then, units today)
        for (ticker, counted_on, held, today) in [
            ("NVDA", "2021-01-04", 5.0, 200.0),
            ("NVDA", "2024-05-31", 100.0, 1000.0),
            ("NVDA", "2024-06-10", 100.0, 100.0),
            ("GE", "2021-01-04", 80.0, 10.0),
            ("MSFT", "2021-01-04", 7.0, 7.0),
        ] {
            let mut positions = [shares(ticker, held)];
            positions[0].avg_acquisition_price = Some(12.0);
            let notes = restate_for_splits(&mut positions, day(counted_on), &market)
                .await
                .unwrap();
            let pos = &positions[0];
            assert_eq!(pos.quantity, today, "{ticker} counted on {counted_on}");
            let cost = pos.quantity * pos.avg_acquisition_price.unwrap();
            assert!((cost - held * 12.0).abs() < 1e-9);
            assert_eq!(notes.is_empty(), held == today, "{notes:?}");
        }

        let mut manual = [shares("NVDA", 100.0)];
        manual[0].manual_price = Some(1_200.0);
        let since = day("2024-05-31");
        assert!(restate_for_splits(&mut manual, since, &market)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            manual[0].quantity, 100.0,
            "typed price already matches the count"
        );

        let down = market.unreachable("NVDA");
        let err = restate_for_splits(&mut [shares("NVDA", 1.0)], since, &down)
            .await
            .unwrap_err();
        assert!(matches!(err, NamiError::MarkingUnavailable(_)), "{err}");
    }
}
