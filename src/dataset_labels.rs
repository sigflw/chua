//! Display names shared by the native collection writer and the web explorer.
use std::collections::BTreeMap;

pub(crate) fn route(product: &str) -> &str {
    if product.starts_with("network=") {
        "gauges"
    } else {
        product
    }
}

pub(crate) fn qualifiers(
    product: &str,
    attributes: &BTreeMap<String, String>,
    pressure: Option<&[f64]>,
) -> Vec<String> {
    let mut values: Vec<_> = [
        ("consistency", "c"),
        ("source_definition", ""),
        ("cycle", "cycle-"),
        ("interval_start", "from-"),
    ]
    .into_iter()
    .filter_map(|(key, prefix)| {
        attributes
            .get(key)
            .map(|v| format!("{prefix}{}", v.replace(':', "")))
    })
    .collect();
    if route(product) != product {
        values.push(product.replace('=', "-").replace(';', "--"));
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
