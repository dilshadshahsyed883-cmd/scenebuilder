// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared, deterministic preset-catalogue paging for Live and Headless.
//!
//! Catalogue rows are always sourced by the native editor libraries. This
//! module only applies the transport contract: filtering, pagination and a
//! fingerprint of the complete unfiltered catalogue.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const SCHEMA_VERSION: u64 = 1;

fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut sorted = std::collections::BTreeMap::new();
            for (key, value) in fields {
                sorted.insert(key.clone(), canonical(value));
            }
            let mut result = serde_json::Map::new();
            for (key, value) in sorted {
                result.insert(key, value);
            }
            Value::Object(result)
        }
        Value::Array(values) => Value::Array(values.iter().map(canonical).collect()),
        _ => value.clone(),
    }
}

/// Stable SHA-256 fingerprint of all rows, independent of JSON object-key order.
pub fn fingerprint(entries: &[Value]) -> Result<String, String> {
    let value = canonical(&Value::Array(entries.to_vec()));
    let bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// Apply the common catalogue query and pagination contract.
///
/// The fingerprint is computed before filtering/pagination so clients can
/// detect additions, removals and edits even when the current page is unchanged.
pub fn page(entries: Vec<Value>, args: &Value) -> Result<Value, String> {
    page_with_fingerprint(entries.clone(), entries, args)
}

/// Apply paging to a filtered view while fingerprinting the complete family.
///
/// Collection/availability filters are presentation filters. They must not
/// make the family fingerprint change merely because a client is viewing a
/// different subset, nor hide edits to presets outside that subset.
pub fn page_with_fingerprint(
    entries: Vec<Value>,
    fingerprint_entries: Vec<Value>,
    args: &Value,
) -> Result<Value, String> {
    let family = args
        .get("family")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing preset family".to_owned())?;
    let query = match args.get("query") {
        None => String::new(),
        Some(value) => value
            .as_str()
            .filter(|query| query.chars().count() <= 128)
            .ok_or_else(|| "Invalid catalogue query".to_owned())?
            .to_lowercase(),
    };
    let offset = match args.get("offset") {
        None => 0usize,
        Some(value) => value
            .as_u64()
            .and_then(|number| usize::try_from(number).ok())
            .ok_or_else(|| "Invalid catalogue offset".to_owned())?,
    };
    let limit = match args.get("limit") {
        None => 50usize,
        Some(value) => value
            .as_u64()
            .filter(|number| (1..=100).contains(number))
            .ok_or_else(|| "Invalid catalogue limit".to_owned())? as usize,
    };

    let catalogue_fingerprint = fingerprint(&fingerprint_entries)?;
    let mut filtered = entries;
    if !query.is_empty() {
        filtered.retain(|entry| {
            ["id", "name", "family", "category"].iter().any(|key| {
                entry[*key]
                    .as_str()
                    .is_some_and(|value| value.to_lowercase().contains(&query))
            }) || entry["tags"].as_array().is_some_and(|tags| {
                tags.iter()
                    .filter_map(Value::as_str)
                    .any(|tag| tag.to_lowercase().contains(&query))
            })
        });
    }

    let total = filtered.len();
    let page: Vec<_> = filtered.into_iter().skip(offset).take(limit).collect();
    let next = offset.saturating_add(page.len());
    Ok(json!({
        "family": family,
        "total": total,
        "offset": offset,
        "entries": page,
        "nextOffset": (next < total).then_some(next),
        "catalogueSchemaVersion": SCHEMA_VERSION,
        "catalogueFingerprint": catalogue_fingerprint
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_ignores_object_key_order_but_tracks_preset_changes() {
        let first = vec![json!({"id":"fade","name":"Fade","settings":{"duration":1.0,"easing":"linear"}})];
        let reordered = vec![json!({"settings":{"easing":"linear","duration":1.0},"name":"Fade","id":"fade"})];
        let changed = vec![json!({"id":"fade","name":"Fade","settings":{"duration":2.0,"easing":"linear"}})];
        assert_eq!(fingerprint(&first).unwrap(), fingerprint(&reordered).unwrap());
        assert_ne!(fingerprint(&first).unwrap(), fingerprint(&changed).unwrap());
    }

    #[test]
    fn query_and_pagination_share_one_contract() {
        let entries = vec![
            json!({"id":"motion.push-in","name":"Push In"}),
            json!({"id":"motion.push-out","name":"Push Out"}),
            json!({"id":"motion.fade","name":"Fade"}),
        ];
        let page = page(entries, &json!({"family":"animation","query":"PUSH","limit":1})).unwrap();
        assert_eq!(page["total"], 2);
        assert_eq!(page["entries"][0]["id"], "motion.push-in");
        assert_eq!(page["nextOffset"], 1);
        assert_eq!(page["catalogueSchemaVersion"], SCHEMA_VERSION);
        assert!(page["catalogueFingerprint"].as_str().is_some());
    }

    #[test]
    fn fingerprint_tracks_the_complete_family_not_a_filtered_page() {
        let complete = vec![
            json!({"id":"one","name":"One"}),
            json!({"id":"two","name":"Two"}),
        ];
        let visible = vec![complete[0].clone()];
        let first = page_with_fingerprint(
            visible.clone(), complete.clone(),
            &json!({"family":"effect","collection":"featured"}),
        ).unwrap();
        let second = page_with_fingerprint(
            visible, complete.clone(),
            &json!({"family":"effect","collection":"recent"}),
        ).unwrap();
        assert_eq!(first["catalogueFingerprint"], second["catalogueFingerprint"]);

        let changed_complete = vec![
            complete[0].clone(),
            json!({"id":"two","name":"Renamed"}),
        ];
        let changed = page_with_fingerprint(
            vec![changed_complete[0].clone()],
            changed_complete,
            &json!({"family":"effect","collection":"featured"}),
        ).unwrap();
        assert_ne!(first["catalogueFingerprint"], changed["catalogueFingerprint"]);
    }

    #[test]
    fn invalid_pagination_is_rejected() {
        let entries = vec![json!({"id":"fade","name":"Fade"})];
        assert!(page(entries.clone(), &json!({"family":"animation","limit":101})).is_err());
        assert!(page(entries, &json!({"family":"animation","offset":-1})).is_err());
    }
}
