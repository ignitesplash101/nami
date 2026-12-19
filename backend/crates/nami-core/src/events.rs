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

#[derive(Debug, Default)]
struct RawEventBuilder {
    name: Option<String>,
    start_date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
    tags: Option<Vec<String>>,
    description: Option<String>,
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn parse_inline_tags(raw: &str) -> Result<Vec<String>> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| {
            NamiError::Validation(format!("Invalid inline tags list in YAML: '{trimmed}'"))
        })?;
    let mut tags = Vec::new();
    for item in inner.split(',') {
        let cleaned = unquote_yaml_scalar(item);
        if !cleaned.is_empty() {
            tags.push(cleaned);
        }
    }
    Ok(tags)
}

/// Strict zero-dependency parser for `data/historical_events.yaml`'s flat event registry schema.
/// Supports comments, inline `[tag, ...]` and block `- tag` sequences, and literal/folded
/// multiline `description: |` / `>` blocks while rejecting duplicate IDs and missing fields.
fn parse_events_yaml(
    yaml_text: &str,
    source_label: &str,
) -> Result<IndexMap<String, HistoricalEvent>> {
    let valid_tags: HashSet<&str> = VALID_TAGS.iter().copied().collect();
    let lines: Vec<&str> = yaml_text.lines().collect();
    let mut i = 0;
    let mut in_events = false;
    let mut current_id: Option<String> = None;
    let mut current = RawEventBuilder::default();
    let mut out = IndexMap::new();

    let flush_event = |id_opt: &mut Option<String>,
                       builder: &mut RawEventBuilder,
                       out: &mut IndexMap<String, HistoricalEvent>|
     -> Result<()> {
        let Some(id) = id_opt.take() else {
            return Ok(());
        };
        let b = std::mem::take(builder);
        let name = b.name.filter(|s| !s.is_empty()).ok_or_else(|| {
            NamiError::Validation(format!("Event '{id}' missing required field 'name'"))
        })?;
        let start_date = b.start_date.ok_or_else(|| {
            NamiError::Validation(format!("Event '{id}' missing required field 'start_date'"))
        })?;
        let end_date = b.end_date.ok_or_else(|| {
            NamiError::Validation(format!("Event '{id}' missing required field 'end_date'"))
        })?;
        let tags = b.tags.ok_or_else(|| {
            NamiError::Validation(format!("Event '{id}' missing required field 'tags'"))
        })?;
        let description = b.description.unwrap_or_default().trim().to_string();
        if description.is_empty() {
            return Err(NamiError::Validation(format!(
                "Event '{id}' missing required field 'description'"
            )));
        }
        let days = (end_date - start_date).num_days();
        if days < MIN_WINDOW_DAYS {
            return Err(NamiError::Validation(format!(
                "Event '{id}' window is {days} days; minimum is {MIN_WINDOW_DAYS} days"
            )));
        }
        for tag in &tags {
            if !valid_tags.contains(tag.as_str()) {
                return Err(NamiError::Validation(format!(
                    "Event '{id}' has unknown tag '{tag}'"
                )));
            }
        }
        if out.contains_key(&id) {
            return Err(NamiError::Validation(format!(
                "Duplicate event id in historical_events.yaml: {id}"
            )));
        }
        out.insert(
            id.clone(),
            HistoricalEvent {
                id,
                name,
                start_date,
                end_date,
                tags,
                description,
            },
        );
        Ok(())
    };

    while i < lines.len() {
        let raw_line = lines[i].trim_end_matches('\r');
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        let indent = raw_line.bytes().take_while(|&b| b == b' ').count();
        if indent == 0 {
            if trimmed == "events:" {
                in_events = true;
            } else {
                flush_event(&mut current_id, &mut current, &mut out)?;
                in_events = false;
            }
            i += 1;
            continue;
        }
        if !in_events {
            i += 1;
            continue;
        }
        if indent == 2 {
            flush_event(&mut current_id, &mut current, &mut out)?;
            let Some(key) = trimmed.strip_suffix(':') else {
                return Err(NamiError::Validation(format!(
                    "Invalid event header in {source_label} line {}: '{trimmed}'",
                    i + 1
                )));
            };
            let id = unquote_yaml_scalar(key);
            if id.is_empty() {
                return Err(NamiError::Validation(format!(
                    "Empty event id in {source_label} line {}",
                    i + 1
                )));
            }
            current_id = Some(id);
            i += 1;
            continue;
        }
        if indent == 4 && current_id.is_some() {
            let Some((field, raw_val)) = trimmed.split_once(':') else {
                return Err(NamiError::Validation(format!(
                    "Invalid event field in {source_label} line {}: '{trimmed}'",
                    i + 1
                )));
            };
            let field = field.trim();
            let val = raw_val.trim();
            match field {
                "name" => {
                    current.name = Some(unquote_yaml_scalar(val));
                    i += 1;
                }
                "start_date" => {
                    let s = unquote_yaml_scalar(val);
                    let dt = NaiveDate::parse_from_str(&s, "%Y-%m-%d").map_err(|e| {
                        NamiError::Validation(format!(
                            "Invalid start_date '{s}' in {source_label} line {}: {e}",
                            i + 1
                        ))
                    })?;
                    current.start_date = Some(dt);
                    i += 1;
                }
                "end_date" => {
                    let s = unquote_yaml_scalar(val);
                    let dt = NaiveDate::parse_from_str(&s, "%Y-%m-%d").map_err(|e| {
                        NamiError::Validation(format!(
                            "Invalid end_date '{s}' in {source_label} line {}: {e}",
                            i + 1
                        ))
                    })?;
                    current.end_date = Some(dt);
                    i += 1;
                }
                "tags" => {
                    if !val.is_empty() {
                        current.tags = Some(parse_inline_tags(val)?);
                        i += 1;
                    } else {
                        let mut list = Vec::new();
                        i += 1;
                        while i < lines.len() {
                            let l = lines[i].trim_end_matches('\r');
                            let t = l.trim();
                            if t.is_empty() || t.starts_with('#') {
                                i += 1;
                                continue;
                            }
                            let ind = l.bytes().take_while(|&b| b == b' ').count();
                            if ind <= 4 {
                                break;
                            }
                            let item = t.strip_prefix('-').ok_or_else(|| {
                                NamiError::Validation(format!(
                                    "Expected '- <tag>' in {source_label} line {}",
                                    i + 1
                                ))
                            })?;
                            let tag = unquote_yaml_scalar(item);
                            if !tag.is_empty() {
                                list.push(tag);
                            }
                            i += 1;
                        }
                        current.tags = Some(list);
                    }
                }
                "description" => {
                    if val == "|" || val == "|-" || val == ">" || val == ">-" {
                        let folded = val.starts_with('>');
                        let mut block_lines: Vec<String> = Vec::new();
                        let mut block_indent: Option<usize> = None;
                        i += 1;
                        while i < lines.len() {
                            let l = lines[i].trim_end_matches('\r');
                            if l.trim().is_empty() {
                                block_lines.push(String::new());
                                i += 1;
                                continue;
                            }
                            let ind = l.bytes().take_while(|&b| b == b' ').count();
                            if ind <= 4 {
                                break;
                            }
                            let base = *block_indent.get_or_insert(ind);
                            let slice_at = ind.min(base);
                            block_lines.push(l[slice_at..].to_string());
                            i += 1;
                        }
                        let joined = if folded {
                            block_lines.join(" ")
                        } else {
                            block_lines.join("\n")
                        };
                        current.description = Some(joined);
                    } else {
                        current.description = Some(unquote_yaml_scalar(val));
                        i += 1;
                    }
                }
                other => {
                    return Err(NamiError::Validation(format!(
                        "Unknown event field '{other}' in {source_label} line {}",
                        i + 1
                    )));
                }
            }
            continue;
        }
        return Err(NamiError::Validation(format!(
            "Unexpected indentation in {source_label} line {}: '{trimmed}'",
            i + 1
        )));
    }
    flush_event(&mut current_id, &mut current, &mut out)?;
    if out.is_empty() {
        return Err(NamiError::Validation(format!(
            "No historical events found in {source_label}"
        )));
    }
    Ok(out)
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
    parse_events_yaml(&raw, &path.display().to_string())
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

    #[test]
    fn parser_supports_block_tags_and_rejects_duplicates_short_windows_and_unknown_tags() {
        let valid_block = r#"
events:
  sample-block-2024:
    name: Sample Block Event
    start_date: 2024-01-01
    end_date: 2024-01-10
    tags:
      - banking
      - currency
    description: |
      Line one of description.
      Line two of description.
"#;
        let parsed = parse_events_yaml(valid_block, "inline-test").unwrap();
        assert_eq!(parsed.len(), 1);
        let ev = &parsed["sample-block-2024"];
        assert_eq!(ev.tags, vec!["banking", "currency"]);
        assert!(ev.description.contains("Line two"));

        let bad_tag = valid_block.replace("- currency", "- nonexistent-tag");
        assert!(parse_events_yaml(&bad_tag, "bad-tag").is_err());

        let too_short = valid_block.replace("2024-01-10", "2024-01-02");
        assert!(parse_events_yaml(&too_short, "short").is_err());

        let dup = format!("{valid_block}\n  sample-block-2024:\n    name: Dup\n    start_date: 2024-02-01\n    end_date: 2024-02-10\n    tags: [banking]\n    description: Dup\n");
        assert!(check_duplicate_event_keys(&dup).is_err());
    }
}
