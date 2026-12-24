use super::*;

// ============================================================================
// Loan repayment shared by the runway, projection and stress engines
// ============================================================================

/// Rate assumed for a debt saved without repayment terms. Results that use it say so.
pub(super) const UNSTATED_LOAN_APR: f64 = 0.025;

/// Term assumed for a mortgage drawn during a plan.
const NEW_MORTGAGE_MONTHS: u32 = 300;

/// One loan in the reporting currency. Without a payment it is interest-only.
#[derive(Debug, Clone)]
struct Loan {
    item_id: String,
    account_id: Option<String>,
    balance: f64,
    apr: f64,
    payment: Option<f64>,
    remaining_months: Option<u32>,
    scheduled_reset: Option<(NaiveDate, f64)>,
}

impl Loan {
    fn is(&self, id: &str) -> bool {
        self.item_id == id || self.account_id.as_deref() == Some(id)
    }

    /// Change the rate and spread the balance over the months still left.
    fn set_rate(&mut self, apr: f64) {
        self.apr = apr.max(0.0);
        self.payment = self
            .payment
            .and(self.remaining_months)
            .map(|months| monthly_mortgage_payment(self.balance, self.apr, months.max(1)));
    }

    fn pay_month(&mut self, date: NaiveDate) -> f64 {
        if let Some((_, apr)) = self.scheduled_reset.take_if(|(from, _)| *from <= date) {
            self.set_rate(apr);
        }
        if self.balance <= 1e-6 {
            return 0.0;
        }
        let interest = self.balance * self.apr / 12.0;
        let paid = self
            .payment
            .unwrap_or(interest)
            .min(self.balance + interest);
        self.balance = (self.balance + interest - paid).max(0.0);
        self.remaining_months = self.remaining_months.map(|m| m.saturating_sub(1));
        paid
    }
}

/// Every loan repaid on its own terms.
#[derive(Debug, Clone, Default)]
pub(super) struct LoanBook(Vec<Loan>);

impl LoanBook {
    pub(super) fn open(
        balance_sheet: &HouseholdBalanceSheet,
        fx_per_usd: &IndexMap<String, f64>,
        include: impl Fn(&BalanceSheetInclusion) -> bool,
    ) -> Self {
        let rep_ccy = &balance_sheet.reporting_currency;
        Self(
            balance_sheet
                .inclusions
                .iter()
                .filter(|i| i.is_liability && include(i))
                .filter_map(|i| {
                    let balance = i.reporting_value?;
                    let terms = i.loan_terms.as_ref();
                    let payment = terms
                        .and_then(|t| t.monthly_payment)
                        .filter(|p| *p > 0.0)
                        .zip(fx_rate_between(&i.currency, rep_ccy, fx_per_usd))
                        .map(|(payment, fx)| payment * fx);
                    Some(Loan {
                        item_id: i.item_id.clone(),
                        account_id: i.account_id.clone(),
                        balance,
                        apr: terms.map_or(UNSTATED_LOAN_APR, |t| t.interest_rate_apr.max(0.0)),
                        payment,
                        remaining_months: terms.and_then(months_left),
                        scheduled_reset: terms
                            .and_then(|t| t.rate_reset_date.zip(t.rate_reset_apr)),
                    })
                    .map(|mut loan| {
                        if loan.remaining_months.is_none() {
                            loan.remaining_months = loan
                                .payment
                                .and_then(|p| months_to_repay(loan.balance, loan.apr, p));
                        }
                        loan
                    })
                })
                .collect(),
        )
    }

    pub(super) fn balance(&self) -> f64 {
        self.0.iter().map(|l| l.balance).sum()
    }

    /// Pay every loan for the month ending on `date` and return the total paid.
    pub(super) fn pay_month(&mut self, date: NaiveDate) -> f64 {
        self.0.iter_mut().map(|l| l.pay_month(date)).sum()
    }

    pub(super) fn draw_mortgage(&mut self, amount: f64, apr: Option<f64>) {
        let apr = apr.unwrap_or(UNSTATED_LOAN_APR).max(0.0);
        self.0.push(Loan {
            item_id: String::new(),
            account_id: None,
            balance: amount,
            apr,
            payment: Some(monthly_mortgage_payment(amount, apr, NEW_MORTGAGE_MONTHS)),
            remaining_months: Some(NEW_MORTGAGE_MONTHS),
            scheduled_reset: None,
        });
    }

    /// Reset the rate of one loan, or of every loan when none is named.
    pub(super) fn reset_rate(&mut self, target: Option<&str>, apr: f64) {
        for loan in &mut self.0 {
            if target.is_none_or(|id| loan.is(id)) {
                loan.set_rate(apr);
            }
        }
    }
}

fn months_left(terms: &MortgageTerms) -> Option<u32> {
    terms.remaining_months.filter(|m| *m > 0)
}

/// Payments needed to clear a balance, or `None` when the payment never clears it.
fn months_to_repay(balance: f64, apr: f64, payment: f64) -> Option<u32> {
    let rate = apr / 12.0;
    let months = if rate <= 1e-12 {
        balance / payment
    } else {
        -(1.0 - balance * rate / payment).ln() / rate.ln_1p()
    };
    // A payment worked out from a whole number of months lands on it only up to rounding.
    (months.is_finite() && months < 1_200.0).then(|| (months - 1e-6).ceil().max(1.0) as u32)
}

/// Move the rate of every loan, and any rate change already agreed for it, by `shift`.
pub(super) fn shift_loan_rates(sheet: &mut HouseholdBalanceSheet, shift: f64) {
    for loan in sheet.inclusions.iter_mut().filter(|i| i.is_liability) {
        let mut terms = loan.loan_terms.take().unwrap_or(MortgageTerms {
            interest_rate_apr: UNSTATED_LOAN_APR,
            ..Default::default()
        });
        let balance = loan.native_value.unwrap_or(0.0);
        let old_payment = terms.monthly_payment.filter(|p| *p > 0.0);
        let months = months_left(&terms).or_else(|| {
            old_payment.and_then(|p| months_to_repay(balance, terms.interest_rate_apr, p))
        });
        terms.interest_rate_apr = (terms.interest_rate_apr + shift).max(0.0);
        terms.rate_reset_apr = terms.rate_reset_apr.map(|apr| (apr + shift).max(0.0));
        terms.monthly_payment = old_payment
            .and(months)
            .map(|m| monthly_mortgage_payment(balance, terms.interest_rate_apr, m));
        terms.remaining_months = months;
        loan.loan_terms = Some(terms);
    }
}

/// Says which debts run on an assumed rate because no repayment terms are saved for them.
pub(super) fn assumed_loan_terms_note(sheet: &HouseholdBalanceSheet) -> Option<String> {
    let names: Vec<&str> = sheet
        .inclusions
        .iter()
        .filter(|i| i.is_liability && i.loan_terms.is_none() && i.reporting_value.is_some())
        .map(|i| i.name.as_str())
        .collect();
    (!names.is_empty()).then(|| {
        format!(
            "No repayment terms are saved for {}; interest-only payments at {:.1}% a year are assumed.",
            names.join(", "),
            UNSTATED_LOAN_APR * 100.0
        )
    })
}
