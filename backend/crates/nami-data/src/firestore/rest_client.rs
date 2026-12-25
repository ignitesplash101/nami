use super::*;

// ---------------------------------------------------------------------------
// Production Firestore REST API v1 client
// ---------------------------------------------------------------------------

pub struct FirestoreRestStore {
    pub(super) client: reqwest::Client,
    pub(super) project: String,
    pub(super) auth: Arc<dyn AccessTokenProvider>,
    pub(super) api_base: String,
    pub(super) tx_retry_delay_ms: u64,
    pub(super) cipher: Option<FieldCipher>,
}

impl FirestoreRestStore {
    pub fn new(project: impl Into<String>, auth: Arc<dyn AccessTokenProvider>) -> Result<Self> {
        Self::with_base_url(project, auth, DEFAULT_FIRESTORE_API_BASE)
    }

    pub fn with_base_url(
        project: impl Into<String>,
        auth: Arc<dyn AccessTokenProvider>,
        api_base: impl Into<String>,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(FIRESTORE_HTTP_TIMEOUT_SECS))
            .build()
            .map_err(|e| {
                NamiError::Config(format!("Failed to build Firestore HTTP client: {e}"))
            })?;
        Ok(Self {
            client,
            project: project.into(),
            auth,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            tx_retry_delay_ms: 60,
            cipher: None,
        })
    }

    /// Attach an optional AES-256-GCM field cipher for sensitive financial fields at rest.
    pub fn with_field_cipher(mut self, cipher: Option<FieldCipher>) -> Self {
        self.cipher = cipher;
        self
    }

    pub(super) fn encrypt_sensitive_fields_with_doc(
        &self,
        collection: &str,
        doc_id: Option<&str>,
        obj: &mut Map<String, Value>,
        fields: &[&str],
    ) -> Result<()> {
        let Some(ref cipher) = self.cipher else {
            return Ok(());
        };
        for &field in fields {
            if let Some(val) = obj.get(field) {
                if !val.is_null() {
                    let aad = match doc_id.map(str::trim).filter(|s| !s.is_empty()) {
                        Some(id) => format!("{collection}/{id}/{field}"),
                        None => format!("{collection}/{field}"),
                    };
                    let enc = cipher.encrypt_json(&aad, val)?;
                    obj.insert(field.to_string(), Value::String(enc));
                }
            }
        }
        Ok(())
    }

    pub(super) fn encrypt_sensitive_fields(
        &self,
        collection: &str,
        obj: &mut Map<String, Value>,
        fields: &[&str],
    ) -> Result<()> {
        self.encrypt_sensitive_fields_with_doc(collection, None, obj, fields)
    }

    pub(super) fn decrypt_sensitive_fields_with_doc(
        &self,
        collection: &str,
        doc_id: Option<&str>,
        obj: &mut Map<String, Value>,
        fields: &[&str],
    ) -> Result<()> {
        for &field in fields {
            let Some(Value::String(raw)) = obj.get(field) else {
                continue;
            };
            if !is_encrypted_envelope(raw) {
                continue;
            }
            let Some(ref cipher) = self.cipher else {
                return Err(NamiError::Config(format!(
                    "PORTFOLIO_ENCRYPTION_KEY is required to read encrypted field '{collection}/{field}'."
                )));
            };
            let legacy_aad = format!("{collection}/{field}");
            let plain: Value = match doc_id.map(str::trim).filter(|s| !s.is_empty()) {
                Some(id) => {
                    let bound_aad = format!("{collection}/{id}/{field}");
                    cipher
                        .decrypt_json(&bound_aad, raw)
                        .or_else(|_| cipher.decrypt_json(&legacy_aad, raw))?
                }
                None => cipher.decrypt_json(&legacy_aad, raw)?,
            };
            obj.insert(field.to_string(), plain);
        }
        Ok(())
    }

    pub(super) fn decrypt_sensitive_fields(
        &self,
        collection: &str,
        obj: &mut Map<String, Value>,
        fields: &[&str],
    ) -> Result<()> {
        self.decrypt_sensitive_fields_with_doc(collection, None, obj, fields)
    }

    #[cfg(test)]
    pub(crate) fn with_tx_retry_delay_ms(mut self, delay_ms: u64) -> Self {
        self.tx_retry_delay_ms = delay_ms;
        self
    }

    pub(super) fn docs_resource_root(&self) -> String {
        format!("projects/{}/databases/(default)/documents", self.project)
    }

    pub(super) fn docs_base_url(&self) -> String {
        format!("{}/v1/{}", self.api_base, self.docs_resource_root())
    }

    pub(super) fn doc_resource_name(&self, rel_path: &str) -> String {
        format!("{}/{rel_path}", self.docs_resource_root())
    }

    pub(super) fn doc_url(&self, rel_path: &str) -> String {
        format!("{}/{rel_path}", self.docs_base_url())
    }

    pub(super) async fn bearer(&self) -> Result<String> {
        self.auth
            .access_token()
            .await
            .map_err(|e| NamiError::StoreUnavailable(format!("Firestore auth failed: {e}")))
    }

    pub(super) async fn get_document_raw(
        &self,
        rel_path: &str,
        transaction: Option<&str>,
    ) -> Result<Option<FirestoreDocument>> {
        let token = self.bearer().await?;
        let mut url = self.doc_url(rel_path);
        if let Some(tx) = transaction {
            url.push_str("?transaction=");
            url.push_str(&percent_encode_component(tx));
        }

        let resp = self
            .client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store GET request failed");
                NamiError::StoreUnavailable("Document store GET request failed.".to_string())
            })?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %body, "Document store GET returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store GET returned HTTP {status}"
            )));
        }

        let bytes = read_bytes_limited(resp, MAX_HTTP_BODY_BYTES)
            .await
            .map_err(|e| {
                NamiError::StoreUnavailable(format!("Document store GET body read failed: {e}"))
            })?;
        let doc: FirestoreDocument = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore GET JSON decode failed: {e}"))
        })?;
        Ok(Some(doc))
    }

    pub(super) async fn create_document(
        &self,
        collection_path: &str,
        obj: &Map<String, Value>,
    ) -> Result<String> {
        let token = self.bearer().await?;
        let url = self.doc_url(collection_path);
        let body = serde_json::json!({ "fields": json_to_firestore_fields(obj) });

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store POST request failed");
                NamiError::StoreUnavailable("Document store POST request failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store POST returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store POST returned HTTP {status}"
            )));
        }

        let bytes = read_bytes_limited(resp, MAX_HTTP_BODY_BYTES)
            .await
            .map_err(|e| {
                NamiError::StoreUnavailable(format!("Document store POST read failed: {e}"))
            })?;
        let doc: FirestoreDocument = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore POST response decode failed: {e}"))
        })?;
        Ok(doc_id_from_name(&doc.name))
    }

    pub(super) async fn upsert_document(
        &self,
        rel_path: &str,
        obj: &Map<String, Value>,
    ) -> Result<()> {
        let token = self.bearer().await?;
        let url = self.doc_url(rel_path);
        let body = serde_json::json!({ "fields": json_to_firestore_fields(obj) });

        let resp = self
            .client
            .patch(&url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store PATCH request failed");
                NamiError::StoreUnavailable("Document store PATCH request failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store PATCH returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store PATCH returned HTTP {status}"
            )));
        }
        Ok(())
    }

    pub(super) async fn update_existing_document(
        &self,
        rel_path: &str,
        obj: &Map<String, Value>,
        not_found_label: &str,
    ) -> Result<()> {
        let token = self.bearer().await?;
        let url = format!("{}?currentDocument.exists=true", self.doc_url(rel_path));
        let body = serde_json::json!({ "fields": json_to_firestore_fields(obj) });

        let resp = self
            .client
            .patch(&url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store PATCH (exists) failed");
                NamiError::StoreUnavailable("Document store PATCH request failed.".to_string())
            })?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(NamiError::NotFound(not_found_label.to_string()));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            if status == reqwest::StatusCode::BAD_REQUEST
                && text.to_ascii_uppercase().contains("NOT_FOUND")
            {
                return Err(NamiError::NotFound(not_found_label.to_string()));
            }
            tracing::warn!(status = %status, body = %text, "Document store PATCH (exists) returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store PATCH returned HTTP {status}"
            )));
        }
        Ok(())
    }

    pub(super) async fn delete_document(&self, rel_path: &str) -> Result<()> {
        let token = self.bearer().await?;
        let url = self.doc_url(rel_path);
        let resp = self
            .client
            .delete(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store DELETE request failed");
                NamiError::StoreUnavailable("Document store DELETE request failed.".to_string())
            })?;

        if resp.status().is_success() || resp.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store DELETE returned error status");
            Err(NamiError::StoreUnavailable(format!(
                "Document store DELETE returned HTTP {status}"
            )))
        }
    }

    pub(super) async fn run_query(
        &self,
        parent_rel: Option<&str>,
        structured_query: Value,
        check_missing_index: bool,
    ) -> Result<Vec<FirestoreDocument>> {
        let token = self.bearer().await?;
        let url = match parent_rel {
            Some(p) => format!("{}/{p}:runQuery", self.docs_base_url()),
            None => format!("{}:runQuery", self.docs_base_url()),
        };
        let body = serde_json::json!({ "structuredQuery": structured_query });

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store runQuery request failed");
                NamiError::StoreUnavailable("Document store runQuery request failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            if check_missing_index {
                let lower = text.to_ascii_lowercase();
                if status == reqwest::StatusCode::BAD_REQUEST
                    || lower.contains("failed_precondition")
                    || lower.contains("requires an index")
                    || lower.contains("no matching index")
                {
                    tracing::error!("{MISSING_INDEX_MESSAGE}");
                    return Err(NamiError::StoreUnavailable(
                        MISSING_INDEX_MESSAGE.to_string(),
                    ));
                }
            }
            tracing::warn!(status = %status, body = %text, "Document store runQuery returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store runQuery returned HTTP {status}"
            )));
        }

        let bytes = read_bytes_limited(resp, MAX_FIRESTORE_LIST_BODY_BYTES)
            .await
            .map_err(|e| {
                NamiError::StoreUnavailable(format!("Document store runQuery read failed: {e}"))
            })?;
        let rows: Vec<RunQueryRow> = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore runQuery JSON decode failed: {e}"))
        })?;
        Ok(rows.into_iter().filter_map(|r| r.document).collect())
    }

    fn list_page_size_for_collection(collection_path: &str) -> usize {
        match collection_path {
            COL_PS_RUNS | COL_PS_RUN_BACKUPS | COL_ANALYSIS_RUNS | COL_PW_IMPORTS | COL_PW_RUNS => {
                HEAVY_DOC_LIST_PAGE_SIZE
            }
            _ => DEFAULT_LIST_PAGE_SIZE,
        }
    }

    pub(super) async fn list_all_documents(
        &self,
        collection_path: &str,
    ) -> Result<Vec<FirestoreDocument>> {
        let (all, truncated) = self.list_documents_paged(collection_path).await?;
        if truncated {
            tracing::warn!(
                collection = %collection_path,
                max_pages = MAX_LIST_PAGES,
                returned = all.len(),
                "Firestore list_all_documents hit MAX_LIST_PAGES ceiling; results may be truncated"
            );
        }
        Ok(all)
    }

    /// Scan a collection. The flag is true when the page ceiling stopped the scan early.
    pub(super) async fn list_documents_paged(
        &self,
        collection_path: &str,
    ) -> Result<(Vec<FirestoreDocument>, bool)> {
        let page_size = Self::list_page_size_for_collection(collection_path);
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;

        for _page in 0..MAX_LIST_PAGES {
            let token = self.bearer().await?;
            let mut url = format!("{}?pageSize={page_size}", self.doc_url(collection_path));
            if let Some(ref pt) = page_token {
                url.push_str("&pageToken=");
                url.push_str(&percent_encode_component(pt));
            }
            let resp = self
                .client
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .map_err(|e| {
                    tracing::warn!(error = %e.without_url(), "Document store list request failed");
                    NamiError::StoreUnavailable("Document store list request failed.".to_string())
                })?;

            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                break;
            }
            if !resp.status().is_success() {
                let status = resp.status();
                let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
                tracing::warn!(status = %status, body = %text, "Document store list returned error status");
                return Err(NamiError::StoreUnavailable(format!(
                    "Document store list returned HTTP {status}"
                )));
            }

            let bytes = read_bytes_limited(resp, MAX_FIRESTORE_LIST_BODY_BYTES)
                .await
                .map_err(|e| {
                    NamiError::StoreUnavailable(format!("Document store list read failed: {e}"))
                })?;
            let page: ListDocumentsResponse = serde_json::from_slice(&bytes).map_err(|e| {
                NamiError::StoreUnavailable(format!("Firestore list decode failed: {e}"))
            })?;
            all.extend(page.documents);
            match page.next_page_token {
                Some(pt) if !pt.is_empty() => page_token = Some(pt),
                _ => {
                    page_token = None;
                    break;
                }
            }
        }

        Ok((all, page_token.is_some()))
    }

    pub(super) async fn begin_transaction(&self) -> Result<String> {
        let token = self.bearer().await?;
        let url = format!("{}:beginTransaction", self.docs_base_url());
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&serde_json::json!({ "options": { "readWrite": {} } }))
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store beginTransaction failed");
                NamiError::StoreUnavailable("Document store beginTransaction failed.".to_string())
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
            tracing::warn!(status = %status, body = %text, "Document store beginTransaction returned error status");
            return Err(NamiError::StoreUnavailable(format!(
                "Document store beginTransaction returned HTTP {status}"
            )));
        }
        let bytes = read_bytes_limited(resp, 1024 * 1024).await.map_err(|e| {
            NamiError::StoreUnavailable(format!("Document store beginTransaction read failed: {e}"))
        })?;
        let parsed: BeginTransactionResponse = serde_json::from_slice(&bytes).map_err(|e| {
            NamiError::StoreUnavailable(format!("Firestore beginTransaction decode failed: {e}"))
        })?;
        Ok(parsed.transaction)
    }

    pub(super) async fn rollback_transaction(&self, tx: &str) {
        if let Ok(token) = self.bearer().await {
            let url = format!("{}:rollback", self.docs_base_url());
            let _ = self
                .client
                .post(&url)
                .bearer_auth(&token)
                .json(&serde_json::json!({ "transaction": tx }))
                .send()
                .await;
        }
    }

    /// Commit writes (optionally inside a transaction). Returns `Ok(true)` on success,
    /// `Ok(false)` on HTTP 409 / `ABORTED` conflict so transactional callers can retry.
    pub(super) async fn commit_writes(
        &self,
        transaction: Option<&str>,
        writes: Vec<Value>,
    ) -> Result<bool> {
        let token = self.bearer().await?;
        let url = format!("{}:commit", self.docs_base_url());
        let mut body = Map::new();
        body.insert("writes".to_string(), Value::Array(writes));
        if let Some(tx) = transaction {
            body.insert("transaction".to_string(), Value::String(tx.to_string()));
        }

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&token)
            .json(&Value::Object(body))
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Document store commit request failed");
                NamiError::StoreUnavailable("Document store commit request failed.".to_string())
            })?;

        let status = resp.status();
        if status.is_success() {
            return Ok(true);
        }
        let text = read_text_limited(resp, 64 * 1024).await.unwrap_or_default();
        let reason = text.to_ascii_uppercase();
        if status == reqwest::StatusCode::CONFLICT
            || reason.contains("ABORTED")
            || reason.contains("FAILED_PRECONDITION")
        {
            return Ok(false);
        }
        tracing::warn!(status = %status, body = %text, "Document store commit returned error status");
        Err(NamiError::StoreUnavailable(format!(
            "Document store commit returned HTTP {status}"
        )))
    }

    pub(super) fn build_merge_write(
        &self,
        rel_path: &str,
        fields: &Map<String, Value>,
        merge_mask: Option<&[&str]>,
    ) -> Value {
        let mut write = Map::new();
        write.insert(
            "update".to_string(),
            serde_json::json!({
                "name": self.doc_resource_name(rel_path),
                "fields": json_to_firestore_fields(fields),
            }),
        );
        if let Some(paths) = merge_mask {
            write.insert(
                "updateMask".to_string(),
                serde_json::json!({ "fieldPaths": paths }),
            );
        }
        Value::Object(write)
    }

    pub(super) async fn tx_backoff(&self, attempt: usize) {
        if self.tx_retry_delay_ms > 0 {
            let shift = (attempt as u32).min(4);
            let exp_delay = self.tx_retry_delay_ms.saturating_mul(1_u64 << shift);
            let jitter = (attempt as u64 * 17) % (self.tx_retry_delay_ms.max(1));
            tokio::time::sleep(Duration::from_millis((exp_delay + jitter).min(1_500))).await;
        }
    }
}
