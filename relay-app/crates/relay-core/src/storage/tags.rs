use super::models::RelayItemMeta;
use super::RelayDb;
use chrono::Utc;
use rusqlite::params;
use std::collections::HashSet;

/// Normalize tags by trimming whitespace, lowercasing, deduplicating (preserving order),
/// and dropping empty values.
pub fn normalize_tags<I, S>(tags: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in tags {
        let norm = raw.as_ref().trim().to_lowercase();
        if norm.is_empty() {
            continue;
        }
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    out
}

/// Split a search query into required `#tag` filter tokens (lowercased, without `#`)
/// and the remaining free-text query string (lowercased).
pub fn parse_search_query_tokens(query: &str) -> (Vec<String>, String) {
    let mut tag_filters = Vec::new();
    let mut seen_tags = HashSet::new();
    let mut text_parts = Vec::new();
    for token in query.split_whitespace() {
        if let Some(rest) = token.strip_prefix('#') {
            let tag = rest.trim().to_lowercase();
            if !tag.is_empty() {
                if seen_tags.insert(tag.clone()) {
                    tag_filters.push(tag);
                }
                continue;
            }
        }
        text_parts.push(token.to_lowercase());
    }
    (tag_filters, text_parts.join(" "))
}

/// Client-side fallback matcher used before debounced SQLite search results arrive.
pub fn item_matches_query_fallback(
    title: &str,
    preview_text: &str,
    tags: &[String],
    query: &str,
) -> bool {
    let (tag_filters, remaining) = parse_search_query_tokens(query);
    if !tag_filters.is_empty()
        && !tag_filters
            .iter()
            .all(|tf| tags.iter().any(|t| t == tf))
    {
        return false;
    }
    if remaining.is_empty() {
        return true;
    }
    title.to_lowercase().contains(&remaining)
        || preview_text.to_lowercase().contains(&remaining)
        || tags.iter().any(|t| t.contains(&remaining))
}

pub(super) fn parse_tags_json(tags_json: &str) -> Vec<String> {
    let trimmed = tags_json.trim();
    if trimmed.is_empty() || trimmed == "[]" {
        return Vec::new();
    }
    serde_json::from_str::<Vec<String>>(trimmed)
        .map(normalize_tags)
        .unwrap_or_default()
}

pub(super) fn tags_json_contains_substr(tags_json: &str, query_lower: &str) -> bool {
    parse_tags_json(tags_json)
        .iter()
        .any(|t| t.contains(query_lower))
}

pub(super) fn tags_json_matches_all_filters(tags_json: &str, tag_filters: &[String]) -> bool {
    if tag_filters.is_empty() {
        return true;
    }
    let tags = parse_tags_json(tags_json);
    tag_filters.iter().all(|tf| tags.iter().any(|t| t == tf))
}

impl RelayDb {
    pub fn set_item_tags(
        &mut self,
        item_id: &str,
        tags: &[String],
    ) -> Result<RelayItemMeta, String> {
        let normalized = normalize_tags(tags);
        let tags_json = serde_json::to_string(&normalized).unwrap_or_else(|_| "[]".to_string());
        let now = Utc::now().timestamp_millis();
        let updated = self
            .conn
            .execute(
                "UPDATE items SET tags_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![tags_json, now, item_id],
            )
            .map_err(|e| format!("Update item tags failed: {e}"))?;
        if updated == 0 {
            return Err(format!("Item not found: {item_id}"));
        }
        self.get_item_meta(item_id)?
            .ok_or_else(|| format!("Tagged item disappeared: {item_id}"))
    }
}
