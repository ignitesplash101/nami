use super::*;

/// Write precondition: the document is still the one that was read.
fn unchanged_since(read: &FirestoreDocument) -> Value {
    match &read.update_time {
        Some(time) => serde_json::json!({ "updateTime": time }),
        None => serde_json::json!({ "exists": true }),
    }
}

#[async_trait]
impl PersistenceStore for FirestoreRestStore {
    async fn save_scenario(&self, record: &SavedScenarioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize scenario: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected scenario JSON object".to_string()))?;
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_SCENARIOS, obj, SCENARIO_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Saved scenario")?;
        self.create_document(COL_SCENARIOS, obj).await
    }

    async fn get_scenario(&self, id: &str) -> Result<Option<SavedScenarioRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_SCENARIOS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        let doc_id = doc_id_from_name(&doc.name);
        self.decrypt_sensitive_fields_with_doc(
            COL_SCENARIOS,
            Some(&doc_id),
            &mut map,
            SCENARIO_SENSITIVE_FIELDS,
        )?;
        map.insert("id".to_string(), Value::String(doc_id));
        let rec: SavedScenarioRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!("Failed to decode saved scenario '{id}': {e}"))
        })?;
        Ok(Some(rec))
    }

    async fn list_scenarios(
        &self,
        tag: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SavedScenarioListItem>> {
        let mut sq = serde_json::json!({
            "from": [{ "collectionId": COL_SCENARIOS }],
            "orderBy": [{ "field": { "fieldPath": "created_at" }, "direction": "DESCENDING" }],
            "limit": limit as i64,
        });
        if let Some(t) = tag {
            sq["where"] = serde_json::json!({
                "fieldFilter": {
                    "field": { "fieldPath": "tags" },
                    "op": "ARRAY_CONTAINS",
                    "value": { "stringValue": t },
                }
            });
        }
        let docs = self.run_query(None, sq, true).await?;
        let mut items = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            let doc_id = doc_id_from_name(&doc.name);
            self.decrypt_sensitive_fields_with_doc(
                COL_SCENARIOS,
                Some(&doc_id),
                &mut map,
                SCENARIO_SENSITIVE_FIELDS,
            )?;
            map.insert("id".to_string(), Value::String(doc_id));
            if let Ok(rec) = serde_json::from_value::<SavedScenarioRecord>(Value::Object(map)) {
                items.push(to_list_item(&rec));
            }
        }
        Ok(items)
    }

    async fn delete_scenario(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_SCENARIOS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    async fn save_shared_snapshot(&self, record: &SharedSnapshotRecord) -> Result<String> {
        validate_document_id(&record.share_id)?;
        let val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize shared snapshot: {e}"))
        })?;
        check_doc_size(&val, "Shared snapshot")?;
        let obj = val.as_object().ok_or_else(|| {
            NamiError::Internal("Expected shared snapshot JSON object".to_string())
        })?;
        let rel = format!(
            "{COL_SHARES}/{}",
            percent_encode_component(&record.share_id)
        );
        self.upsert_document(&rel, obj).await?;
        Ok(record.share_id.clone())
    }

    async fn get_shared_snapshot(&self, share_id: &str) -> Result<Option<SharedSnapshotRecord>> {
        if validate_document_id(share_id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_SHARES}/{}", percent_encode_component(share_id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let map = firestore_fields_to_json(&doc.fields);
        let rec: SharedSnapshotRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode shared snapshot '{share_id}': {e}"
                ))
            })?;
        if Utc::now() > rec.expires_at {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn create_portfolio(&self, record: &SavedPortfolioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize portfolio: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected portfolio JSON object".to_string()))?;
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_PORTFOLIOS, obj, PORTFOLIO_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Saved portfolio")?;
        self.create_document(COL_PORTFOLIOS, obj).await
    }

    async fn get_portfolio(&self, id: &str) -> Result<Option<SavedPortfolioRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_PORTFOLIOS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_PORTFOLIOS, &mut map, PORTFOLIO_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: SavedPortfolioRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode portfolio '{id}': {e}"))
            })?;
        Ok(Some(rec))
    }

    async fn list_portfolios(&self) -> Result<Vec<SavedPortfolioRecord>> {
        let sq = serde_json::json!({
            "from": [{ "collectionId": COL_PORTFOLIOS }],
            "orderBy": [{ "field": { "fieldPath": "created_at" }, "direction": "DESCENDING" }],
            "limit": 200,
        });
        let docs = self.run_query(None, sq, false).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_PORTFOLIOS, &mut map, PORTFOLIO_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: SavedPortfolioRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode portfolio: {e}"))
                })?;
            out.push(rec);
        }
        Ok(out)
    }

    async fn update_portfolio(&self, id: &str, record: &SavedPortfolioRecord) -> Result<()> {
        validate_document_id(id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize portfolio: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected portfolio JSON object".to_string()))?;
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_PORTFOLIOS, obj, PORTFOLIO_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Saved portfolio")?;
        let rel = format!("{COL_PORTFOLIOS}/{}", percent_encode_component(id));
        self.update_existing_document(&rel, obj, &format!("Unknown portfolio '{id}'"))
            .await
    }

    async fn delete_portfolio(&self, id: &str) -> Result<usize> {
        validate_document_id(id)?;
        let snap_col = format!(
            "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}",
            percent_encode_component(id)
        );
        let snap_docs = self.list_all_documents(&snap_col).await?;
        let mut deleted_snaps = 0_usize;
        let mut batch: Vec<Value> = Vec::new();
        for sdoc in snap_docs {
            batch.push(serde_json::json!({ "delete": sdoc.name }));
            deleted_snaps += 1;
            if batch.len() >= BATCH_LIMIT {
                let ops = std::mem::take(&mut batch);
                let ok = self.commit_writes(None, ops).await?;
                if !ok {
                    return Err(NamiError::StoreUnavailable(
                        "Document store delete_portfolio batch commit conflicted".to_string(),
                    ));
                }
            }
        }
        let rel_raw = format!("{COL_PORTFOLIOS}/{id}");
        batch.push(serde_json::json!({ "delete": self.doc_resource_name(&rel_raw) }));
        let ok = self.commit_writes(None, batch).await?;
        if !ok {
            return Err(NamiError::StoreUnavailable(
                "Document store delete_portfolio commit conflicted".to_string(),
            ));
        }
        Ok(deleted_snaps)
    }

    async fn save_snapshot(
        &self,
        portfolio_id: &str,
        record: &PortfolioSnapshotRecord,
    ) -> Result<String> {
        validate_document_id(portfolio_id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize snapshot: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected snapshot JSON object".to_string()))?;
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_SNAPSHOTS, obj, SNAPSHOT_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Portfolio snapshot")?;
        let col = format!(
            "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}",
            percent_encode_component(portfolio_id)
        );
        self.create_document(&col, obj).await
    }

    async fn get_snapshot(
        &self,
        portfolio_id: &str,
        snapshot_id: &str,
    ) -> Result<Option<PortfolioSnapshotRecord>> {
        if validate_document_id(portfolio_id).is_err() || validate_document_id(snapshot_id).is_err()
        {
            return Ok(None);
        }
        let rel = format!(
            "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}/{}",
            percent_encode_component(portfolio_id),
            percent_encode_component(snapshot_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        map.insert(
            "portfolio_id".to_string(),
            Value::String(portfolio_id.to_string()),
        );
        let rec: PortfolioSnapshotRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode snapshot '{snapshot_id}': {e}"
                ))
            })?;
        Ok(Some(rec))
    }

    async fn list_snapshots(&self, portfolio_id: &str) -> Result<Vec<PortfolioSnapshotRecord>> {
        if validate_document_id(portfolio_id).is_err() {
            return Ok(Vec::new());
        }
        let parent = format!(
            "{COL_PORTFOLIOS}/{}",
            percent_encode_component(portfolio_id)
        );
        let sq = serde_json::json!({
            "from": [{ "collectionId": COL_SNAPSHOTS }],
            "orderBy": [{ "field": { "fieldPath": "as_of_date" }, "direction": "DESCENDING" }],
            "limit": 500,
        });
        let docs = self.run_query(Some(&parent), sq, false).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut map, SNAPSHOT_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            map.insert(
                "portfolio_id".to_string(),
                Value::String(portfolio_id.to_string()),
            );
            let rec: PortfolioSnapshotRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode snapshot: {e}"))
                })?;
            out.push(rec);
        }
        // The query breaks `as_of_date` ties by random document ID; a second `orderBy` field would
        // need a composite index.
        out.sort_by_key(|s| std::cmp::Reverse((s.as_of_date, s.created_at)));
        Ok(out)
    }

    async fn delete_snapshot(&self, portfolio_id: &str, snapshot_id: &str) -> Result<()> {
        validate_document_id(portfolio_id)?;
        validate_document_id(snapshot_id)?;
        let rel = format!(
            "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}/{}",
            percent_encode_component(portfolio_id),
            percent_encode_component(snapshot_id)
        );
        self.delete_document(&rel).await
    }

    async fn save_oauth_client(&self, record: &OAuthClientRecord) -> Result<()> {
        validate_document_id(&record.client_id)?;
        let val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize OAuth client: {e}")))?;
        let obj = val
            .as_object()
            .ok_or_else(|| NamiError::Internal("Expected OAuth client JSON object".to_string()))?;
        let rel = format!(
            "{COL_OAUTH_CLIENTS}/{}",
            percent_encode_component(&record.client_id)
        );
        self.upsert_document(&rel, obj).await
    }

    async fn get_oauth_client(&self, client_id: &str) -> Result<Option<OAuthClientRecord>> {
        if validate_document_id(client_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_OAUTH_CLIENTS}/{}",
            percent_encode_component(client_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let map = firestore_fields_to_json(&doc.fields);
        let rec: OAuthClientRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!("Failed to decode OAuth client '{client_id}': {e}"))
        })?;
        Ok(Some(rec))
    }

    async fn delete_oauth_client(&self, client_id: &str) -> Result<bool> {
        if validate_document_id(client_id).is_err() {
            return Ok(false);
        }
        let rel = format!(
            "{COL_OAUTH_CLIENTS}/{}",
            percent_encode_component(client_id)
        );
        let existed = self.get_document_raw(&rel, None).await?.is_some();
        if existed {
            self.delete_document(&rel).await?;
        }
        Ok(existed)
    }

    async fn count_oauth_clients(&self) -> Result<usize> {
        let docs = self.list_all_documents(COL_OAUTH_CLIENTS).await?;
        Ok(docs.len())
    }

    async fn list_oauth_clients(&self) -> Result<Vec<OAuthClientRecord>> {
        let docs = self.list_all_documents(COL_OAUTH_CLIENTS).await?;
        docs.iter()
            .map(|doc| {
                let map = firestore_fields_to_json(&doc.fields);
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode an OAuth client: {e}"))
                })
            })
            .collect()
    }

    async fn save_oauth_code(&self, record: &OAuthAuthCodeRecord) -> Result<()> {
        validate_document_id(&record.code_hash)?;
        let val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize OAuth code: {e}")))?;
        let obj = val
            .as_object()
            .ok_or_else(|| NamiError::Internal("Expected OAuth code JSON object".to_string()))?;
        let rel = format!(
            "{COL_OAUTH_CODES}/{}",
            percent_encode_component(&record.code_hash)
        );
        self.upsert_document(&rel, obj).await
    }

    async fn consume_oauth_code(&self, code_hash: &str) -> Result<Option<OAuthAuthCodeRecord>> {
        if validate_document_id(code_hash).is_err() {
            return Ok(None);
        }
        let rel_url = format!("{COL_OAUTH_CODES}/{}", percent_encode_component(code_hash));
        let rel_raw = format!("{COL_OAUTH_CODES}/{code_hash}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let doc = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(Some(doc)) => doc,
                Ok(None) => {
                    self.rollback_transaction(&tx).await;
                    return Ok(None);
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let map = firestore_fields_to_json(&doc.fields);
            let rec: OAuthAuthCodeRecord = match serde_json::from_value(Value::Object(map)) {
                Ok(r) => r,
                Err(e) => {
                    self.rollback_transaction(&tx).await;
                    return Err(NamiError::StoreUnavailable(format!(
                        "Failed to decode OAuth code: {e}"
                    )));
                }
            };
            let delete_write = serde_json::json!({ "delete": self.doc_resource_name(&rel_raw) });
            match self.commit_writes(Some(&tx), vec![delete_write]).await {
                Ok(true) => {
                    if Utc::now() > rec.expires_at {
                        return Ok(None);
                    }
                    return Ok(Some(rec));
                }
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Document store consume_oauth_code transaction aborted after retries".to_string(),
        ))
    }

    async fn reserve_budget(
        &self,
        day: &str,
        amount: f64,
        cap: f64,
        count_run: bool,
    ) -> Result<bool> {
        validate_document_id(day)?;
        let rel_url = format!("{COL_USAGE}/{}", percent_encode_component(day));
        let rel_raw = format!("{COL_USAGE}/{day}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = existing
                .map(|d| parse_usage_doc(&firestore_fields_to_json(&d.fields)))
                .unwrap_or_default();

            if usage.spent + usage.reserved + amount > cap {
                self.rollback_transaction(&tx).await;
                return Ok(false);
            }

            let mut update = Map::new();
            update.insert(
                "reserved".to_string(),
                serde_json::json!(usage.reserved + amount),
            );
            let mask: Vec<&str> = if count_run {
                update.insert("runs".to_string(), serde_json::json!(usage.runs + 1));
                vec!["reserved", "runs"]
            } else {
                vec!["reserved"]
            };

            let write = self.build_merge_write(&rel_raw, &update, Some(&mask));
            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(true),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore reserve_budget transaction aborted after retries".to_string(),
        ))
    }

    async fn settle_budget(
        &self,
        day: &str,
        reserved: f64,
        actual: f64,
        tokens_in: u64,
        tokens_out: u64,
    ) -> Result<()> {
        validate_document_id(day)?;
        let rel_url = format!("{COL_USAGE}/{}", percent_encode_component(day));
        let rel_raw = format!("{COL_USAGE}/{day}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = existing
                .map(|d| parse_usage_doc(&firestore_fields_to_json(&d.fields)))
                .unwrap_or_default();

            let mut update = Map::new();
            update.insert(
                "reserved".to_string(),
                serde_json::json!((usage.reserved - reserved).max(0.0)),
            );
            update.insert("spent".to_string(), serde_json::json!(usage.spent + actual));
            update.insert(
                "tokens_in".to_string(),
                serde_json::json!(usage.tokens_in + tokens_in),
            );
            update.insert(
                "tokens_out".to_string(),
                serde_json::json!(usage.tokens_out + tokens_out),
            );
            update.insert("calls".to_string(), serde_json::json!(usage.calls + 1));

            let write = self.build_merge_write(
                &rel_raw,
                &update,
                Some(&["reserved", "spent", "tokens_in", "tokens_out", "calls"]),
            );
            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(()),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore settle_budget transaction aborted after retries".to_string(),
        ))
    }

    async fn increment_daily_run(&self, day: &str) -> Result<u64> {
        validate_document_id(day)?;
        let rel_url = format!("{COL_USAGE}/{}", percent_encode_component(day));
        let rel_raw = format!("{COL_USAGE}/{day}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = existing
                .map(|d| parse_usage_doc(&firestore_fields_to_json(&d.fields)))
                .unwrap_or_default();
            let next_runs = usage.runs + 1;

            let mut update = Map::new();
            update.insert("runs".to_string(), serde_json::json!(next_runs));
            let write = self.build_merge_write(&rel_raw, &update, Some(&["runs"]));
            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(next_runs),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore increment_daily_run transaction aborted after retries".to_string(),
        ))
    }

    async fn usage_daily(&self, day: &str) -> Result<DailyUsageDoc> {
        validate_document_id(day)?;
        let rel = format!("{COL_USAGE}/{}", percent_encode_component(day));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(DailyUsageDoc::default());
        };
        Ok(parse_usage_doc(&firestore_fields_to_json(&doc.fields)))
    }

    async fn usage_daily_batch(&self, days: &[String]) -> Result<HashMap<String, DailyUsageDoc>> {
        if days.is_empty() {
            return Ok(HashMap::new());
        }
        for d in days {
            validate_document_id(d)?;
        }
        let token = self.bearer().await?;
        let url = format!("{}:batchGet", self.docs_base_url());
        let doc_names: Vec<String> = days
            .iter()
            .map(|d| self.doc_resource_name(&format!("{COL_USAGE}/{d}")))
            .collect();
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&serde_json::json!({ "documents": doc_names }))
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store batchGet request failed");
                NamiError::StoreUnavailable("Document store batchGet request failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store batchGet returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store batchGet returned HTTP {status}"
            )));
        }

        let bytes = read_bytes_limited(resp, MAX_HTTP_BODY_BYTES)
            .await
            .map_err(|e| {
                NamiError::StoreUnavailable(format!("Document store batchGet read failed: {e}"))
            })?;
        let rows: Vec<BatchGetRow> = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore batchGet decode failed: {e}"))
        })?;
        let mut out = HashMap::with_capacity(days.len());
        for row in rows {
            if let Some(doc) = row.found {
                let id = doc_id_from_name(&doc.name);
                out.insert(id, parse_usage_doc(&firestore_fields_to_json(&doc.fields)));
            } else if let Some(missing) = row.missing {
                let id = doc_id_from_name(&missing);
                out.insert(id, DailyUsageDoc::default());
            }
        }
        Ok(out)
    }

    async fn unlock_failure_count(&self, key: &str, window_seconds: u64) -> Result<u32> {
        validate_document_id(key)?;
        let rel = format!("{COL_THROTTLE}/{}", percent_encode_component(key));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(0);
        };
        let (count, window_start) = parse_throttle_doc(&firestore_fields_to_json(&doc.fields));
        if window_expired(window_start, window_seconds) {
            return Ok(0);
        }
        Ok(count)
    }

    async fn record_failed_unlock(&self, key: &str, window_seconds: u64) -> Result<u32> {
        validate_document_id(key)?;
        let rel_url = format!("{COL_THROTTLE}/{}", percent_encode_component(key));
        let rel_raw = format!("{COL_THROTTLE}/{key}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let (cur_count, window_start) = existing
                .map(|d| parse_throttle_doc(&firestore_fields_to_json(&d.fields)))
                .unwrap_or((0, None));

            let (new_count, write) =
                if cur_count == 0 || window_expired(window_start, window_seconds) {
                    let mut fields = Map::new();
                    fields.insert("count".to_string(), serde_json::json!(1));
                    fields.insert(
                        "window_start".to_string(),
                        Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)),
                    );
                    (1_u32, self.build_merge_write(&rel_raw, &fields, None))
                } else {
                    let next = cur_count + 1;
                    let mut fields = Map::new();
                    fields.insert("count".to_string(), serde_json::json!(next));
                    (
                        next,
                        self.build_merge_write(&rel_raw, &fields, Some(&["count"])),
                    )
                };

            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(new_count),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore record_failed_unlock transaction aborted after retries".to_string(),
        ))
    }

    async fn clear_unlock_failures(&self, key: &str) -> Result<()> {
        validate_document_id(key)?;
        let rel = format!("{COL_THROTTLE}/{}", percent_encode_component(key));
        self.delete_document(&rel).await
    }

    async fn write_audit(&self, entry: &AuditEntry) -> Result<()> {
        let val = serde_json::to_value(entry)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize audit entry: {e}")))?;
        let obj = val
            .as_object()
            .ok_or_else(|| NamiError::Internal("Expected audit JSON object".to_string()))?;
        let _ = self.create_document(COL_AUDIT, obj).await?;
        Ok(())
    }

    async fn list_audit(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let sq = serde_json::json!({
            "from": [{ "collectionId": COL_AUDIT }],
            "orderBy": [{ "field": { "fieldPath": "at" }, "direction": "DESCENDING" }],
            "limit": limit as i64,
        });
        let docs = self.run_query(None, sq, false).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let map = firestore_fields_to_json(&doc.fields);
            let entry: AuditEntry = serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode audit entry: {e}"))
            })?;
            out.push(entry);
        }
        Ok(out)
    }

    async fn export_all(&self) -> Result<Value> {
        let scenario_docs = self.list_all_documents(COL_SCENARIOS).await?;
        let mut scenarios = Vec::with_capacity(scenario_docs.len());
        for doc in scenario_docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            scenarios.push(Value::Object(map));
        }

        let portfolio_docs = self.list_all_documents(COL_PORTFOLIOS).await?;
        let mut portfolios = Vec::with_capacity(portfolio_docs.len());
        for pdoc in portfolio_docs {
            let pid = doc_id_from_name(&pdoc.name);
            let mut pmap = firestore_fields_to_json(&pdoc.fields);
            self.decrypt_sensitive_fields(COL_PORTFOLIOS, &mut pmap, PORTFOLIO_SENSITIVE_FIELDS)?;
            pmap.insert("id".to_string(), Value::String(pid.clone()));
            let snap_col = format!(
                "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}",
                percent_encode_component(&pid)
            );
            let snap_docs = self.list_all_documents(&snap_col).await?;
            let mut snaps = Vec::with_capacity(snap_docs.len());
            for sdoc in snap_docs {
                let mut smap = firestore_fields_to_json(&sdoc.fields);
                self.decrypt_sensitive_fields(COL_SNAPSHOTS, &mut smap, SNAPSHOT_SENSITIVE_FIELDS)?;
                smap.insert(
                    "id".to_string(),
                    Value::String(doc_id_from_name(&sdoc.name)),
                );
                snaps.push(Value::Object(smap));
            }
            pmap.insert("snapshots".to_string(), Value::Array(snaps));
            portfolios.push(Value::Object(pmap));
        }

        let groups = self.list_groups().await.unwrap_or_default();
        let tags = self.list_tags().await.unwrap_or_default();
        let tag_rules = self.list_tag_rules().await.unwrap_or_default();
        let instruments = self.list_instruments().await.unwrap_or_default();
        let transactions = self.list_transactions(None).await.unwrap_or_default();
        let optimizations = self.list_optimizations().await.unwrap_or_default();
        let what_ifs = self.list_what_ifs().await.unwrap_or_default();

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
        let mut scenarios = 0_usize;
        let mut portfolios = 0_usize;
        let mut snapshots = 0_usize;
        let mut batch: Vec<Value> = Vec::new();

        async fn flush(store: &FirestoreRestStore, batch: &mut Vec<Value>) -> Result<()> {
            if !batch.is_empty() {
                let ops = std::mem::take(batch);
                let ok = store.commit_writes(None, ops).await?;
                if !ok {
                    return Err(NamiError::StoreUnavailable(
                        "Firestore purge batch commit conflicted".to_string(),
                    ));
                }
            }
            Ok(())
        }

        for doc in self.list_all_documents(COL_SCENARIOS).await? {
            batch.push(serde_json::json!({ "delete": doc.name }));
            scenarios += 1;
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for pdoc in self.list_all_documents(COL_PORTFOLIOS).await? {
            let pid = doc_id_from_name(&pdoc.name);
            let snap_col = format!(
                "{COL_PORTFOLIOS}/{}/{COL_SNAPSHOTS}",
                percent_encode_component(&pid)
            );
            for sdoc in self.list_all_documents(&snap_col).await? {
                batch.push(serde_json::json!({ "delete": sdoc.name }));
                snapshots += 1;
                if batch.len() >= BATCH_LIMIT {
                    flush(self, &mut batch).await?;
                }
            }
            batch.push(serde_json::json!({ "delete": pdoc.name }));
            portfolios += 1;
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for sdoc in self.list_all_documents(COL_SHARES).await? {
            batch.push(serde_json::json!({ "delete": sdoc.name }));
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for odoc in self.list_all_documents(COL_OAUTH_CLIENTS).await? {
            batch.push(serde_json::json!({ "delete": odoc.name }));
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for cdoc in self.list_all_documents(COL_OAUTH_CODES).await? {
            batch.push(serde_json::json!({ "delete": cdoc.name }));
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for gdoc in self.list_all_documents(COL_GROUPS).await? {
            let gid = doc_id_from_name(&gdoc.name);
            let snap_col = format!(
                "{COL_GROUPS}/{}/{COL_SNAPSHOTS}",
                percent_encode_component(&gid)
            );
            for sdoc in self.list_all_documents(&snap_col).await? {
                batch.push(serde_json::json!({ "delete": sdoc.name }));
                if batch.len() >= BATCH_LIMIT {
                    flush(self, &mut batch).await?;
                }
            }
            batch.push(serde_json::json!({ "delete": gdoc.name }));
            if batch.len() >= BATCH_LIMIT {
                flush(self, &mut batch).await?;
            }
        }

        for col in [
            COL_TAGS,
            COL_TAG_RULES,
            COL_INSTRUMENTS,
            COL_TRANSACTIONS,
            COL_OPTIMIZATIONS,
            COL_WHAT_IFS,
            COL_PS_SCENARIO_SETS,
            COL_PS_RUNS,
            COL_PS_FORECASTS,
            COL_ANALYSIS_RUNS,
            COL_ANALYSIS_THREADS,
            COL_ANALYSIS_PREVIEWS,
            "pw_households",
            "pw_accounts",
            "pw_snapshots",
            "pw_cashflows",
            "pw_goals",
            "pw_plans",
            "pw_runs",
            "pw_imports",
        ] {
            for doc in self.list_all_documents(col).await? {
                batch.push(serde_json::json!({ "delete": doc.name }));
                if batch.len() >= BATCH_LIMIT {
                    flush(self, &mut batch).await?;
                }
            }
        }

        flush(self, &mut batch).await?;

        Ok(PurgeResponse {
            scenarios,
            portfolios,
            snapshots,
        })
    }

    async fn ping(&self) -> Result<()> {
        let token = self.bearer().await?;
        let url = format!("{}?pageSize=1", self.doc_url(COL_PORTFOLIOS));
        let resp = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store ping failed");
                NamiError::StoreUnavailable("Document store ping failed.".to_string())
            })?;

        if resp.status().is_success() {
            Ok(())
        } else {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store ping returned error status");
            Err(NamiError::StoreUnavailable(format!(
                "Document store ping returned HTTP {status}"
            )))
        }
    }

    // -----------------------------------------------------------------------
    // Portfolio groups & group snapshots (Phase 3)
    // -----------------------------------------------------------------------

    async fn create_group(&self, record: &PortfolioGroupRecord) -> Result<String> {
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize portfolio group: {e}"))
        })?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected group JSON object".to_string()))?;
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Portfolio group")?;
        self.create_document(COL_GROUPS, obj).await
    }

    async fn get_group(&self, id: &str) -> Result<Option<PortfolioGroupRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_GROUPS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: PortfolioGroupRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode group '{id}': {e}"))
            })?;
        Ok(Some(rec))
    }

    async fn list_groups(&self) -> Result<Vec<PortfolioGroupRecord>> {
        let docs = self.list_all_documents(COL_GROUPS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: PortfolioGroupRecord = serde_json::from_value(Value::Object(map))
                .map_err(|e| NamiError::StoreUnavailable(format!("Failed to decode group: {e}")))?;
            out.push(rec);
        }
        out.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(out)
    }

    async fn update_group(&self, id: &str, record: &PortfolioGroupRecord) -> Result<()> {
        validate_document_id(id)?;
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize portfolio group: {e}"))
        })?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected group JSON object".to_string()))?;
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Portfolio group")?;
        let rel = format!("{COL_GROUPS}/{}", percent_encode_component(id));
        self.update_existing_document(&rel, obj, &format!("Unknown portfolio group '{id}'"))
            .await
    }

    async fn delete_group(&self, id: &str) -> Result<usize> {
        validate_document_id(id)?;
        let snap_col = format!(
            "{COL_GROUPS}/{}/{COL_SNAPSHOTS}",
            percent_encode_component(id)
        );
        let snap_docs = self.list_all_documents(&snap_col).await?;
        let mut deleted_snaps = 0_usize;
        let mut batch: Vec<Value> = Vec::new();
        for sdoc in snap_docs {
            batch.push(serde_json::json!({ "delete": sdoc.name }));
            deleted_snaps += 1;
            if batch.len() >= BATCH_LIMIT {
                let ops = std::mem::take(&mut batch);
                let ok = self.commit_writes(None, ops).await?;
                if !ok {
                    return Err(NamiError::StoreUnavailable(
                        "Document store delete_group batch commit conflicted".to_string(),
                    ));
                }
            }
        }
        let rel_raw = format!("{COL_GROUPS}/{id}");
        batch.push(serde_json::json!({ "delete": self.doc_resource_name(&rel_raw) }));
        let ok = self.commit_writes(None, batch).await?;
        if !ok {
            return Err(NamiError::StoreUnavailable(
                "Document store delete_group commit conflicted".to_string(),
            ));
        }
        Ok(deleted_snaps)
    }

    async fn save_group_snapshot(
        &self,
        group_id: &str,
        record: &GroupSnapshotRecord,
    ) -> Result<String> {
        validate_document_id(group_id)?;
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize group snapshot: {e}")))?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected group snapshot JSON object".to_string())
        })?;
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_SNAPSHOTS, obj, GROUP_SNAPSHOT_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Group snapshot")?;
        let col = format!(
            "{COL_GROUPS}/{}/{COL_SNAPSHOTS}",
            percent_encode_component(group_id)
        );
        self.create_document(&col, obj).await
    }

    async fn list_group_snapshots(&self, group_id: &str) -> Result<Vec<GroupSnapshotRecord>> {
        if validate_document_id(group_id).is_err() {
            return Ok(Vec::new());
        }
        let col = format!(
            "{COL_GROUPS}/{}/{COL_SNAPSHOTS}",
            percent_encode_component(group_id)
        );
        let docs = self.list_all_documents(&col).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            let doc_id = doc_id_from_name(&doc.name);
            self.decrypt_sensitive_fields_with_doc(
                COL_SNAPSHOTS,
                Some(&doc_id),
                &mut map,
                GROUP_SNAPSHOT_SENSITIVE_FIELDS,
            )?;
            map.insert("id".to_string(), Value::String(doc_id));
            map.insert("group_id".to_string(), Value::String(group_id.to_string()));
            let rec: GroupSnapshotRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode group snapshot: {e}"))
                })?;
            out.push(rec);
        }
        out.sort_by_key(|s| std::cmp::Reverse((s.as_of_date, s.created_at)));
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Tags & auto-classification rules (Phase 4)
    // -----------------------------------------------------------------------

    async fn save_tag(&self, record: &TagDefinition) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize tag: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected tag JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Tag definition")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!("{COL_TAGS}/{}", percent_encode_component(&explicit_id));
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_TAGS, obj).await
        }
    }

    async fn list_tags(&self) -> Result<Vec<TagDefinition>> {
        let docs = self.list_all_documents(COL_TAGS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: TagDefinition = serde_json::from_value(Value::Object(map))
                .map_err(|e| NamiError::StoreUnavailable(format!("Failed to decode tag: {e}")))?;
            out.push(rec);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn delete_tag(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_TAGS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    async fn save_tag_rule(&self, record: &TagRuleRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize tag rule: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected tag rule JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Tag rule")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!("{COL_TAG_RULES}/{}", percent_encode_component(&explicit_id));
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_TAG_RULES, obj).await
        }
    }

    async fn list_tag_rules(&self) -> Result<Vec<TagRuleRecord>> {
        let docs = self.list_all_documents(COL_TAG_RULES).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: TagRuleRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode tag rule: {e}"))
            })?;
            out.push(rec);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn delete_tag_rule(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_TAG_RULES}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    // -----------------------------------------------------------------------
    // Custom instrument registry & risk proxies (Phase 6)
    // -----------------------------------------------------------------------

    async fn save_instrument(&self, record: &InstrumentRecord) -> Result<String> {
        validate_document_id(&record.instrument_id)?;
        let val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize instrument: {e}")))?;
        check_doc_size(&val, "Instrument record")?;
        let obj = val
            .as_object()
            .ok_or_else(|| NamiError::Internal("Expected instrument JSON object".to_string()))?;
        let rel = format!(
            "{COL_INSTRUMENTS}/{}",
            percent_encode_component(&record.instrument_id)
        );
        self.upsert_document(&rel, obj).await?;
        Ok(record.instrument_id.clone())
    }

    async fn get_instrument(&self, instrument_id: &str) -> Result<Option<InstrumentRecord>> {
        if validate_document_id(instrument_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_INSTRUMENTS}/{}",
            percent_encode_component(instrument_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        map.insert(
            "instrument_id".to_string(),
            Value::String(doc_id_from_name(&doc.name)),
        );
        let rec: InstrumentRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!(
                "Failed to decode instrument '{instrument_id}': {e}"
            ))
        })?;
        Ok(Some(rec))
    }

    async fn list_instruments(&self) -> Result<Vec<InstrumentRecord>> {
        let docs = self.list_all_documents(COL_INSTRUMENTS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert(
                "instrument_id".to_string(),
                Value::String(doc_id_from_name(&doc.name)),
            );
            let rec: InstrumentRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode instrument: {e}"))
                })?;
            out.push(rec);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn delete_instrument(&self, instrument_id: &str) -> Result<()> {
        validate_document_id(instrument_id)?;
        let rel = format!(
            "{COL_INSTRUMENTS}/{}",
            percent_encode_component(instrument_id)
        );
        self.delete_document(&rel).await
    }

    // -----------------------------------------------------------------------
    // Transactions ledger (Phase 8)
    // -----------------------------------------------------------------------

    async fn save_transaction(&self, record: &TransactionRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize transaction: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected transaction JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_TRANSACTIONS, obj, TX_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Transaction record")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!(
                "{COL_TRANSACTIONS}/{}",
                percent_encode_component(&explicit_id)
            );
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_TRANSACTIONS, obj).await
        }
    }

    async fn list_transactions(
        &self,
        portfolio_id: Option<&str>,
    ) -> Result<Vec<TransactionRecord>> {
        let docs = self.list_all_documents(COL_TRANSACTIONS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_TRANSACTIONS, &mut map, TX_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: TransactionRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode transaction: {e}"))
                })?;
            if portfolio_id.is_none_or(|pid| rec.portfolio_id == pid) {
                out.push(rec);
            }
        }
        out.sort_by_key(|t| std::cmp::Reverse((t.trade_date, t.created_at)));
        Ok(out)
    }

    async fn delete_transaction(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_TRANSACTIONS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    // -----------------------------------------------------------------------
    // Saved optimizations & What-If scenarios (Phases 11 & 12)
    // -----------------------------------------------------------------------

    async fn save_optimization(&self, record: &SavedOptimizationRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize optimization: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected optimization JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_OPTIMIZATIONS, obj, OPT_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "Saved optimization")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!(
                "{COL_OPTIMIZATIONS}/{}",
                percent_encode_component(&explicit_id)
            );
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_OPTIMIZATIONS, obj).await
        }
    }

    async fn get_optimization(&self, id: &str) -> Result<Option<SavedOptimizationRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_OPTIMIZATIONS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_OPTIMIZATIONS, &mut map, OPT_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: SavedOptimizationRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode optimization '{id}': {e}"))
            })?;
        Ok(Some(rec))
    }

    async fn list_optimizations(&self) -> Result<Vec<SavedOptimizationRecord>> {
        let docs = self.list_all_documents(COL_OPTIMIZATIONS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_OPTIMIZATIONS, &mut map, OPT_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: SavedOptimizationRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode optimization: {e}"))
                })?;
            out.push(rec);
        }
        out.sort_by_key(|o| std::cmp::Reverse(o.created_at));
        Ok(out)
    }

    async fn delete_optimization(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_OPTIMIZATIONS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    async fn save_what_if(&self, record: &WhatIfScenarioRecord) -> Result<String> {
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize what-if: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected what-if JSON object".to_string()))?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        self.encrypt_sensitive_fields(COL_WHAT_IFS, obj, WHAT_IF_SENSITIVE_FIELDS)?;
        check_doc_size(&Value::Object(obj.clone()), "What-if scenario")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!("{COL_WHAT_IFS}/{}", percent_encode_component(&explicit_id));
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_WHAT_IFS, obj).await
        }
    }

    async fn get_what_if(&self, id: &str) -> Result<Option<WhatIfScenarioRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_WHAT_IFS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(COL_WHAT_IFS, &mut map, WHAT_IF_SENSITIVE_FIELDS)?;
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: WhatIfScenarioRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!("Failed to decode what-if '{id}': {e}"))
            })?;
        Ok(Some(rec))
    }

    async fn list_what_ifs(&self) -> Result<Vec<WhatIfScenarioRecord>> {
        let docs = self.list_all_documents(COL_WHAT_IFS).await?;
        let mut out = Vec::with_capacity(docs.len());
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            self.decrypt_sensitive_fields(COL_WHAT_IFS, &mut map, WHAT_IF_SENSITIVE_FIELDS)?;
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: WhatIfScenarioRecord =
                serde_json::from_value(Value::Object(map)).map_err(|e| {
                    NamiError::StoreUnavailable(format!("Failed to decode what-if: {e}"))
                })?;
            out.push(rec);
        }
        out.sort_by_key(|w| std::cmp::Reverse(w.created_at));
        Ok(out)
    }

    async fn delete_what_if(&self, id: &str) -> Result<()> {
        validate_document_id(id)?;
        let rel = format!("{COL_WHAT_IFS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await
    }

    // -----------------------------------------------------------------------
    // Experimental Admin-Only Predictive Stress Testing (Phase 71)
    // -----------------------------------------------------------------------

    async fn save_predictive_scenario_set(
        &self,
        record: &PredictiveScenarioSetRecord,
    ) -> Result<String> {
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive scenario set: {e}"))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected predictive scenario set JSON object".to_string())
        })?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Predictive scenario set")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!(
                "{COL_PS_SCENARIO_SETS}/{}",
                percent_encode_component(&explicit_id)
            );
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_PS_SCENARIO_SETS, obj).await
        }
    }

    async fn get_predictive_scenario_set(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveScenarioSetRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_PS_SCENARIO_SETS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let rec: PredictiveScenarioSetRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode predictive scenario set '{id}': {e}"
                ))
            })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn list_predictive_scenario_sets(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveScenarioSetRecord>> {
        let docs = self.list_all_documents(COL_PS_SCENARIO_SETS).await?;
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: PredictiveScenarioSetRecord = serde_json::from_value(Value::Object(map))
                .map_err(|e| {
                    NamiError::StoreUnavailable(format!(
                        "Failed to decode predictive scenario set: {e}"
                    ))
                })?;
            if rec.owner_id == owner_id {
                out.push(rec);
            }
        }
        out.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        out.truncate(limit);
        Ok(out)
    }

    async fn delete_predictive_scenario_set(&self, id: &str, owner_id: &str) -> Result<bool> {
        if self
            .get_predictive_scenario_set(id, owner_id)
            .await?
            .is_none()
        {
            return Ok(false);
        }
        let rel = format!("{COL_PS_SCENARIO_SETS}/{}", percent_encode_component(id));
        self.delete_document(&rel).await?;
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
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected predictive stress run JSON object".to_string())
        })?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        let doc_hint = (!explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok())
            .then_some(explicit_id.as_str());
        self.encrypt_sensitive_fields_with_doc(
            COL_PS_RUNS,
            doc_hint,
            obj,
            PS_RUN_SENSITIVE_FIELDS,
        )?;
        check_doc_size(&Value::Object(obj.clone()), "Predictive stress run")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!("{COL_PS_RUNS}/{}", percent_encode_component(&explicit_id));
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_PS_RUNS, obj).await
        }
    }

    async fn get_predictive_stress_run(
        &self,
        id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveStressRunRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_PS_RUNS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        let doc_id = doc_id_from_name(&doc.name);
        self.decrypt_sensitive_fields_with_doc(
            COL_PS_RUNS,
            Some(&doc_id),
            &mut map,
            PS_RUN_SENSITIVE_FIELDS,
        )?;
        map.insert("id".to_string(), Value::String(doc_id));
        match decode_predictive_run_json(Value::Object(map)) {
            Ok(rec) => {
                if rec.owner_id != owner_id {
                    return Ok(None);
                }
                Ok(Some(rec))
            }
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
        let docs = self.list_all_documents(COL_PS_RUNS).await?;
        let mut runs = Vec::new();
        let mut damaged_runs: Vec<DamagedPredictiveRunRecord> = Vec::new();
        let mut total_scanned = 0usize;
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            let doc_id = doc_id_from_name(&doc.name);
            let raw_owner = map.get("owner_id").and_then(Value::as_str);
            if raw_owner.is_some() && raw_owner != Some(owner_id) {
                continue;
            }
            total_scanned += 1;
            self.decrypt_sensitive_fields_with_doc(
                COL_PS_RUNS,
                Some(&doc_id),
                &mut map,
                PS_RUN_SENSITIVE_FIELDS,
            )?;
            map.insert("id".to_string(), Value::String(doc_id));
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
        let docs = self.list_all_documents(COL_PS_RUNS).await?;
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            let raw_owner = map.get("owner_id").and_then(Value::as_str);
            if raw_owner.is_some() && raw_owner != Some(owner_id) {
                continue;
            }
            let id = doc_id_from_name(&doc.name);
            map.insert("id".to_string(), Value::String(id.clone()));
            out.push((id, Value::Object(map)));
        }
        Ok(out)
    }

    async fn put_raw_predictive_stress_run_doc(&self, id: &str, doc: &Value) -> Result<()> {
        validate_document_id(id)?;
        let mut obj = doc
            .as_object()
            .ok_or_else(|| {
                NamiError::Validation("Raw predictive run document must be a JSON object.".into())
            })?
            .clone();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Predictive stress run")?;
        let rel = format!("{COL_PS_RUNS}/{}", percent_encode_component(id));
        self.upsert_document(&rel, &obj).await
    }

    async fn save_predictive_run_repair_backup(
        &self,
        backup: &PredictiveRunRepairBackup,
    ) -> Result<String> {
        validate_document_id(&backup.backup_id)?;
        let mut val = serde_json::to_value(backup)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize repair backup: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected repair backup JSON object".to_string()))?;
        check_doc_size(&Value::Object(obj.clone()), "Predictive repair backup")?;
        let rel = format!(
            "{COL_PS_RUN_BACKUPS}/{}",
            percent_encode_component(&backup.backup_id)
        );
        self.upsert_document(&rel, obj).await?;
        Ok(backup.backup_id.clone())
    }

    async fn get_predictive_run_repair_backup(
        &self,
        backup_id: &str,
        owner_id: &str,
    ) -> Result<Option<PredictiveRunRepairBackup>> {
        if validate_document_id(backup_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_PS_RUN_BACKUPS}/{}",
            percent_encode_component(backup_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let map = firestore_fields_to_json(&doc.fields);
        let rec: PredictiveRunRepairBackup =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode repair backup '{backup_id}': {e}"
                ))
            })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn save_household_migration_backup(
        &self,
        backup: &HouseholdMigrationBackup,
    ) -> Result<String> {
        validate_document_id(&backup.backup_id)?;
        let mut val = serde_json::to_value(backup).map_err(|e| {
            NamiError::Internal(format!(
                "Failed to serialize household migration backup: {e}"
            ))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected migration backup JSON object".to_string())
        })?;
        self.encrypt_sensitive_fields(
            COL_HOUSEHOLD_MIGRATION_BACKUPS,
            obj,
            &["original_portfolios"],
        )?;
        check_doc_size(&Value::Object(obj.clone()), "Household migration backup")?;
        let rel = format!(
            "{COL_HOUSEHOLD_MIGRATION_BACKUPS}/{}",
            percent_encode_component(&backup.backup_id)
        );
        self.upsert_document(&rel, obj).await?;
        Ok(backup.backup_id.clone())
    }

    async fn get_household_migration_backup(
        &self,
        backup_id: &str,
    ) -> Result<Option<HouseholdMigrationBackup>> {
        if validate_document_id(backup_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_HOUSEHOLD_MIGRATION_BACKUPS}/{}",
            percent_encode_component(backup_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(
            COL_HOUSEHOLD_MIGRATION_BACKUPS,
            &mut map,
            &["original_portfolios"],
        )?;
        let rec: HouseholdMigrationBackup =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode household migration backup '{backup_id}': {e}"
                ))
            })?;
        Ok(Some(rec))
    }

    async fn save_predictive_forecast(&self, record: &PredictiveForecastRecord) -> Result<String> {
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize predictive forecast: {e}"))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected predictive forecast JSON object".to_string())
        })?;
        let explicit_id = record.id.trim().to_string();
        obj.remove("id");
        check_doc_size(&Value::Object(obj.clone()), "Predictive forecast")?;
        if !explicit_id.is_empty() && validate_document_id(&explicit_id).is_ok() {
            let rel = format!(
                "{COL_PS_FORECASTS}/{}",
                percent_encode_component(&explicit_id)
            );
            self.upsert_document(&rel, obj).await?;
            Ok(explicit_id)
        } else {
            self.create_document(COL_PS_FORECASTS, obj).await
        }
    }

    async fn list_predictive_forecasts(
        &self,
        owner_id: &str,
        limit: usize,
    ) -> Result<Vec<PredictiveForecastRecord>> {
        let docs = self.list_all_documents(COL_PS_FORECASTS).await?;
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
            let rec: PredictiveForecastRecord = serde_json::from_value(Value::Object(map))
                .map_err(|e| {
                    NamiError::StoreUnavailable(format!(
                        "Failed to decode predictive forecast: {e}"
                    ))
                })?;
            if rec.owner_id == owner_id {
                out.push(rec);
            }
        }
        out.sort_by(|a, b| {
            a.forecast_date
                .cmp(&b.forecast_date)
                .then_with(|| a.created_at.cmp(&b.created_at))
        });
        if out.len() > limit {
            let start = out.len() - limit;
            out = out.split_off(start);
        }
        Ok(out)
    }

    async fn update_predictive_forecast_outcome(
        &self,
        id: &str,
        owner_id: &str,
        realized_loss_pct: f64,
    ) -> Result<Option<PredictiveForecastRecord>> {
        if validate_document_id(id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_PS_FORECASTS}/{}", percent_encode_component(id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        map.insert("id".to_string(), Value::String(doc_id_from_name(&doc.name)));
        let mut rec: PredictiveForecastRecord = serde_json::from_value(Value::Object(map))
            .map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode predictive forecast '{id}': {e}"
                ))
            })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        rec.realized_loss_pct = Some(realized_loss_pct);
        rec.realized_recorded_at = Some(Utc::now());
        rec.breach_95 = Some(realized_loss_pct > rec.baseline_var_95_pct);
        rec.breach_99 = Some(realized_loss_pct > rec.baseline_var_99_pct);
        let mut val = serde_json::to_value(&rec).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize updated forecast: {e}"))
        })?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected forecast JSON object".to_string()))?;
        obj.remove("id");
        self.upsert_document(&rel, obj).await?;
        Ok(Some(rec))
    }

    async fn reserve_predictive_stress_budget(
        &self,
        month_key: &str,
        owner_id: &str,
        amount_usd: f64,
        monthly_cap_usd: f64,
    ) -> Result<bool> {
        let doc_id = format!("{month_key}__{owner_id}");
        validate_document_id(&doc_id)?;
        let rel_url = format!("{COL_PS_USAGE}/{}", percent_encode_component(&doc_id));
        let rel_raw = format!("{COL_PS_USAGE}/{doc_id}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = match existing {
                Some(d) => match serde_json::from_value::<PredictiveMonthlyUsageDoc>(Value::Object(
                    firestore_fields_to_json(&d.fields),
                )) {
                    Ok(u) => u,
                    Err(err) => {
                        self.rollback_transaction(&tx).await;
                        return Err(NamiError::StoreUnavailable(format!(
                            "Corrupt predictive monthly usage doc '{doc_id}' (fail-closed): {err}"
                        )));
                    }
                },
                None => PredictiveMonthlyUsageDoc {
                    month_key: month_key.to_string(),
                    owner_id: owner_id.to_string(),
                    ..Default::default()
                },
            };

            if usage.spent_usd + usage.reserved_usd + amount_usd > monthly_cap_usd + 1e-12 {
                self.rollback_transaction(&tx).await;
                return Ok(false);
            }

            let mut update = Map::new();
            update.insert(
                "month_key".to_string(),
                Value::String(month_key.to_string()),
            );
            update.insert("owner_id".to_string(), Value::String(owner_id.to_string()));
            update.insert(
                "reserved_usd".to_string(),
                serde_json::json!(usage.reserved_usd + amount_usd),
            );
            update.insert(
                "updated_at".to_string(),
                Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)),
            );
            let write = self.build_merge_write(
                &rel_raw,
                &update,
                Some(&["month_key", "owner_id", "reserved_usd", "updated_at"]),
            );
            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(true),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore reserve_predictive_stress_budget transaction aborted after retries"
                .to_string(),
        ))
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
        let doc_id = format!("{month_key}__{owner_id}");
        validate_document_id(&doc_id)?;
        let rel_url = format!("{COL_PS_USAGE}/{}", percent_encode_component(&doc_id));
        let rel_raw = format!("{COL_PS_USAGE}/{doc_id}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing = match self.get_document_raw(&rel_url, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let usage = match existing {
                Some(d) => match serde_json::from_value::<PredictiveMonthlyUsageDoc>(Value::Object(
                    firestore_fields_to_json(&d.fields),
                )) {
                    Ok(u) => u,
                    Err(err) => {
                        self.rollback_transaction(&tx).await;
                        return Err(NamiError::StoreUnavailable(format!(
                            "Corrupt predictive monthly usage doc '{doc_id}' (fail-closed): {err}"
                        )));
                    }
                },
                None => PredictiveMonthlyUsageDoc {
                    month_key: month_key.to_string(),
                    owner_id: owner_id.to_string(),
                    ..Default::default()
                },
            };

            let mut update = Map::new();
            update.insert(
                "month_key".to_string(),
                Value::String(month_key.to_string()),
            );
            update.insert("owner_id".to_string(), Value::String(owner_id.to_string()));
            update.insert(
                "reserved_usd".to_string(),
                serde_json::json!((usage.reserved_usd - reserved_usd).max(0.0)),
            );
            update.insert(
                "spent_usd".to_string(),
                serde_json::json!(usage.spent_usd + actual_usd),
            );
            update.insert(
                "tokens_in".to_string(),
                serde_json::json!(usage.tokens_in + tokens_in),
            );
            update.insert(
                "tokens_out".to_string(),
                serde_json::json!(usage.tokens_out + tokens_out),
            );
            update.insert("calls".to_string(), serde_json::json!(usage.calls + calls));
            update.insert(
                "refreshes".to_string(),
                serde_json::json!(usage.refreshes + u64::from(calls > 0)),
            );
            update.insert(
                "updated_at".to_string(),
                Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)),
            );
            let write = self.build_merge_write(
                &rel_raw,
                &update,
                Some(&[
                    "month_key",
                    "owner_id",
                    "reserved_usd",
                    "spent_usd",
                    "tokens_in",
                    "tokens_out",
                    "calls",
                    "refreshes",
                    "updated_at",
                ]),
            );
            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(()),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore settle_predictive_stress_budget transaction aborted after retries"
                .to_string(),
        ))
    }

    async fn get_predictive_stress_usage(
        &self,
        month_key: &str,
        owner_id: &str,
    ) -> Result<PredictiveMonthlyUsageDoc> {
        let doc_id = format!("{month_key}__{owner_id}");
        validate_document_id(&doc_id)?;
        let rel = format!("{COL_PS_USAGE}/{}", percent_encode_component(&doc_id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(PredictiveMonthlyUsageDoc {
                month_key: month_key.to_string(),
                owner_id: owner_id.to_string(),
                ..Default::default()
            });
        };
        serde_json::from_value(Value::Object(firestore_fields_to_json(&doc.fields))).map_err(|e| {
            NamiError::StoreUnavailable(format!(
                "Failed to decode predictive stress usage '{doc_id}': {e}"
            ))
        })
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
        let col = collection.as_collection_name();
        let composite_id = format!("{owner_id}__{household_id}__{doc_id}");
        validate_document_id(&composite_id)?;
        let rel = format!("{col}/{}", percent_encode_component(&composite_id));
        let encoded_payload = encode_pw_payload(
            self.cipher.as_ref(),
            collection,
            owner_id,
            household_id,
            doc_id,
            payload,
        )?;
        let rel_raw = format!("{col}/{composite_id}");
        for attempt in 0..TX_MAX_ATTEMPTS {
            let existing = self.get_document_raw(&rel, None).await?;
            let now = Utc::now();
            let (created_at, next_rev, precondition) = if let Some(raw) = existing {
                let map = firestore_fields_to_json(&raw.fields);
                let existing_owner = map.get("owner_id").and_then(Value::as_str).unwrap_or("");
                let existing_hh = map
                    .get("household_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if existing_owner != owner_id || existing_hh != household_id {
                    return Err(NamiError::Forbidden(
                        "Personal wealth document belongs to another principal or household."
                            .to_string(),
                    ));
                }
                let cur_rev = map.get("revision").and_then(Value::as_u64).unwrap_or(1);
                if let Some(exp) = expected_revision {
                    if exp != cur_rev {
                        return Err(NamiError::Conflict(format!(
                            "Revision conflict on '{doc_id}': expected {exp}, current {cur_rev}."
                        )));
                    }
                }
                let created = map
                    .get("created_at")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or(now);
                (created, cur_rev.saturating_add(1), unchanged_since(&raw))
            } else {
                if let Some(exp) = expected_revision {
                    if exp != 0 {
                        return Err(NamiError::Conflict(format!(
                            "Revision conflict on new document '{doc_id}': expected {exp}, current 0."
                        )));
                    }
                }
                (now, 1, serde_json::json!({ "exists": false }))
            };

            let mut fields = Map::new();
            fields.insert("doc_id".to_string(), Value::String(doc_id.to_string()));
            fields.insert("owner_id".to_string(), Value::String(owner_id.to_string()));
            fields.insert(
                "household_id".to_string(),
                Value::String(household_id.to_string()),
            );
            fields.insert("revision".to_string(), Value::Number(next_rev.into()));
            fields.insert(
                "schema_version".to_string(),
                Value::Number(PERSONAL_WEALTH_SCHEMA_VERSION.into()),
            );
            fields.insert("payload".to_string(), encoded_payload.clone());
            fields.insert(
                "created_at".to_string(),
                Value::String(created_at.to_rfc3339_opts(SecondsFormat::Micros, true)),
            );
            fields.insert(
                "updated_at".to_string(),
                Value::String(now.to_rfc3339_opts(SecondsFormat::Micros, true)),
            );
            check_doc_size(&Value::Object(fields.clone()), "Personal wealth document")?;
            let mut write = self.build_merge_write(&rel_raw, &fields, None);
            write["currentDocument"] = precondition;
            if self.commit_writes(None, vec![write]).await? {
                return Ok(next_rev);
            }
            self.tx_backoff(attempt).await;
        }
        Err(NamiError::Conflict(format!(
            "'{doc_id}' is being changed by another request; try again."
        )))
    }

    async fn pw_get_doc(
        &self,
        collection: PersonalWealthCollection,
        doc_id: &str,
        owner_id: &str,
        household_id: &str,
    ) -> Result<Option<PersonalWealthStoredDoc>> {
        validate_pw_identifiers(doc_id, owner_id, household_id)?;
        let col = collection.as_collection_name();
        let composite_id = format!("{owner_id}__{household_id}__{doc_id}");
        validate_document_id(&composite_id)?;
        let rel = format!("{col}/{}", percent_encode_component(&composite_id));
        let Some(raw) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let map = firestore_fields_to_json(&raw.fields);
        if map.get("owner_id").and_then(Value::as_str) != Some(owner_id)
            || map.get("household_id").and_then(Value::as_str) != Some(household_id)
        {
            return Ok(None);
        }
        let schema_version =
            map.get("schema_version")
                .and_then(Value::as_u64)
                .unwrap_or(u64::from(PERSONAL_WEALTH_SCHEMA_VERSION)) as u32;
        let stored_payload = map.get("payload").cloned().unwrap_or(Value::Null);
        let (ver, plain, _) = decode_pw_payload(
            self.cipher.as_ref(),
            collection,
            owner_id,
            household_id,
            doc_id,
            schema_version,
            &stored_payload,
        )?;
        let now = Utc::now();
        let created_at = map
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(now);
        let updated_at = map
            .get("updated_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(created_at);
        Ok(Some(PersonalWealthStoredDoc {
            doc_id: doc_id.to_string(),
            collection,
            owner_id: owner_id.to_string(),
            household_id: household_id.to_string(),
            revision: map.get("revision").and_then(Value::as_u64).unwrap_or(1),
            schema_version: ver,
            payload: plain,
            created_at,
            updated_at,
        }))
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
        let col = collection.as_collection_name();
        let (raw_docs, truncated) = self.list_documents_paged(col).await?;
        if truncated {
            return Err(NamiError::StoreUnavailable(format!(
                "'{col}' holds more records than can be read completely."
            )));
        }
        let mut out = Vec::new();
        for raw in raw_docs {
            let map = firestore_fields_to_json(&raw.fields);
            if map.get("owner_id").and_then(Value::as_str) != Some(owner_id)
                || map.get("household_id").and_then(Value::as_str) != Some(household_id)
            {
                continue;
            }
            let Some(doc_id) = map.get("doc_id").and_then(Value::as_str) else {
                continue;
            };
            let schema_version =
                map.get("schema_version")
                    .and_then(Value::as_u64)
                    .unwrap_or(u64::from(PERSONAL_WEALTH_SCHEMA_VERSION)) as u32;
            let stored_payload = map.get("payload").cloned().unwrap_or(Value::Null);
            let (ver, plain, _) = decode_pw_payload(
                self.cipher.as_ref(),
                collection,
                owner_id,
                household_id,
                doc_id,
                schema_version,
                &stored_payload,
            )?;
            let now = Utc::now();
            let created_at = map
                .get("created_at")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or(now);
            let updated_at = map
                .get("updated_at")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or(created_at);
            out.push(PersonalWealthStoredDoc {
                doc_id: doc_id.to_string(),
                collection,
                owner_id: owner_id.to_string(),
                household_id: household_id.to_string(),
                revision: map.get("revision").and_then(Value::as_u64).unwrap_or(1),
                schema_version: ver,
                payload: plain,
                created_at,
                updated_at,
            });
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
        let col = collection.as_collection_name();
        let composite_id = format!("{owner_id}__{household_id}__{doc_id}");
        validate_document_id(&composite_id)?;
        let rel = format!("{col}/{}", percent_encode_component(&composite_id));
        for attempt in 0..TX_MAX_ATTEMPTS {
            let Some(raw) = self.get_document_raw(&rel, None).await? else {
                return Ok(false);
            };
            let map = firestore_fields_to_json(&raw.fields);
            if map.get("owner_id").and_then(Value::as_str) != Some(owner_id)
                || map.get("household_id").and_then(Value::as_str) != Some(household_id)
            {
                return Ok(false);
            }
            let current = map.get("revision").and_then(Value::as_u64).unwrap_or(1);
            if let Some(exp) = expected_revision.filter(|exp| *exp != current) {
                return Err(NamiError::Conflict(format!(
                    "Revision conflict deleting '{doc_id}': expected {exp}, current {current}."
                )));
            }
            let write = serde_json::json!({
                "delete": self.doc_resource_name(&format!("{col}/{composite_id}")),
                "currentDocument": unchanged_since(&raw),
            });
            if self.commit_writes(None, vec![write]).await? {
                return Ok(true);
            }
            self.tx_backoff(attempt).await;
        }
        Err(NamiError::Conflict(format!(
            "'{doc_id}' is being changed by another request; try again."
        )))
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
        let mut val = serde_json::to_value(record)
            .map_err(|e| NamiError::Internal(format!("Failed to serialize analysis run: {e}")))?;
        let obj = val
            .as_object_mut()
            .ok_or_else(|| NamiError::Internal("Expected analysis run JSON object".to_string()))?;
        self.encrypt_sensitive_fields_with_doc(
            COL_ANALYSIS_RUNS,
            Some(&record.run_id),
            obj,
            ANALYSIS_RUN_SENSITIVE_FIELDS,
        )?;
        check_doc_size(&Value::Object(obj.clone()), "Analysis run")?;
        // Atomic create-only precondition (`currentDocument.exists=false`) prevents TOCTOU overwrites.
        let rel_raw = format!("{COL_ANALYSIS_RUNS}/{}", record.run_id);
        let mut write = serde_json::Map::new();
        write.insert(
            "update".to_string(),
            serde_json::json!({
                "name": self.doc_resource_name(&rel_raw),
                "fields": json_to_firestore_fields(obj),
            }),
        );
        write.insert(
            "currentDocument".to_string(),
            serde_json::json!({ "exists": false }),
        );
        let committed = self.commit_writes(None, vec![Value::Object(write)]).await?;
        if !committed {
            return Err(NamiError::Validation(format!(
                "Analysis run '{}' already exists and is immutable; create a child branch instead.",
                record.run_id
            )));
        }
        Ok(record.run_id.clone())
    }

    async fn get_analysis_run(
        &self,
        owner_id: &str,
        run_id: &str,
    ) -> Result<Option<AnalysisRunRecord>> {
        if validate_document_id(run_id).is_err() {
            return Ok(None);
        }
        let rel = format!("{COL_ANALYSIS_RUNS}/{}", percent_encode_component(run_id));
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        if map.get("owner_id").and_then(Value::as_str) != Some(owner_id) {
            return Ok(None);
        }
        self.decrypt_sensitive_fields_with_doc(
            COL_ANALYSIS_RUNS,
            Some(run_id),
            &mut map,
            ANALYSIS_RUN_SENSITIVE_FIELDS,
        )?;
        let rec: AnalysisRunRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!("Failed to decode analysis run '{run_id}': {e}"))
        })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        if rec.expires_at.is_some_and(|exp| exp <= Utc::now()) {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn list_analysis_runs(
        &self,
        owner_id: &str,
        analysis_id: Option<&str>,
    ) -> Result<Vec<AnalysisRunRecord>> {
        // Prefer server-side owner_id filter so we never download or decrypt other owners' docs;
        // fall back cleanly to list_all_documents if a query endpoint error occurs.
        let sq = serde_json::json!({
            "from": [{ "collectionId": COL_ANALYSIS_RUNS }],
            "where": {
                "fieldFilter": {
                    "field": { "fieldPath": "owner_id" },
                    "op": "EQUAL",
                    "value": { "stringValue": owner_id },
                }
            }
        });
        let docs = match self.run_query(None, sq, false).await {
            Ok(d) => d,
            Err(_) => self.list_all_documents(COL_ANALYSIS_RUNS).await?,
        };
        let now = Utc::now();
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            if map.get("owner_id").and_then(Value::as_str) != Some(owner_id) {
                continue;
            }
            if let Some(aid) = analysis_id {
                if map.get("analysis_id").and_then(Value::as_str) != Some(aid) {
                    continue;
                }
            }
            let doc_id = doc_id_from_name(&doc.name);
            self.decrypt_sensitive_fields_with_doc(
                COL_ANALYSIS_RUNS,
                Some(&doc_id),
                &mut map,
                ANALYSIS_RUN_SENSITIVE_FIELDS,
            )?;
            let Ok(rec) = serde_json::from_value::<AnalysisRunRecord>(Value::Object(map)) else {
                continue;
            };
            if rec.owner_id != owner_id {
                continue;
            }
            if rec.expires_at.is_some_and(|exp| exp <= now) {
                continue;
            }
            if let Some(aid) = analysis_id {
                if rec.analysis_id != aid {
                    continue;
                }
            }
            out.push(rec);
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(out)
    }

    async fn delete_analysis_run(&self, owner_id: &str, run_id: &str) -> Result<()> {
        if self.get_analysis_run(owner_id, run_id).await?.is_none() {
            return Ok(());
        }
        let rel = format!("{COL_ANALYSIS_RUNS}/{}", percent_encode_component(run_id));
        self.delete_document(&rel).await
    }

    async fn save_analysis_thread(
        &self,
        record: &AnalysisThreadRecord,
        expected_version: Option<u64>,
    ) -> Result<AnalysisThreadRecord> {
        validate_document_id(&record.analysis_id)?;
        let rel = format!(
            "{COL_ANALYSIS_THREADS}/{}",
            percent_encode_component(&record.analysis_id)
        );
        let rel_raw = format!("{COL_ANALYSIS_THREADS}/{}", record.analysis_id);

        for attempt in 0..TX_MAX_ATTEMPTS {
            let tx = self.begin_transaction().await?;
            let existing_doc = match self.get_document_raw(&rel, Some(&tx)).await {
                Ok(v) => v,
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            };
            let existing_version = if let Some(doc) = existing_doc {
                let mut map = firestore_fields_to_json(&doc.fields);
                if map.get("owner_id").and_then(Value::as_str) != Some(record.owner_id.as_str()) {
                    self.rollback_transaction(&tx).await;
                    return Err(NamiError::Conflict(format!(
                        "Analysis thread '{}' belongs to another owner.",
                        record.analysis_id
                    )));
                }
                self.decrypt_sensitive_fields_with_doc(
                    COL_ANALYSIS_THREADS,
                    Some(&record.analysis_id),
                    &mut map,
                    ANALYSIS_THREAD_SENSITIVE_FIELDS,
                )?;
                let parsed: AnalysisThreadRecord = serde_json::from_value(Value::Object(map))
                    .map_err(|e| {
                        NamiError::StoreUnavailable(format!(
                            "Failed to decode analysis thread '{}': {e}",
                            record.analysis_id
                        ))
                    })?;
                Some(parsed.version)
            } else {
                None
            };

            if let Some(exp) = expected_version {
                let current_ver = existing_version.unwrap_or(0);
                if current_ver != exp {
                    self.rollback_transaction(&tx).await;
                    return Err(NamiError::Conflict(format!(
                        "Analysis thread '{}' was updated in another tab or client (expected version {}, current {}). Reload or specify the latest parent run.",
                        record.analysis_id, exp, current_ver
                    )));
                }
            }

            let mut next = record.clone();
            next.version = existing_version
                .map(|v| v + 1)
                .unwrap_or(record.version.max(1));
            next.updated_at = Utc::now();

            let mut val = serde_json::to_value(&next).map_err(|e| {
                NamiError::Internal(format!("Failed to serialize analysis thread: {e}"))
            })?;
            let obj = val.as_object_mut().ok_or_else(|| {
                NamiError::Internal("Expected analysis thread JSON object".to_string())
            })?;
            self.encrypt_sensitive_fields_with_doc(
                COL_ANALYSIS_THREADS,
                Some(&next.analysis_id),
                obj,
                ANALYSIS_THREAD_SENSITIVE_FIELDS,
            )?;
            check_doc_size(&Value::Object(obj.clone()), "Analysis thread")?;

            let write = self.build_merge_write(&rel_raw, obj, None);
            match self.commit_writes(Some(&tx), vec![write]).await {
                Ok(true) => return Ok(next),
                Ok(false) => {
                    self.rollback_transaction(&tx).await;
                    self.tx_backoff(attempt).await;
                }
                Err(err) => {
                    self.rollback_transaction(&tx).await;
                    return Err(err);
                }
            }
        }
        Err(NamiError::StoreUnavailable(
            "Firestore save_analysis_thread transaction aborted after retries".to_string(),
        ))
    }

    async fn get_analysis_thread(
        &self,
        owner_id: &str,
        analysis_id: &str,
    ) -> Result<Option<AnalysisThreadRecord>> {
        if validate_document_id(analysis_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_ANALYSIS_THREADS}/{}",
            percent_encode_component(analysis_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        if map.get("owner_id").and_then(Value::as_str) != Some(owner_id) {
            return Ok(None);
        }
        self.decrypt_sensitive_fields_with_doc(
            COL_ANALYSIS_THREADS,
            Some(analysis_id),
            &mut map,
            ANALYSIS_THREAD_SENSITIVE_FIELDS,
        )?;
        let rec: AnalysisThreadRecord =
            serde_json::from_value(Value::Object(map)).map_err(|e| {
                NamiError::StoreUnavailable(format!(
                    "Failed to decode analysis thread '{analysis_id}': {e}"
                ))
            })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        Ok(Some(rec))
    }

    async fn list_analysis_threads(&self, owner_id: &str) -> Result<Vec<AnalysisThreadRecord>> {
        let sq = serde_json::json!({
            "from": [{ "collectionId": COL_ANALYSIS_THREADS }],
            "where": {
                "fieldFilter": {
                    "field": { "fieldPath": "owner_id" },
                    "op": "EQUAL",
                    "value": { "stringValue": owner_id },
                }
            }
        });
        let docs = match self.run_query(None, sq, false).await {
            Ok(d) => d,
            Err(_) => self.list_all_documents(COL_ANALYSIS_THREADS).await?,
        };
        let mut out = Vec::new();
        for doc in docs {
            let mut map = firestore_fields_to_json(&doc.fields);
            if map.get("owner_id").and_then(Value::as_str) != Some(owner_id) {
                continue;
            }
            let doc_id = doc_id_from_name(&doc.name);
            self.decrypt_sensitive_fields_with_doc(
                COL_ANALYSIS_THREADS,
                Some(&doc_id),
                &mut map,
                ANALYSIS_THREAD_SENSITIVE_FIELDS,
            )?;
            let Ok(rec) = serde_json::from_value::<AnalysisThreadRecord>(Value::Object(map)) else {
                continue;
            };
            if rec.owner_id != owner_id {
                continue;
            }
            out.push(rec);
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        Ok(out)
    }

    async fn delete_analysis_thread(&self, owner_id: &str, analysis_id: &str) -> Result<()> {
        if self
            .get_analysis_thread(owner_id, analysis_id)
            .await?
            .is_none()
        {
            return Ok(());
        }
        let rel = format!(
            "{COL_ANALYSIS_THREADS}/{}",
            percent_encode_component(analysis_id)
        );
        self.delete_document(&rel).await
    }

    async fn save_sizing_preview(&self, record: &SizingPreviewRecord) -> Result<()> {
        validate_document_id(&record.preview_id)?;
        let rel = format!(
            "{COL_ANALYSIS_PREVIEWS}/{}",
            percent_encode_component(&record.preview_id)
        );
        let mut val = serde_json::to_value(record).map_err(|e| {
            NamiError::Internal(format!("Failed to serialize sizing preview record: {e}"))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            NamiError::Internal("Expected sizing preview JSON object".to_string())
        })?;
        self.encrypt_sensitive_fields(
            COL_ANALYSIS_PREVIEWS,
            obj,
            ANALYSIS_PREVIEW_SENSITIVE_FIELDS,
        )?;
        check_doc_size(&Value::Object(obj.clone()), "Sizing preview")?;
        self.upsert_document(&rel, obj).await?;
        Ok(())
    }

    async fn get_sizing_preview(
        &self,
        owner_id: &str,
        preview_id: &str,
    ) -> Result<Option<SizingPreviewRecord>> {
        if validate_document_id(preview_id).is_err() {
            return Ok(None);
        }
        let rel = format!(
            "{COL_ANALYSIS_PREVIEWS}/{}",
            percent_encode_component(preview_id)
        );
        let Some(doc) = self.get_document_raw(&rel, None).await? else {
            return Ok(None);
        };
        let mut map = firestore_fields_to_json(&doc.fields);
        self.decrypt_sensitive_fields(
            COL_ANALYSIS_PREVIEWS,
            &mut map,
            ANALYSIS_PREVIEW_SENSITIVE_FIELDS,
        )?;
        let rec: SizingPreviewRecord = serde_json::from_value(Value::Object(map)).map_err(|e| {
            NamiError::StoreUnavailable(format!(
                "Failed to decode sizing preview '{preview_id}': {e}"
            ))
        })?;
        if rec.owner_id != owner_id {
            return Ok(None);
        }
        Ok(Some(rec))
    }
}
