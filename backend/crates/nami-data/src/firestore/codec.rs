use super::*;

// ---------------------------------------------------------------------------
// Bidirectional Firestore REST v1 typed-value <-> serde_json::Value codec
// ---------------------------------------------------------------------------

pub(super) fn is_timestamp_field(key: Option<&str>) -> bool {
    matches!(key, Some(k) if TIMESTAMP_FIELD_NAMES.contains(&k))
}

/// Encode a `serde_json::Value` into a Firestore REST v1 typed `Value` object.
/// Recognizes RFC3339 strings under timestamp keys (`created_at`, `expires_at`, `at`, `window_start`)
/// and preserves them as Firestore `timestampValue`s.
pub fn json_to_firestore_value(key_hint: Option<&str>, value: &Value) -> Value {
    match value {
        Value::Null => serde_json::json!({ "nullValue": Value::Null }),
        Value::Bool(b) => serde_json::json!({ "booleanValue": b }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                serde_json::json!({ "integerValue": i.to_string() })
            } else if let Some(u) = n.as_u64() {
                if u <= i64::MAX as u64 {
                    serde_json::json!({ "integerValue": u.to_string() })
                } else {
                    serde_json::json!({
                        "mapValue": {
                            "fields": {
                                FIRESTORE_LOSSLESS_U64_TAG: { "stringValue": u.to_string() }
                            }
                        }
                    })
                }
            } else if let Some(f) = n.as_f64() {
                serde_json::json!({ "doubleValue": f })
            } else {
                serde_json::json!({ "nullValue": Value::Null })
            }
        }
        Value::String(s) => {
            if is_timestamp_field(key_hint) {
                if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                    let formatted = dt
                        .with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Micros, true);
                    return serde_json::json!({ "timestampValue": formatted });
                }
            }
            serde_json::json!({ "stringValue": s })
        }
        Value::Array(items) => {
            if items.is_empty() {
                serde_json::json!({ "arrayValue": {} })
            } else {
                let encoded: Vec<Value> = items
                    .iter()
                    .map(|v| json_to_firestore_value(None, v))
                    .collect();
                serde_json::json!({ "arrayValue": { "values": encoded } })
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                serde_json::json!({ "mapValue": {} })
            } else {
                let fields = json_to_firestore_fields(map);
                serde_json::json!({ "mapValue": { "fields": fields } })
            }
        }
    }
}

/// Encode a JSON object map into Firestore REST v1 `fields`.
pub fn json_to_firestore_fields(obj: &Map<String, Value>) -> Map<String, Value> {
    let mut fields = Map::with_capacity(obj.len());
    for (k, v) in obj {
        fields.insert(k.clone(), json_to_firestore_value(Some(k.as_str()), v));
    }
    fields
}

/// Decode a Firestore REST v1 typed `Value` object back into a plain `serde_json::Value`.
pub fn firestore_value_to_json(fv: &Value) -> Value {
    let Some(obj) = fv.as_object() else {
        return Value::Null;
    };
    if obj.contains_key("nullValue") {
        return Value::Null;
    }
    if let Some(b) = obj.get("booleanValue").and_then(Value::as_bool) {
        return Value::Bool(b);
    }
    if let Some(iv) = obj.get("integerValue") {
        if let Some(s) = iv.as_str() {
            if let Ok(i) = s.parse::<i64>() {
                return Value::Number(Number::from(i));
            }
            if let Ok(u) = s.parse::<u64>() {
                return Value::Number(Number::from(u));
            }
        } else if let Some(i) = iv.as_i64() {
            return Value::Number(Number::from(i));
        }
        return Value::Null;
    }
    if let Some(dv) = obj.get("doubleValue") {
        if let Some(f) = dv.as_f64() {
            return Number::from_f64(f)
                .map(Value::Number)
                .unwrap_or(Value::Null);
        }
        if let Some(s) = dv.as_str() {
            if let Ok(f) = s.parse::<f64>() {
                return Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null);
            }
        }
        return Value::Null;
    }
    if let Some(s) = obj.get("stringValue").and_then(Value::as_str) {
        return Value::String(s.to_string());
    }
    if let Some(ts) = obj.get("timestampValue").and_then(Value::as_str) {
        return Value::String(ts.to_string());
    }
    if let Some(arr_obj) = obj.get("arrayValue").and_then(Value::as_object) {
        let items = arr_obj
            .get("values")
            .and_then(Value::as_array)
            .map(|vals| vals.iter().map(firestore_value_to_json).collect())
            .unwrap_or_default();
        return Value::Array(items);
    }
    if let Some(map_obj) = obj.get("mapValue").and_then(Value::as_object) {
        if let Some(fields) = map_obj.get("fields").and_then(Value::as_object) {
            if fields.len() == 1 {
                if let Some(u_str) = fields
                    .get(FIRESTORE_LOSSLESS_U64_TAG)
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("stringValue"))
                    .and_then(Value::as_str)
                {
                    if let Ok(u) = u_str.trim().parse::<u64>() {
                        return Value::Number(Number::from(u));
                    }
                }
            }
        }
        let map = map_obj
            .get("fields")
            .and_then(Value::as_object)
            .map(firestore_fields_to_json)
            .unwrap_or_default();
        return Value::Object(map);
    }
    Value::Null
}

/// Decode Firestore REST v1 `fields` into a plain `serde_json::Map`.
pub fn firestore_fields_to_json(fields: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::with_capacity(fields.len());
    for (k, v) in fields {
        out.insert(k.clone(), firestore_value_to_json(v));
    }
    out
}

pub fn to_list_item(rec: &SavedScenarioRecord) -> SavedScenarioListItem {
    SavedScenarioListItem {
        id: rec.id.clone(),
        name: rec.name.clone(),
        tags: rec.tags.clone(),
        created_at: rec.created_at,
        owner_label: rec.owner_label.clone(),
        portfolio_name: rec.portfolio_name.clone(),
        portfolio_key: rec.portfolio_key.clone(),
        requested_as_of_date: rec.reproducibility.requested_as_of_date,
        effective_as_of_date: rec.reproducibility.effective_as_of_date,
        narrative_mode: rec.reproducibility.narrative_mode,
        total_pnl: rec.result.portfolio_pnl.total_pnl,
        portfolio_nav: rec.result.portfolio_nav,
    }
}

pub(super) fn payload_size_bytes(payload: &Value) -> Result<usize> {
    serde_json::to_vec(payload)
        .map(|v| v.len())
        .map_err(|e| NamiError::Internal(format!("Failed to measure payload size: {e}")))
}

pub(super) fn check_doc_size(payload: &Value, label: &str) -> Result<()> {
    let raw_size = payload_size_bytes(payload)?;
    if raw_size > MAX_FIRESTORE_DOC_BYTES {
        return Err(NamiError::TooLarge(format!(
            "{label} payload is {raw_size} bytes; exceeds document size limit of {MAX_FIRESTORE_DOC_BYTES}."
        )));
    }
    if let Some(obj) = payload.as_object() {
        let encoded = serde_json::json!({ "fields": json_to_firestore_fields(obj) });
        let encoded_size = payload_size_bytes(&encoded)?;
        if encoded_size > MAX_FIRESTORE_DOC_BYTES {
            return Err(NamiError::TooLarge(format!(
                "{label} encoded payload is {encoded_size} bytes; exceeds document size limit of {MAX_FIRESTORE_DOC_BYTES}."
            )));
        }
    }
    Ok(())
}

pub(super) fn window_expired(window_start: Option<DateTime<Utc>>, window_seconds: u64) -> bool {
    let Some(start) = window_start else {
        return true;
    };
    Utc::now() - start > chrono::Duration::seconds(window_seconds as i64)
}

pub(super) fn doc_id_from_name(name: &str) -> String {
    name.rsplit('/').next().unwrap_or(name).to_string()
}

pub(super) fn parse_usage_doc(map: &Map<String, Value>) -> DailyUsageDoc {
    let get_f64 = |k: &str| {
        map.get(k)
            .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|i| i as f64)))
            .unwrap_or(0.0)
    };
    let get_u64 = |k: &str| {
        map.get(k)
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_i64().map(|i| i.max(0) as u64))
                    .or_else(|| v.as_f64().map(|f| f.max(0.0) as u64))
            })
            .unwrap_or(0)
    };
    DailyUsageDoc {
        spent: get_f64("spent"),
        reserved: get_f64("reserved"),
        runs: get_u64("runs"),
        calls: get_u64("calls"),
        tokens_in: get_u64("tokens_in"),
        tokens_out: get_u64("tokens_out"),
    }
}

pub(super) fn parse_throttle_doc(map: &Map<String, Value>) -> (u32, Option<DateTime<Utc>>) {
    let count = map
        .get("count")
        .and_then(|v| v.as_u64().or_else(|| v.as_i64().map(|i| i.max(0) as u64)))
        .unwrap_or(0) as u32;
    let window_start = map
        .get("window_start")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&Utc));
    (count, window_start)
}

#[derive(Debug, Deserialize)]
pub(super) struct FirestoreDocument {
    pub(super) name: String,
    #[serde(default)]
    pub(super) fields: Map<String, Value>,
    #[serde(default, rename = "updateTime")]
    pub(super) update_time: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ListDocumentsResponse {
    #[serde(default)]
    pub(super) documents: Vec<FirestoreDocument>,
    #[serde(rename = "nextPageToken")]
    pub(super) next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BeginTransactionResponse {
    pub(super) transaction: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RunQueryRow {
    pub(super) document: Option<FirestoreDocument>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BatchGetRow {
    pub(super) found: Option<FirestoreDocument>,
    #[allow(dead_code)]
    pub(super) missing: Option<String>,
}
