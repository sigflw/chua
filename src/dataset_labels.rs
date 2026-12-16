//! Display names shared by the native collection writer and the web explorer.
use std::{borrow::Cow, collections::BTreeMap};

pub(crate) fn source<'a>(provider: &'a str, product: &'a str) -> (&'a str, Cow<'a, str>) {
    match provider {
        "era5-icechunk" => ("ecmwf", format!("era5-icechunk-{product}").into()),
        "era5t" => ("ecmwf", format!("era5t-{product}").into()),
        "uniplu-br" if product.starts_with("network=") => ("uniplu-br", "gauges".into()),
        _ => (provider, product.into()),
    }
}

pub(crate) fn qualifiers(product: &str, attributes: &BTreeMap<String, String>) -> Vec<String> {
    let mut values = Vec::new();
    for (key, label) in [
        ("consistency", "c"),
        ("cycle", "cycle-"),
        ("interval_start", "from-"),
        ("level", "level-"),
    ] {
        if let Some(value) = attributes.get(key).filter(|value| !value.is_empty()) {
            values.push(format!(
                "{label}{}",
                if matches!(key, "cycle" | "interval_start") {
                    value.replace(':', "")
                } else {
                    value.clone()
                }
            ));
        }
    }
    if let Some(value) = attributes.get("source_definition") {
        // ANA uses an ana_<variable>_ prefix even though the variable has its own label.
        values.push(value.splitn(3, '_').nth(2).unwrap_or(value).to_string());
    }
    if product.starts_with("network=") {
        values.extend(product.split(';').filter_map(|part| {
            let (kind, value) = part.split_once('=')?;
            matches!(kind, "network" | "cadence" | "utc" | "time")
                .then(|| format!("{kind}-{value}"))
        }));
    }
    values
}
