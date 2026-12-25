use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Map, Number, Value};

use nami_core::analysis::{AnalysisRunRecord, AnalysisThreadRecord, SizingPreviewRecord};
use nami_core::errors::{NamiError, Result};
use nami_core::personal_wealth::{
    PersonalWealthCollection, PersonalWealthRestoreSummary, PersonalWealthStoredDoc,
    PERSONAL_WEALTH_SCHEMA_VERSION,
};
use nami_core::predictive_stress::{
    decode_predictive_run_json, populate_v2_seed_metadata, DamagedPredictiveRunRecord,
    PredictiveForecastRecord, PredictiveMonthlyUsageDoc, PredictiveRunHistoryReport,
    PredictiveRunRepairBackup, PredictiveScenarioSetRecord, PredictiveStressRunRecord,
};
use nami_core::schemas::{
    AuditEntry, DailyUsageDoc, OAuthAuthCodeRecord, OAuthClientRecord, PortfolioSnapshotRecord,
    PurgeResponse, SavedPortfolioRecord, SavedScenarioListItem, SavedScenarioRecord,
    SharedSnapshotRecord,
};
use nami_core::traits::{AccessTokenProvider, PersistenceStore};
use nami_core::wealth::{
    GroupSnapshotRecord, HouseholdMigrationBackup, InstrumentRecord, PortfolioGroupRecord,
    SavedOptimizationRecord, TagDefinition, TagRuleRecord, TransactionRecord, WhatIfScenarioRecord,
};

use crate::crypto::{is_encrypted_envelope, FieldCipher};
use crate::personal_wealth_store::{
    build_export_bundle, decode_pw_payload, encode_pw_payload, parse_and_validate_restore_bundle,
    validate_pw_identifiers,
};
use crate::{
    percent_encode_component, read_bytes_limited, read_text_limited, validate_document_id,
    MAX_HTTP_BODY_BYTES,
};

pub const DEFAULT_FIRESTORE_API_BASE: &str = "https://firestore.googleapis.com";
/// Safety margin under Firestore's 1 MB document limit.
pub const MAX_FIRESTORE_DOC_BYTES: usize = 900_000;
/// Under Firestore's 500-op commit batch ceiling.
pub const BATCH_LIMIT: usize = 450;
/// Defensive ceiling on paginated collection scans in `list_all_documents` (200 * 300 = 60k docs).
const MAX_LIST_PAGES: usize = 200;
/// Default `pageSize` for small-document Firestore collection scans.
const DEFAULT_LIST_PAGE_SIZE: usize = 300;
/// Smaller `pageSize` for heavy-document collections (`predictive_stress_runs`,
/// `predictive_stress_run_backups`, `analysis_runs`, `pw_imports`, `pw_runs`) where individual Firestore REST JSON
/// documents routinely span 200–600 KiB. Keeps per-page HTTP responses well below container RAM
/// budgets while Firestore's own list envelope can still reach ~20 MiB on dense collections.
const HEAVY_DOC_LIST_PAGE_SIZE: usize = 15;
/// Per-page response ceiling for Firestore `documents.list` and `:runQuery` (32 MiB).
/// Firestore REST JSON inflates typed field wrappers (`doubleValue`, `mapValue`, `arrayValue`),
/// so dense multi-doc list pages legitimately exceed the general 8 MiB REST cap (observed 17.6 MiB
/// on 17 `predictive_stress_runs` docs).
const MAX_FIRESTORE_LIST_BODY_BYTES: usize = 32 * 1024 * 1024;

const FIRESTORE_HTTP_TIMEOUT_SECS: u64 = 15;
const TX_MAX_ATTEMPTS: usize = 6;

const COL_SCENARIOS: &str = "saved_scenarios";
const COL_PORTFOLIOS: &str = "portfolios";
const COL_SNAPSHOTS: &str = "snapshots";
const COL_SHARES: &str = "shared_snapshots";
const COL_USAGE: &str = "usage_daily";
const COL_THROTTLE: &str = "auth_throttle";
const COL_AUDIT: &str = "audit_log";
const COL_OAUTH_CLIENTS: &str = "oauth_clients";
const COL_OAUTH_CODES: &str = "oauth_codes";
const COL_GROUPS: &str = "portfolio_groups";
const COL_TAGS: &str = "tags";
const COL_TAG_RULES: &str = "tag_rules";
const COL_INSTRUMENTS: &str = "instruments";
const COL_TRANSACTIONS: &str = "transactions";
const COL_OPTIMIZATIONS: &str = "saved_optimizations";
const COL_WHAT_IFS: &str = "what_if_scenarios";
const COL_PS_SCENARIO_SETS: &str = "predictive_scenario_sets";
const COL_PS_RUNS: &str = "predictive_stress_runs";
const COL_PS_RUN_BACKUPS: &str = "predictive_stress_run_backups";
const COL_HOUSEHOLD_MIGRATION_BACKUPS: &str = "household_migration_backups";
const COL_PS_FORECASTS: &str = "predictive_stress_forecasts";
const COL_PS_USAGE: &str = "predictive_stress_usage";
const COL_ANALYSIS_RUNS: &str = "analysis_runs";
const COL_PW_IMPORTS: &str = PersonalWealthCollection::Imports.as_collection_name();
const COL_PW_RUNS: &str = PersonalWealthCollection::Runs.as_collection_name();
const COL_ANALYSIS_THREADS: &str = "analysis_threads";
const COL_ANALYSIS_PREVIEWS: &str = "analysis_previews";
/// Tagged single-key Firestore map sentinel preserving unsigned 64-bit integers strictly
/// greater than `i64::MAX` (`9,223,372,036,854,775,807`) losslessly across Firestore REST v1
/// without lossy IEEE-754 `doubleValue` conversion.
const FIRESTORE_LOSSLESS_U64_TAG: &str = "__nami_u64";

const PORTFOLIO_SENSITIVE_FIELDS: &[&str] = &[
    "holdings",
    "position_quantities",
    "positions",
    "description",
];
const SCENARIO_SENSITIVE_FIELDS: &[&str] = &["portfolio_holdings"];
const GROUP_SNAPSHOT_SENSITIVE_FIELDS: &[&str] = &["holdings", "notes"];
const PS_RUN_SENSITIVE_FIELDS: &[&str] = &["books"];
const SNAPSHOT_SENSITIVE_FIELDS: &[&str] = &[
    "holdings",
    "position_quantities",
    "positions",
    "mark_prices",
    "fx_rates",
    "nav",
    "gross_assets",
    "total_liabilities",
    "cash_flows",
    "notes",
];
const TX_SENSITIVE_FIELDS: &[&str] = &["quantity", "price", "amount", "fees", "taxes", "notes"];
const OPT_SENSITIVE_FIELDS: &[&str] = &["notes", "executable_plan"];
const WHAT_IF_SENSITIVE_FIELDS: &[&str] = &["actions", "notes"];
const ANALYSIS_RUN_SENSITIVE_FIELDS: &[&str] = &[
    "resolved_positions",
    "holdings_weights",
    "nav_reporting",
    "payload",
    "charts",
    "reviews",
];
const ANALYSIS_THREAD_SENSITIVE_FIELDS: &[&str] = &["turns"];
const ANALYSIS_PREVIEW_SENSITIVE_FIELDS: &[&str] =
    &["proposed_weights", "account_legs", "fee_summary"];

const TIMESTAMP_FIELD_NAMES: &[&str] = &[
    "created_at",
    "updated_at",
    "expires_at",
    "at",
    "window_start",
    "last_updated",
];

const MISSING_INDEX_MESSAGE: &str = "\
Firestore composite index missing for saved_scenarios (tags array_contains + created_at DESC). Create via:\n\
  gcloud firestore indexes composite create \\\n\
    --collection-group=saved_scenarios \\\n\
    --field-config=field-path=tags,array-config=contains \\\n\
    --field-config=field-path=created_at,order=descending";

mod codec;
mod memory;
mod rest_client;
mod rest_store;

#[allow(unused_imports)]
pub use codec::*;
#[allow(unused_imports)]
pub use memory::*;
#[allow(unused_imports)]
pub use rest_client::*;
#[allow(unused_imports)]
pub use rest_store::*;

#[cfg(test)]
mod tests;
