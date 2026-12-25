use super::*;

// ---------------------------------------------------------------------------
// In-memory PersistenceStore test double
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(super) struct ThrottleEntry {
    count: u32,
    window_start: DateTime<Utc>,
}

#[derive(Debug, Default)]
pub(super) struct InMemoryState {
    next_id: u64,
    scenarios: IndexMap<String, SavedScenarioRecord>,
    portfolios: IndexMap<String, SavedPortfolioRecord>,
    snapshots: HashMap<String, IndexMap<String, PortfolioSnapshotRecord>>,
    shared_snapshots: HashMap<String, SharedSnapshotRecord>,
    oauth_clients: HashMap<String, OAuthClientRecord>,
    oauth_codes: HashMap<String, OAuthAuthCodeRecord>,
    usage: HashMap<String, DailyUsageDoc>,
    throttle: HashMap<String, ThrottleEntry>,
    audit: Vec<AuditEntry>,
    groups: IndexMap<String, PortfolioGroupRecord>,
    group_snapshots: HashMap<String, IndexMap<String, GroupSnapshotRecord>>,
    tags: IndexMap<String, TagDefinition>,
    tag_rules: IndexMap<String, TagRuleRecord>,
    instruments: IndexMap<String, InstrumentRecord>,
    transactions: IndexMap<String, TransactionRecord>,
    optimizations: IndexMap<String, SavedOptimizationRecord>,
    what_ifs: IndexMap<String, WhatIfScenarioRecord>,
    ps_scenario_sets: IndexMap<String, PredictiveScenarioSetRecord>,
    /// Stored as exact Firestore REST v1 typed `fields` maps so in-memory tests exercise the
    /// identical Firestore codec and tolerant decoder used in production.
    ps_runs_raw: IndexMap<String, Map<String, Value>>,
    ps_run_backups: IndexMap<String, PredictiveRunRepairBackup>,
    household_migration_backups: IndexMap<String, HouseholdMigrationBackup>,
    ps_forecasts: IndexMap<String, PredictiveForecastRecord>,
    ps_usage: HashMap<String, PredictiveMonthlyUsageDoc>,
    pw_docs: IndexMap<(PersonalWealthCollection, String, String, String), PersonalWealthStoredDoc>,
    analysis_runs: IndexMap<String, AnalysisRunRecord>,
    analysis_threads: IndexMap<String, AnalysisThreadRecord>,
    analysis_previews: IndexMap<String, SizingPreviewRecord>,
}

impl InMemoryState {
    fn new_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}_{}", self.next_id)
    }
}

/// Thread-safe in-memory persistence double mirroring every `FirestoreRestStore` invariant:
/// monotonic `sc_`/`pf_`/`sn_` IDs, 900KB doc size guard, shared snapshot expiry, atomic
/// budget/throttle counters, and `purge_all` preserving `audit_log`.
#[derive(Debug, Clone, Default)]
pub struct InMemoryFirestoreStore {
    state: Arc<Mutex<InMemoryState>>,
    cipher: Option<FieldCipher>,
}

impl InMemoryFirestoreStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_field_cipher(mut self, cipher: Option<FieldCipher>) -> Self {
        self.cipher = cipher;
        self
    }

    /// Inject a raw Firestore REST v1 `fields` map into `predictive_stress_runs` for testing
    /// legacy lossy `doubleValue` seeds (`1.6953916012712e+19`), mixed v1/v2 docs, and
    /// malformed records against the exact production decode path.
    pub fn insert_raw_predictive_stress_run_fields(
        &self,
        id: impl Into<String>,
        fields: Map<String, Value>,
    ) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ps_runs_raw.insert(id.into(), fields);
    }

    pub(crate) fn hydrate_local_snapshot(
        &self,
        portfolios: Vec<SavedPortfolioRecord>,
        groups: Vec<PortfolioGroupRecord>,
        pw_docs: Vec<PersonalWealthStoredDoc>,
        sizing_previews: Vec<SizingPreviewRecord>,
    ) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for p in portfolios {
            st.portfolios.insert(p.id.clone(), p);
        }
        for g in groups {
            st.groups.insert(g.id.clone(), g);
        }
        for doc in pw_docs {
            let stored_payload = encode_pw_payload(
                self.cipher.as_ref(),
                doc.collection,
                &doc.owner_id,
                &doc.household_id,
                &doc.doc_id,
                &doc.payload,
            )?;
            let mut copy = doc.clone();
            copy.payload = stored_payload;
            st.pw_docs.insert(
                (doc.collection, doc.owner_id, doc.household_id, doc.doc_id),
                copy,
            );
        }
        for pv in sizing_previews {
            st.analysis_previews.insert(pv.preview_id.clone(), pv);
        }
        Ok(())
    }

    pub(crate) fn extract_local_snapshot(
        &self,
    ) -> (
        Vec<SavedPortfolioRecord>,
        Vec<PortfolioGroupRecord>,
        Vec<PersonalWealthStoredDoc>,
        Vec<SizingPreviewRecord>,
    ) {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let portfolios = st.portfolios.values().cloned().collect();
        let groups = st.groups.values().cloned().collect();
        let pw_docs = st
            .pw_docs
            .values()
            .filter_map(|doc| {
                let (ver, plain, _) = decode_pw_payload(
                    self.cipher.as_ref(),
                    doc.collection,
                    &doc.owner_id,
                    &doc.household_id,
                    &doc.doc_id,
                    doc.schema_version,
                    &doc.payload,
                )
                .ok()?;
                let mut copy = doc.clone();
                copy.schema_version = ver;
                copy.payload = plain;
                Some(copy)
            })
            .collect();
        let sizing_previews = st.analysis_previews.values().cloned().collect();
        (portfolios, groups, pw_docs, sizing_previews)
    }
}

#[async_trait]
impl PersistenceStore for InMemoryFirestoreStore {
    async fn save_scenario(&self, record: &SavedScenarioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize scenario: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Saved scenario")?;

        let mut st = self.state.lock().expect("in-memory store lock");
        let sid = st.new_id("sc");
        let mut copy = record.clone();
        copy.id = sid.clone();
        st.scenarios.insert(sid.clone(), copy);
        Ok(sid)
    }

    async fn get_scenario(&self, id: &str) -> Result<Option<SavedScenarioRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st.scenarios.get(id).cloned())
    }

    async fn list_scenarios(
        &self,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SavedScenarioListItem>> {
        let st = self.state.lock().expect("in-memory store lock");
        let mut items: Vec<&SavedScenarioRecord> = st
            .scenarios
            .values()
            .filter(|rec| tag.is_none_or(|t| rec.tags.iter().any(|x| x == t)))
            .collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(items.into_iter().take(limit).map(to_list_item).collect())
    }

    async fn delete_scenario(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.scenarios.shift_remove(id);
        Ok(())
    }

    async fn save_shared_snapshot(&self, record: &SharedSnapshotRecord) -> Result<String> {
        let val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize shared snapshot: {e}"))
        })?;
        check_doc_size(&val, "Shared snapshot")?;

        let mut st = self.state.lock().expect("in-memory store lock");
        st.shared_snapshots
            .insert(record.share_id.clone(), record.clone());
        Ok(record.share_id.clone())
    }

    async fn get_shared_snapshot(&self, share_id: &str) -> Result<Option<SharedSnapshotRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let Some(rec) = st.shared_snapshots.get(share_id) else {
            return Ok(None);
        };
        if Utc::now() > rec.expires_at {
            return Ok(None);
        }
        Ok(Some(rec.clone()))
    }

    async fn create_portfolio(&self, record: &SavedPortfolioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize portfolio: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Saved portfolio")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let pid = st.new_id("pf");
        let mut copy = record.clone();
        copy.id = pid.clone();
        st.portfolios.insert(pid.clone(), copy);
        st.snapshots.entry(pid.clone()).or_default();
        Ok(pid)
    }

    async fn get_portfolio(&self, id: &str) -> Result<Option<SavedPortfolioRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st.portfolios.get(id).cloned())
    }

    async fn list_portfolios(&self) -> Result<Vec<SavedPortfolioRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let mut items: Vec<SavedPortfolioRecord> = st.portfolios.values().cloned().collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(items)
    }

    async fn update_portfolio(&self, id: &str, record: &SavedPortfolioRecord) -> Result<()> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize portfolio: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Saved portfolio")?;
        let mut st = self.state.lock().expect("in-memory store lock");
        if !st.portfolios.contains_key(id) {
            return Err(NamiError::NotFound(format!("Unknown portfolio '{id}'")));
        }
        let mut copy = record.clone();
        copy.id = id.to_string();
        st.portfolios.insert(id.to_string(), copy);
        Ok(())
    }

    async fn delete_portfolio(&self, id: &str) -> Result<usize> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.portfolios.shift_remove(id);
        let removed_snaps = st.snapshots.remove(id).map(|m| m.len()).unwrap_or(0);
        Ok(removed_snaps)
    }

    async fn save_snapshot(
        &self,
        portfolio_id: &str,
        record: &PortfolioSnapshotRecord,
    ) -> Result<String> {
        validate_document_id(portfolio_id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize snapshot: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Portfolio snapshot")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.portfolios.contains_key(portfolio_id) {
            return Err(NamiError::NotFound(format!(
                "Unknown portfolio '{portfolio_id}'"
            )));
        }
        let sid = st.new_id("sn");
        let mut copy = record.clone();
        copy.id = sid.clone();
        copy.portfolio_id = portfolio_id.to_string();
        st.snapshots
            .entry(portfolio_id.to_string())
            .or_default()
            .insert(sid.clone(), copy);
        Ok(sid)
    }

    async fn get_snapshot(
        &self,
        portfolio_id: &str,
        snapshot_id: &str,
    ) -> Result<Option<PortfolioSnapshotRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st
            .snapshots
            .get(portfolio_id)
            .and_then(|m| m.get(snapshot_id))
            .cloned())
    }

    async fn list_snapshots(&self, portfolio_id: &str) -> Result<Vec<PortfolioSnapshotRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let mut items: Vec<PortfolioSnapshotRecord> = st
            .snapshots
            .get(portfolio_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        items.sort_by_key(|s| std::cmp::Reverse((s.as_of_date, s.created_at)));
        Ok(items)
    }

    async fn delete_snapshot(&self, portfolio_id: &str, snapshot_id: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        if let Some(snaps) = st.snapshots.get_mut(portfolio_id) {
            snaps.shift_remove(snapshot_id);
        }
        Ok(())
    }

    async fn save_oauth_client(&self, record: &OAuthClientRecord) -> Result<()> {
        validate_document_id(&record.client_id)?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.oauth_clients
            .insert(record.client_id.clone(), record.clone());
        Ok(())
    }

    async fn get_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClientRecord>> {
        if validate_document_id(client_id).is_err() {
            return Ok(None);
        }
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.oauth_clients.get(client_id).cloned())
    }

    async fn delete_oauth_client(&self, client_id: &str) -> Result<bool> {
        if validate_document_id(client_id).is_err() {
            return Ok(false);
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.oauth_clients.remove(client_id).is_some())
    }

    async fn count_oauth_clients(&self) -> Result<usize> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.oauth_clients.len())
    }

    async fn list_oauth_clients(&self) -> Result<Vec<OAuthClientRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.oauth_clients.values().cloned().collect())
    }

    async fn save_oauth_code(&self, record: &OAuthAuthCodeRecord) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.oauth_codes
            .insert(record.code_hash.clone(), record.clone());
        Ok(())
    }

    async fn consume_oauth_code(&self, code_hash: &str) -> Result<Option<OAuthAuthCodeRecord>> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let Some(rec) = st.oauth_codes.remove(code_hash) else {
            return Ok(None);
        };
        if Utc::now() > rec.expires_at {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn reserve_budget(
        &self,
        day: &str,
        amount: f64,
        cap: f64,
        count_run: bool,
    ) -> Result<bool> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let doc = st.usage.entry(day.to_string()).or_default();
        if doc.spent + doc.reserved + amount > cap {
            return Ok(false);
        }
        doc.reserved += amount;
        if count_run {
            doc.runs += 1;
        }
        Ok(true)
    }

    async fn settle_budget(
        &self,
        day: &str,
        reserved: f64,
        actual: f64,
        tokens_in: u64,
        tokens_out: u64,
    ) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let doc = st.usage.entry(day.to_string()).or_default();
        doc.reserved = (doc.reserved - reserved).max(0.0);
        doc.spent += actual;
        doc.tokens_in += tokens_in;
        doc.tokens_out += tokens_out;
        doc.calls += 1;
        Ok(())
    }

    async fn increment_daily_run(&self, day: &str) -> Result<u64> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let doc = st.usage.entry(day.to_string()).or_default();
        doc.runs += 1;
        Ok(doc.runs)
    }

    async fn usage_daily(&self, day: &str) -> Result<DailyUsageDoc> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st.usage.get(day).cloned().unwrap_or_default())
    }

    async fn usage_daily_batch(&self, days: &[String]) -> Result<HashMap<String, DailyUsageDoc>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(days
            .iter()
            .map(|d| (d.clone(), st.usage.get(d).cloned().unwrap_or_default()))
            .collect())
    }

    async fn unlock_failure_count(&self, key: &str, window_seconds: u64) -> Result<u32> {
        let st = self.state.lock().expect("in-memory store lock");
        let Some(entry) = st.throttle.get(key) else {
            return Ok(0);
        };
        if window_expired(Some(entry.window_start), window_seconds) {
            return Ok(0);
        }
        Ok(entry.count)
    }

    async fn record_failed_unlock(&self, key: &str, window_seconds: u64) -> Result<u32> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let now = Utc::now();
        let entry = st.throttle.get_mut(key);
        match entry {
            Some(e) if !window_expired(Some(e.window_start), window_seconds) => {
                e.count += 1;
                Ok(e.count)
            }
            _ => {
                st.throttle.insert(
                    key.to_string(),
                    ThrottleEntry {
                        count: 1,
                        window_start: now,
                    },
                );
                Ok(1)
            }
        }
    }

    async fn clear_unlock_failures(&self, key: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.throttle.remove(key);
        Ok(())
    }

    async fn write_audit(&self, entry: &AuditEntry) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        st.audit.push(entry.clone());
        Ok(())
    }

    async fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st.audit.iter().rev().take(limit).cloned().collect())
    }

    async fn export_all(&self) -> Result<Value> {
        let st = self.state.lock().expect("in-memory store lock");
        let scenarios: Vec<Value> = st
            .scenarios
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize scenario"))
            .collect();
        let mut portfolios = Vec::with_capacity(st.portfolios.len());
        for (pid, rec) in &st.portfolios {
            let mut val = serde_json::to_value(rec).expect("serialize portfolio");
            let snaps: Vec<Value> = st
                .snapshots
                .get(pid)
                .map(|m| {
                    m.values()
                        .map(|s| serde_json::to_value(s).expect("serialize snapshot"))
                        .collect()
                })
                .unwrap_or_default();
            if let Some(obj) = val.as_object_mut() {
                obj.insert("snapshots".to_string(), Value::Array(snaps));
            }
            portfolios.push(val);
        }
        let groups: Vec<Value> = st
            .groups
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize group"))
            .collect();
        let tags: Vec<Value> = st
            .tags
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize tag"))
            .collect();
        let tag_rules: Vec<Value> = st
            .tag_rules
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize tag rule"))
            .collect();
        let instruments: Vec<Value> = st
            .instruments
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize instrument"))
            .collect();
        let transactions: Vec<Value> = st
            .transactions
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize transaction"))
            .collect();
        let optimizations: Vec<Value> = st
            .optimizations
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize optimization"))
            .collect();
        let what_ifs: Vec<Value> = st
            .what_ifs
            .values()
            .map(|r| serde_json::to_value(r).expect("serialize what-if"))
            .collect();
        Ok(serde_json::json!({
            "scenarios": scenarios,
            "portfolios": portfolios,
            "portfolio_groups": groups,
            "tags": tags,
            "tag_rules": tag_rules,
            "instruments": instruments,
            "transactions": transactions,
            "saved_optimizations": optimizations,
            "what_if_scenarios": what_ifs,
        }))
    }

    async fn purge_all(&self) -> Result<PurgeResponse> {
        let mut st = self.state.lock().expect("in-memory store lock");
        let resp = PurgeResponse {
            scenarios: st.scenarios.len(),
            portfolios: st.portfolios.len(),
            snapshots: st.snapshots.values().map(IndexMap::len).sum(),
        };
        st.scenarios.clear();
        st.portfolios.clear();
        st.snapshots.clear();
        st.shared_snapshots.clear();
        st.oauth_clients.clear();
        st.oauth_codes.clear();
        st.groups.clear();
        st.group_snapshots.clear();
        st.tags.clear();
        st.tag_rules.clear();
        st.instruments.clear();
        st.transactions.clear();
        st.optimizations.clear();
        st.what_ifs.clear();
        st.ps_scenario_sets.clear();
        st.ps_runs_raw.clear();
        st.ps_run_backups.clear();
        st.household_migration_backups.clear();
        st.ps_forecasts.clear();
        st.pw_docs.clear();
        st.analysis_runs.clear();
        st.analysis_threads.clear();
        // Deliberately preserve `audit` log and spend ledgers across purges!
        Ok(resp)
    }

    async fn ping(&self) -> Result<()> {
        Ok(())
    }

    async fn create_group(&self, record: &PortfolioGroupRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize group: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Portfolio group")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let gid = st.new_id("grp");
        let mut copy = record.clone();
        copy.id = gid.clone();
        st.groups.insert(gid.clone(), copy);
        st.group_snapshots.entry(gid.clone()).or_default();
        Ok(gid)
    }

    async fn get_group(&self, id: &str) -> Result<Option<PortfolioGroupRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.groups.get(id).cloned())
    }

    async fn list_groups(&self) -> Result<Vec<PortfolioGroupRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<PortfolioGroupRecord> = st.groups.values().cloned().collect();
        items.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(items)
    }

    async fn update_group(&self, id: &str, record: &PortfolioGroupRecord) -> Result<()> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize group: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Portfolio group")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.groups.contains_key(id) {
            return Err(NamiError::NotFound(format!(
                "Unknown portfolio group '{id}'"
            )));
        }
        let mut copy = record.clone();
        copy.id = id.to_string();
        st.groups.insert(id.to_string(), copy);
        Ok(())
    }

    async fn delete_group(&self, id: &str) -> Result<usize> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.groups.shift_remove(id);
        let removed_snaps = st.group_snapshots.remove(id).map(|m| m.len()).unwrap_or(0);
        Ok(removed_snaps)
    }

    async fn save_group_snapshot(
        &self,
        group_id: &str,
        record: &GroupSnapshotRecord,
    ) -> Result<String> {
        validate_document_id(group_id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize group snapshot: {e}")))?;
        if let Some(obj) = val.as_object_mut() {
            obj.remove("id");
        }
        check_doc_size(&val, "Group snapshot")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.groups.contains_key(group_id) {
            return Err(NamiError::NotFound(format!(
                "Unknown portfolio group '{group_id}'"
            )));
        }
        let sid = st.new_id("gsn");
        let mut copy = record.clone();
        copy.id = sid.clone();
        copy.group_id = group_id.to_string();
        st.group_snapshots
            .entry(group_id.to_string())
            .or_default()
            .insert(sid.clone(), copy);
        Ok(sid)
    }

    async fn list_group_snapshots(&self, group_id: &str) -> Result<Vec<GroupSnapshotRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<GroupSnapshotRecord> = st
            .group_snapshots
            .get(group_id)
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        items.sort_by_key(|s| std::cmp::Reverse((s.as_of_date, s.created_at)));
        Ok(items)
    }

    async fn save_tag(&self, record: &TagDefinition) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("tag")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.tags.insert(id.clone(), copy);
        Ok(id)
    }

    async fn list_tags(&self) -> Result<Vec<TagDefinition>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<TagDefinition> = st.tags.values().cloned().collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(items)
    }

    async fn delete_tag(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.tags.shift_remove(id);
        Ok(())
    }

    async fn save_tag_rule(&self, record: &TagRuleRecord) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("tr")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.tag_rules.insert(id.clone(), copy);
        Ok(id)
    }

    async fn list_tag_rules(&self) -> Result<Vec<TagRuleRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<TagRuleRecord> = st.tag_rules.values().cloned().collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(items)
    }

    async fn delete_tag_rule(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.tag_rules.shift_remove(id);
        Ok(())
    }

    async fn save_instrument(&self, record: &InstrumentRecord) -> Result<String> {
        validate_document_id(&record.instrument_id)?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.instruments
            .insert(record.instrument_id.clone(), record.clone());
        Ok(record.instrument_id.clone())
    }

    async fn get_instrument(&self, instrument_id: &str) -> Result<Option<InstrumentRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.instruments.get(instrument_id).cloned())
    }

    async fn list_instruments(&self) -> Result<Vec<InstrumentRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<InstrumentRecord> = st.instruments.values().cloned().collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(items)
    }

    async fn delete_instrument(&self, instrument_id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.instruments.shift_remove(instrument_id);
        Ok(())
    }

    async fn save_transaction(&self, record: &TransactionRecord) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("tx")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.transactions.insert(id.clone(), copy);
        Ok(id)
    }

    async fn list_transactions(
        &self,
        portfolio_id: Option<&str>,
    ) -> Result<Vec<TransactionRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<TransactionRecord> = st
            .transactions
            .values()
            .filter(|t| portfolio_id.is_none_or(|pid| t.portfolio_id == pid))
            .cloned()
            .collect();
        items.sort_by_key(|t| std::cmp::Reverse((t.trade_date, t.created_at)));
        Ok(items)
    }

    async fn delete_transaction(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.transactions.shift_remove(id);
        Ok(())
    }

    async fn save_optimization(&self, record: &SavedOptimizationRecord) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("opt")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.optimizations.insert(id.clone(), copy);
        Ok(id)
    }

    async fn get_optimization(&self, id: &str) -> Result<Option<SavedOptimizationRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.optimizations.get(id).cloned())
    }

    async fn list_optimizations(&self) -> Result<Vec<SavedOptimizationRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<SavedOptimizationRecord> = st.optimizations.values().cloned().collect();
        items.sort_by_key(|o| std::cmp::Reverse(o.created_at));
        Ok(items)
    }

    async fn delete_optimization(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.optimizations.shift_remove(id);
        Ok(())
    }

    async fn save_what_if(&self, record: &WhatIfScenarioRecord) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("wif")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.what_ifs.insert(id.clone(), copy);
        Ok(id)
    }

    async fn get_what_if(&self, id: &str) -> Result<Option<WhatIfScenarioRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.what_ifs.get(id).cloned())
    }

    async fn list_what_ifs(&self) -> Result<Vec<WhatIfScenarioRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<WhatIfScenarioRecord> = st.what_ifs.values().cloned().collect();
        items.sort_by_key(|w| std::cmp::Reverse(w.created_at));
        Ok(items)
    }

    async fn delete_what_if(&self, id: &str) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.what_ifs.shift_remove(id);
        Ok(())
    }

    async fn save_predictive_scenario_set(
        &self,
        record: &PredictiveScenarioSetRecord,
    ) -> Result<String> {
        let val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive scenario set: {e}"))
        })?;
        check_doc_size(&val, "Predictive scenario set")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("pset")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.ps_scenario_sets.insert(id.clone(), copy);
        Ok(id)
    }

    async fn get_predictive_scenario_set(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveScenarioSetRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st
            .ps_scenario_sets
            .get(id)
            .filter(|r| r.owner_id == owner_id)
            .cloned())
    }

    async fn list_predictive_scenario_sets(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveScenarioSetRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<PredictiveScenarioSetRecord> = st
            .ps_scenario_sets
            .values()
            .filter(|r| r.owner_id == owner_id)
            .cloned()
            .collect();
        items.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        items.truncate(limit);
        Ok(items)
    }

    async fn delete_predictive_scenario_set(&self, id: &str, owner_id: &str) -> Result<bool> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let matches_owner = st
            .ps_scenario_sets
            .get(id)
            .is_some_and(|r| r.owner_id == owner_id);
        if !matches_owner {
            return Ok(false);
        }
        st.ps_scenario_sets.shift_remove(id);
        Ok(true)
    }

    async fn save_predictive_stress_run(
        &self,
        record: &PredictiveStressRunRecord,
    ) -> Result<String> {
        let mut v2 = record.clone();
        populate_v2_seed_metadata(&mut v2);
        let mut val = serde_json::to_value(&v2).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive stress run: {e}"))
        })?;
        check_doc_size(&val, "Predictive stress run")?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected predictive stress run JSON object".to_string())
        })?;
        obj.remove("id");
        let fields = json_to_firestore_fields(obj);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("psrun")
        } else {
            record.id.trim().to_string()
        };
        st.ps_runs_raw.insert(id.clone(), fields);
        Ok(id)
    }

    async fn get_predictive_stress_run(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveStressRunRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(fields) = st.ps_runs_raw.get(id) else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(fields);
        map.insert("id".to_string(), Value::String(id.to_string()));
        match decode_predictive_run_json(Value::Object(map)) {
            Ok(rec) => Ok((rec.owner_id == owner_id).then_some(rec)),
            Err(damaged) => {
                if damaged.owner_id.as_deref() != Some(owner_id) {
                    return Ok(None);
                }
                Err(NamiError::Validation(format!(
                    "Predictive stress run '{id}' is damaged and unreadable: {}",
                    damaged.reason
                )))
            }
        }
    }

    async fn list_predictive_stress_runs(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveStressRunRecord>> {
        let report = self
            .list_predictive_stress_runs_with_diagnostics(owner_id, limit)
            .await?;
        Ok(report.runs)
    }

    async fn list_predictive_stress_runs_with_diagnostics(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<PredictiveRunHistoryReport> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut runs = Vec::new();
        let mut damaged_runs = Vec::new();
        let mut total_scanned = 0usize;
        for (id, fields) in &st.ps_runs_raw {
            let mut map = firestore_fields_to_json(fields);
            let raw_owner = map.get("owner_id").and_then(Value::as_str);
            if raw_owner.is_some() && raw_owner != Some(owner_id) {
                continue;
            }
            total_scanned += 1;
            map.insert("id".to_string(), Value::String(id.clone()));
            match decode_predictive_run_json(Value::Object(map)) {
                Ok(rec) => {
                    if rec.owner_id == owner_id {
                        runs.push(rec);
                    }
                }
                Err(dmg) => {
                    if dmg.owner_id.is_none() || dmg.owner_id.as_deref() == Some(owner_id) {
                        damaged_runs.push(*dmg);
                    }
                }
            }
        }
        runs.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        let valid_count = runs.len();
        let degraded_seed_count = runs
            .iter()
            .filter(|r| r.exact_replay_available == Some(false))
            .count();
        let damaged_count = damaged_runs.len();
        runs.truncate(limit);
        Ok(PredictiveRunHistoryReport {
            runs,
            damaged_runs,
            total_scanned,
            valid_count,
            degraded_seed_count,
            damaged_count,
        })
    }

    async fn list_raw_predictive_stress_run_docs(
        &self,
        owner_id: &str,
    ) -> Result<Vec<(String, Value)>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for (id, fields) in &st.ps_runs_raw {
            let mut map = firestore_fields_to_json(fields);
            let raw_owner = map.get("owner_id").and_then(Value::as_str);
            if raw_owner.is_some() && raw_owner != Some(owner_id) {
                continue;
            }
            map.insert("id".to_string(), Value::String(id.clone()));
            out.push((id.clone(), Value::Object(map)));
        }
        Ok(out)
    }

    async fn put_raw_predictive_stress_run_doc(&self, id: &str, doc: &Value) -> Result<()> {
        let mut obj = doc
            .as_object()
            .ok_or_else(|| {
                NamiError::Validation("Raw predictive run document must be a JSON object.".into())
            })?
            .clone();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Predictive stress run")?;
        let fields = json_to_firestore_fields(&obj);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ps_runs_raw.insert(id.to_string(), fields);
        Ok(())
    }

    async fn save_predictive_run_repair_backup(
        &self,
        backup: &PredictiveRunRepairBackup,
    ) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.ps_run_backups
            .insert(backup.backup_id.clone(), backup.clone());
        Ok(backup.backup_id.clone())
    }

    async fn get_predictive_run_repair_backup(
        &self,
        backup_id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveRunRepairBackup>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st
            .ps_run_backups
            .get(backup_id)
            .filter(|b| b.owner_id == owner_id)
            .cloned())
    }

    async fn save_household_migration_backup(
        &self,
        backup: &HouseholdMigrationBackup,
    ) -> Result<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.household_migration_backups
            .insert(backup.backup_id.clone(), backup.clone());
        Ok(backup.backup_id.clone())
    }

    async fn get_household_migration_backup(
        &self,
        backup_id: &str,
    ) -> Result<Option<HouseholdMigrationBackup>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(st.household_migration_backups.get(backup_id).cloned())
    }

    async fn save_predictive_forecast(&self, record: &PredictiveForecastRecord) -> Result<String> {
        let val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive forecast: {e}"))
        })?;
        check_doc_size(&val, "Predictive forecast")?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = if record.id.trim().is_empty() {
            st.new_id("psfc")
        } else {
            record.id.trim().to_string()
        };
        let mut copy = record.clone();
        copy.id = id.clone();
        st.ps_forecasts.insert(id.clone(), copy);
        Ok(id)
    }

    async fn list_predictive_forecasts(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveForecastRecord>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<PredictiveForecastRecord> = st
            .ps_forecasts
            .values()
            .filter(|r| r.owner_id == owner_id)
            .cloned()
            .collect();
        items.sort_by(|a, b| {
            a.forecast_date
                .cmp(&b.forecast_date)
                .then_with(|| a.created_at.cmp(&b.created_at))
        });
        if items.len() > limit {
            let start = items.len() - limit;
            items = items.split_off(start);
        }
        Ok(items)
    }

    async fn update_predictive_forecast_outcome(
        &self,
        id: &str,
        owner_id: &str,
        realized_loss_pct: f64,
    ) -> Result<Option<PredictiveForecastRecord>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rec) = st.ps_forecasts.get_mut(id) else {
            return Ok(None);
        };
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        rec.realized_loss_pct = Some(realized_loss_pct);
        rec.realized_recorded_at = Some(Utc::now());
        rec.breach_95 = Some(realized_loss_pct > rec.baseline_var_95_pct);
        rec.breach_99 = Some(realized_loss_pct > rec.baseline_var_99_pct);
        Ok(Some(rec.clone()))
    }

    async fn reserve_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        amount_usd: f64,
        monthly_cap_usd: f64,
    ) -> Result<bool> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{month_key}__{owner_id}");
        let doc = st
            .ps_usage
            .entry(key)
            .or_insert_with(|| PredictiveMonthlyUsageDoc {
                month_key: month_key.to_string(),
                owner_id: owner_id.to_string(),
                ..Default::default()
            });
        if doc.spent_usd + doc.reserved_usd + amount_usd > monthly_cap_usd + 1e-12 {
            return Ok(false);
        }
        doc.reserved_usd += amount_usd;
        doc.updated_at = Some(Utc::now());
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    async fn settle_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        reserved_usd: f64,
        actual_usd: f64,
        tokens_in: u64,
        tokens_out: u64,
        calls: u64,
    ) -> Result<()> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{month_key}__{owner_id}");
        let doc = st
            .ps_usage
            .entry(key)
            .or_insert_with(|| PredictiveMonthlyUsageDoc {
                month_key: month_key.to_string(),
                owner_id: owner_id.to_string(),
                ..Default::default()
            });
        doc.reserved_usd = (doc.reserved_usd - reserved_usd).max(0.0);
        doc.spent_usd += actual_usd;
        doc.tokens_in += tokens_in;
        doc.tokens_out += tokens_out;
        doc.calls += calls;
        if calls > 0 {
            doc.refreshes += 1;
        }
        doc.updated_at = Some(Utc::now());
        Ok(())
    }

    async fn get_predictive_stress_usage(
        &self,
        month_key: &str,
        owner_id: &str,
    ) -> Result<PredictiveMonthlyUsageDoc> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{month_key}__{owner_id}");
        Ok(st
            .ps_usage
            .get(&key)
            .cloned()
            .unwrap_or_else(|| PredictiveMonthlyUsageDoc {
                month_key: month_key.to_string(),
                owner_id: owner_id.to_string(),
                ..Default::default()
            }))
    }

    async fn pw_upsert_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
        expected_revision: Option<u64>,
        payload: &Value,
    ) -> Result<u64> {
        validate_pw_identifiers(doc_id, owner_id, household_id)?;
        let encoded_payload = encode_pw_payload(
            self.cipher.as_ref(),
            collection,
            owner_id,
            household_id,
            doc_id,
            payload,
        )?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (
            collection,
            owner_id.to_string(),
            household_id.to_string(),
            doc_id.to_string(),
        );
        let now = Utc::now();
        let (created_at, next_rev) = if let Some(existing) = st.pw_docs.get(&key) {
            if let Some(exp) = expected_revision {
                if exp != existing.revision {
                    return Err(NamiError::Conflict(format!(
                        "Revision conflict on '{doc_id}': expected {exp}, current {}.",
                        existing.revision
                    )));
                }
            }
            (existing.created_at, existing.revision.saturating_add(1))
        } else {
            if let Some(exp) = expected_revision {
                if exp != 0 {
                    return Err(NamiError::Conflict(format!(
                        "Revision conflict on new document '{doc_id}': expected {exp}, current 0."
                    )));
                }
            }
            (now, 1)
        };
        st.pw_docs.insert(
            key,
            PersonalWealthStoredDoc {
                doc_id: doc_id.to_string(),
                collection,
                owner_id: owner_id.to_string(),
                household_id: household_id.to_string(),
                revision: next_rev,
                schema_version: PERSONAL_WEALTH_SCHEMA_VERSION,
                payload: encoded_payload,
                created_at,
                updated_at: now,
            },
        );
        Ok(next_rev)
    }

    async fn pw_get_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
    ) -> Result<Option<PersonalWealthStoredDoc>> {
        validate_pw_identifiers(doc_id, owner_id, household_id)?;
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (
            collection,
            owner_id.to_string(),
            household_id.to_string(),
            doc_id.to_string(),
        );
        let Some(doc) = st.pw_docs.get(&key) else {
            return Ok(None);
        };
        let (ver, plain, _) = decode_pw_payload(
            self.cipher.as_ref(),
            collection,
            owner_id,
            household_id,
            doc_id,
            doc.schema_version,
            &doc.payload,
        )?;
        let mut copy = doc.clone();
        copy.schema_version = ver;
        copy.payload = plain;
        Ok(Some(copy))
    }

    async fn pw_list_docs(
        &self,
        collection: PersonalWealthCollection,
        owner_id: &str,
        household_id: &str,
        limit: usize,
    ) -> Result<Vec<PersonalWealthStoredDoc>> {
        validate_document_id(owner_id)?;
        validate_document_id(household_id)?;
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for ((col, ow, hh, _), doc) in &st.pw_docs {
            if *col != collection || ow != owner_id || hh != household_id {
                continue;
            }
            let (ver, plain, _) = decode_pw_payload(
                self.cipher.as_ref(),
                collection,
                owner_id,
                household_id,
                &doc.doc_id,
                doc.schema_version,
                &doc.payload,
            )?;
            let mut copy = doc.clone();
            copy.schema_version = ver;
            copy.payload = plain;
            out.push(copy);
        }
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.doc_id.cmp(&b.doc_id))
        });
        out.truncate(limit);
        Ok(out)
    }

    async fn pw_delete_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
        expected_revision: Option<u64>,
    ) -> Result<bool> {
        validate_pw_identifiers(doc_id, owner_id, household_id)?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (
            collection,
            owner_id.to_string(),
            household_id.to_string(),
            doc_id.to_string(),
        );
        let Some(existing) = st.pw_docs.get(&key) else {
            return Ok(false);
        };
        if let Some(exp) = expected_revision {
            if exp != existing.revision {
                return Err(NamiError::Conflict(format!(
                    "Revision conflict deleting '{doc_id}': expected {exp}, current {}.",
                    existing.revision
                )));
            }
        }
        st.pw_docs.shift_remove(&key);
        Ok(true)
    }

    async fn pw_export_household(&self, owner_id: &str, household_id: &str) -> Result<Value> {
        let mut by_col = IndexMap::new();
        for col in PersonalWealthCollection::ALL {
            let docs = self
                .pw_list_docs(col, owner_id, household_id, usize::MAX)
                .await?;
            by_col.insert(col, docs);
        }
        Ok(build_export_bundle(owner_id, household_id, by_col))
    }

    async fn pw_restore_household(
        &self,
        owner_id: &str,
        household_id: &str,
        bundle: &Value,
    ) -> Result<PersonalWealthRestoreSummary> {
        let validated = parse_and_validate_restore_bundle(owner_id, household_id, bundle)?;
        let mut summary = PersonalWealthRestoreSummary::default();
        for (col, doc_id, _ver, payload, migrated) in validated {
            self.pw_upsert_doc(col, &doc_id, owner_id, household_id, None, &payload)
                .await?;
            *summary
                .restored_counts
                .entry(col.as_collection_name().to_string())
                .or_insert(0) += 1;
            summary.total_restored += 1;
            if migrated {
                summary.migrated_docs += 1;
            }
        }
        Ok(summary)
    }

    async fn save_analysis_run(&self, record: &AnalysisRunRecord) -> Result<String> {
        validate_document_id(&record.run_id)?;
        let val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize analysis run: {e}")))?;
        check_doc_size(&val, "Analysis run")?;
        let mut st = self.state.lock().expect("in-memory store lock");
        if st.analysis_runs.contains_key(&record.run_id) {
            return Err(NamiError::Validation(format!(
                "Analysis run '{}' already exists and is immutable; create a child branch instead.",
                record.run_id
            )));
        }
        st.analysis_runs
            .insert(record.run_id.clone(), record.clone());
        Ok(record.run_id.clone())
    }

    async fn get_analysis_run(
        &self,
        owner_id: &str,
        run_id: &str,
    ) -> Result<Option<AnalysisRunRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let now = Utc::now();
        Ok(st
            .analysis_runs
            .get(run_id)
            .filter(|r| r.owner_id == owner_id && r.expires_at.is_none_or(|e| e > now))
            .cloned())
    }

    async fn list_analysis_runs(
        &self,
        owner_id: &str,
        analysis_id: Option<&str>,
    ) -> Result<Vec<AnalysisRunRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let now = Utc::now();
        let mut out: Vec<AnalysisRunRecord> = st
            .analysis_runs
            .values()
            .filter(|r| {
                r.owner_id == owner_id
                    && r.expires_at.is_none_or(|e| e > now)
                    && analysis_id.is_none_or(|aid| r.analysis_id == aid)
            })
            .cloned()
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(out)
    }

    async fn delete_analysis_run(&self, owner_id: &str, run_id: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        if st
            .analysis_runs
            .get(run_id)
            .is_some_and(|r| r.owner_id == owner_id)
        {
            st.analysis_runs.shift_remove(run_id);
        }
        Ok(())
    }

    async fn save_analysis_thread(
        &self,
        record: &AnalysisThreadRecord,
        expected_version: Option<u64>,
    ) -> Result<AnalysisThreadRecord> {
        validate_document_id(&record.analysis_id)?;
        let mut st = self.state.lock().expect("in-memory store lock");
        let existing = st
            .analysis_threads
            .get(&record.analysis_id)
            .filter(|t| t.owner_id == record.owner_id)
            .cloned();
        if let Some(exp) = expected_version {
            let current_ver = existing.as_ref().map(|e| e.version).unwrap_or(0);
            if current_ver != exp {
                return Err(NamiError::Validation(format!(
                    "Analysis thread '{}' was updated in another tab or client (expected version {}, current {}). Reload or specify the latest parent run.",
                    record.analysis_id, exp, current_ver
                )));
            }
        }
        let mut next = record.clone();
        next.version = existing
            .map(|e| e.version + 1)
            .unwrap_or(record.version.max(1));
        next.updated_at = Utc::now();
        st.analysis_threads
            .insert(next.analysis_id.clone(), next.clone());
        Ok(next)
    }

    async fn get_analysis_thread(
        &self,
        owner_id: &str,
        analysis_id: &str,
    ) -> Result<Option<AnalysisThreadRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st
            .analysis_threads
            .get(analysis_id)
            .filter(|t| t.owner_id == owner_id)
            .cloned())
    }

    async fn list_analysis_threads(&self, owner_id: &str) -> Result<Vec<AnalysisThreadRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        let mut out: Vec<AnalysisThreadRecord> = st
            .analysis_threads
            .values()
            .filter(|t| t.owner_id == owner_id)
            .cloned()
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        Ok(out)
    }

    async fn delete_analysis_thread(&self, owner_id: &str, analysis_id: &str) -> Result<()> {
        let mut st = self.state.lock().expect("in-memory store lock");
        if st
            .analysis_threads
            .get(analysis_id)
            .is_some_and(|t| t.owner_id == owner_id)
        {
            st.analysis_threads.shift_remove(analysis_id);
        }
        Ok(())
    }

    async fn save_sizing_preview(&self, record: &SizingPreviewRecord) -> Result<()> {
        validate_document_id(&record.preview_id)?;
        let mut st = self.state.lock().expect("in-memory store lock");
        st.analysis_previews
            .insert(record.preview_id.clone(), record.clone());
        Ok(())
    }

    async fn get_sizing_preview(
        &self,
        owner_id: &str,
        preview_id: &str,
    ) -> Result<Option<SizingPreviewRecord>> {
        let st = self.state.lock().expect("in-memory store lock");
        Ok(st
            .analysis_previews
            .get(preview_id)
            .filter(|p| p.owner_id == owner_id)
            .cloned())
    }
}
