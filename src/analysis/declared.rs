use std::collections::BTreeMap;

/// Nominal cadence from native dataset metadata, shared with the browser reader.
pub fn seconds(attributes: &BTreeMap<String, String>) -> Option<u32> {
    attributes
        .get("cadence_seconds")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n > 0)
}
