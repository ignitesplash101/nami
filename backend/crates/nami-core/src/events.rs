use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::NaiveDate;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::errors::{NamiError, Result};

pub const MIN_WINDOW_DAYS: i64 = 3;

pub const VALID_TAGS: &[&str] = &[
    "trade-war",
    "pandemic",
    "inflation",
    "geopolitical",
    "banking",
    "energy",
    "central-bank",
    "currency",
    "technology",
    "volatility",
    "credit",
    "disaster",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoricalEvent {
    pub id: String,
    pub name: String,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub tags: Vec<String>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventSummary {
    pub id: String,
    pub name: String,
    pub start_date: String,
    pub end_date: String,
    pub tags: Vec<String>,
    pub description: String,
}

#[derive(Debug, Deserialize)]
struct RawEventEntry {
    name: String,
    start_date: NaiveDate,
    end_date: NaiveDate,
    tags: Vec<String>,
    description: String,
}

/// Locate a repository data file across local dev (`data/...`, `../../data/...`)
/// and Docker container (`/app/data/...`) layouts.
pub fn locate_data_file(filename: &str) -> Result<PathBuf> {
    let candidates = [
        PathBuf::from("data").join(filename),
        PathBuf::from("../data").join(filename),
        PathBuf::from("../../data").join(filename),
        PathBuf::from("../../../data").join(filename),
        PathBuf::from("/app/data").join(filename),
    ];
    for p in &candidates {
        if p.is_file() {
            return Ok(p.clone());
        }
    }
    if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
        let mut cur = PathBuf::from(manifest_dir);
        for _ in 0..5 {
            let candidate = cur.join("data").join(filename);
            if candidate.is_file() {
                return Ok(candidate);
            }
            if !cur.pop() {
                break;
            }
        }
    }
    Err(NamiError::Config(format!(
        "Could not locate data/{filename}"
    )))
}

/// Check for duplicate top-level event keys under `events:` in raw YAML text.
fn check_duplicate_event_keys(yaml_text: &str) -> Result<()> {
    let mut in_events = false;
    let mut seen = HashSet::new();
    for line in yaml_text.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.is_empty() || trimmed_end.trim_start().starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            in_events = trimmed_end.starts_with("events:");
            continue;
        }
        if in_events && line.starts_with("  ") && !line.starts_with("   ") {
            let key_part = line[2..].trim();
            if let Some(colon) = key_part.find(':') {
                let key = key_part[..colon].trim();
                if !key.is_empty() && !seen.insert(key.to_string()) {
                    return Err(NamiError::Validation(format!(
                        "Duplicate event id in historical_events.yaml: {key}"
                    )));
                }
            }
        }
    }
    Ok(())
}

pub fn load_events_from_path(path: &Path) -> Result<IndexMap<String, HistoricalEvent>> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| NamiError::Config(format!("Failed to read {}: {e}", path.display())))?;
    check_duplicate_event_keys(&raw)?;

    #[derive(Deserialize)]
    struct Root {
        events: IndexMap<String, RawEventEntry>,
    }

    let root: Root = serde_yml::from_str(&raw)
        .map_err(|e| NamiError::Validation(format!("Failed to parse {}: {e}", path.display())))?;

    let valid_tags: HashSet<&str> = VALID_TAGS.iter().copied().collect();
    let mut out = IndexMap::with_capacity(root.events.len());
    for (id, entry) in root.events {
        let days = (entry.end_date - entry.start_date).num_days();
        if days < MIN_WINDOW_DAYS {
            return Err(NamiError::Validation(format!(
                "Event '{id}' window is {days} days; minimum is {MIN_WINDOW_DAYS} days"
            )));
        }
        for tag in &entry.tags {
            if !valid_tags.contains(tag.as_str()) {
                return Err(NamiError::Validation(format!(
                    "Event '{id}' has unknown tag '{tag}'"
                )));
            }
        }
        out.insert(
            id.clone(),
            HistoricalEvent {
                id,
                name: entry.name,
                start_date: entry.start_date,
                end_date: entry.end_date,
                tags: entry.tags,
                description: entry.description.trim().to_string(),
            },
        );
    }
    Ok(out)
}

pub fn load_events() -> Result<&'static IndexMap<String, HistoricalEvent>> {
    static EVENTS: OnceLock<IndexMap<String, HistoricalEvent>> = OnceLock::new();
    if let Some(ev) = EVENTS.get() {
        return Ok(ev);
    }
    let path = locate_data_file("historical_events.yaml")?;
    let loaded = load_events_from_path(&path)?;
    let _ = EVENTS.set(loaded);
    Ok(EVENTS.get().expect("initialized"))
}

/// 12-char SHA-256 of `data/historical_events.yaml` with CRLF normalized to LF (`b5690fd2e9ab`).
pub fn events_version_for_path(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path)
        .map_err(|e| NamiError::Config(format!("Failed to read {}: {e}", path.display())))?;
    let mut normalized = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            normalized.push(b'\n');
            i += 2;
        } else {
            normalized.push(bytes[i]);
            i += 1;
        }
    }
    let digest = Sha256::digest(&normalized);
    Ok(hex::encode(digest)[..12].to_string())
}

pub fn events_version() -> Result<&'static str> {
    static VER: OnceLock<String> = OnceLock::new();
    if let Some(v) = VER.get() {
        return Ok(v.as_str());
    }
    let path = locate_data_file("historical_events.yaml")?;
    let v = events_version_for_path(&path)?;
    let _ = VER.set(v);
    Ok(VER.get().expect("initialized").as_str())
}

/// Filter strictly by completed event window (`event.end_date <= as_of`).
pub fn filter_events_as_of(
    events: &IndexMap<String, HistoricalEvent>,
    as_of: NaiveDate,
) -> IndexMap<String, HistoricalEvent> {
    events
        .iter()
        .filter(|(_, e)| e.end_date <= as_of)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub fn summarize_events(events: &IndexMap<String, HistoricalEvent>) -> Vec<EventSummary> {
    let mut list: Vec<&HistoricalEvent> = events.values().collect();
    list.sort_by_key(|e| e.start_date);
    list.into_iter()
        .map(|e| EventSummary {
            id: e.id.clone(),
            name: e.name.clone(),
            start_date: e.start_date.format("%Y-%m-%d").to_string(),
            end_date: e.end_date.format("%Y-%m-%d").to_string(),
            tags: e.tags.clone(),
            description: e.description.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_31_events_and_matches_golden_hash() {
        let events = load_events().expect("load historical_events.yaml");
        assert_eq!(events.len(), 31);
        assert!(events.contains_key("covid-crash-2020"));
        assert!(events.contains_key("ai-capex-shock-2025"));
        assert_eq!(events_version().unwrap(), "5be8155aae73");
    }

    #[test]
    fn filter_events_as_of_uses_end_date() {
        let events = load_events().unwrap();
        // covid-crash-2020 ends 2020-03-23; as_of 2020-03-20 must exclude it.
        let filtered = filter_events_as_of(events, NaiveDate::from_ymd_opt(2020, 3, 20).unwrap());
        assert!(!filtered.contains_key("covid-crash-2020"));
        assert!(filtered.contains_key("q4-trade-war-2018"));
    }
}
