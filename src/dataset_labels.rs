//! Display names shared by the native collection writer and the web explorer.
use std::collections::BTreeMap;

pub(crate) fn qualifiers(
    attributes: &BTreeMap<String, String>,
    pressure: Option<&[f64]>,
) -> Vec<String> {
    let mut values: Vec<_> = [
        ("consistency", "c"),
        ("source_definition", ""),
        ("cycle", "cycle-"),
        ("interval_start", "from-"),
        ("source_product", ""),
    ]
    .into_iter()
    .filter_map(|(key, prefix)| {
        attributes
            .get(key)
            .map(|v| format!("{prefix}{}", v.replace(':', "")))
    })
    .collect();
    if let Some(network) = attributes.get("network") {
        values.push(network.clone());
        if let Some(seconds) = attributes.get("cadence_seconds") {
            values.push(format!("{seconds}s"));
        }
    }
    if let Some(levels) = pressure {
        let label = match levels {
            [first, _, _, .., last] => format!("{first}-{last}hPa-{}levels", levels.len()),
            _ => format!(
                "{}hPa",
                levels
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        };
        values.push(label);
    } else if let Some(level) = attributes.get("level") {
        values.push(format!("level-{level}"));
    }
    values
}
