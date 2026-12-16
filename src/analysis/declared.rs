use std::collections::BTreeMap;

/// Nominal cadence from native dataset metadata, shared with the browser reader.
pub fn seconds(
    provider: &str,
    product: &str,
    calendar_dates: bool,
    attributes: &BTreeMap<String, String>,
) -> Option<u32> {
    if let Some(c) = attributes
        .get("cadence_seconds")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n > 0)
    {
        return Some(c);
    }
    if let Some(c) = attributes
        .get("time_step")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n > 0)
    {
        return c.checked_mul(60);
    }
    if provider == "inmet" && product == "automatic" {
        return Some(3600);
    }
    if calendar_dates {
        return Some(86400);
    }
    None
}
