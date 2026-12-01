//! Native station parsers extracted from mgb-ops, without its hourly transformations.
use crate::{Batch, DateRange, SeriesBuilder};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};

fn in_range(time: &str, range: DateRange) -> Result<bool> {
    Ok(range.contains(NaiveDate::parse_from_str(
        time.get(..10).context("short source time")?,
        "%Y-%m-%d",
    )?))
}
pub fn ana_xml(bytes: &[u8], station: &str, range: DateRange) -> Result<Vec<Batch>> {
    let document = roxmltree::Document::parse(std::str::from_utf8(bytes)?)?;
    let mut builders = BTreeMap::new();
    let mut recognized = ["DataTable", "NewDataSet", "DocumentElement"]
        .contains(&document.root_element().tag_name().name());
    for node in document.descendants().filter(|n| n.is_element()) {
        if node.has_tag_name("Fault") {
            bail!("ANA returned a SOAP fault");
        }
        if !node.has_tag_name("DadosHidrometereologicos") {
            continue;
        }
        recognized = true;
        let field = |name| {
            node.children()
                .find(|n| n.has_tag_name(name))
                .and_then(|n| n.text())
        };
        if field("CodEstacao")
            .is_none_or(|s| s.trim_start_matches('0') != station.trim_start_matches('0'))
        {
            continue;
        }
        let time = field("DataHora").context("ANA XML record has no timestamp")?;
        if !in_range(time, range)? {
            continue;
        }
        for (field_name, variable, unit) in [
            ("Chuva", "rain", "mm"),
            ("Nivel", "level", "cm"),
            ("Vazao", "flow", "m3/s"),
        ] {
            let raw = field(field_name).unwrap_or("").trim();
            let value = if raw.is_empty() {
                None
            } else {
                Some(
                    raw.replace(',', ".")
                        .parse::<f64>()
                        .with_context(|| format!("invalid ANA {field_name}"))?,
                )
            };
            let builder = builders.entry(variable).or_insert_with(|| {
                SeriesBuilder::new(
                    &format!("ana/telemetry-xml/{station}/{variable}"),
                    "ana",
                    "telemetry-xml",
                    station,
                    variable,
                    unit,
                    "as_published",
                    "as_published",
                )
            });
            builder.push(time, value)?;
        }
    }
    ensure!(recognized, "unexpected ANA XML root");
    builders.into_values().map(SeriesBuilder::finish).collect()
}

#[derive(Clone, Copy, Debug)]
pub enum BndmetProduct {
    Rain,
    Speed,
    Direction,
}
impl BndmetProduct {
    pub fn code(self) -> &'static str {
        match self {
            Self::Rain => "I175",
            Self::Speed => "I111",
            Self::Direction => "I113",
        }
    }
    pub fn variable(self) -> &'static str {
        match self {
            Self::Rain => "rain",
            Self::Speed => "wind_speed",
            Self::Direction => "wind_direction",
        }
    }
}
pub fn bndmet(
    bytes: &[u8],
    station: &str,
    product: BndmetProduct,
    range: DateRange,
) -> Result<Vec<Batch>> {
    let payload: Value = serde_json::from_slice(bytes)?;
    let rows = payload
        .as_array()
        .or_else(|| payload.get("data")?.as_array())
        .or_else(|| payload.pointer("/data/data")?.as_array())
        .context("unexpected BNDMET schema")?;
    let variable = product.variable();
    let mut builder = SeriesBuilder::new(
        &format!("inmet/bndmet/{station}/{variable}"),
        "inmet",
        "bndmet",
        station,
        variable,
        match product {
            BndmetProduct::Rain => "mm",
            BndmetProduct::Speed => "m/s",
            BndmetProduct::Direction => "degree",
        },
        "as_published",
        "as_published",
    );
    for row in rows {
        let (at, raw) = if let Some(pair) = row.as_array() {
            ensure!(pair.len() >= 2, "short BNDMET pair");
            (&pair[0], &pair[1])
        } else {
            if let Some(code) = row.get("codigo").or_else(|| row.get("station_code")) {
                ensure!(
                    code.as_str()
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case(station)),
                    "BNDMET returned a different station"
                );
            }
            let at = [
                "timestamp",
                "time",
                "datetime",
                "observed_at",
                "dataHora",
                "date",
            ]
            .iter()
            .find_map(|k| row.get(k).filter(|v| !v.is_null()))
            .context("BNDMET timestamp missing")?;
            let raw = row
                .get("value")
                .or_else(|| {
                    matches!(product, BndmetProduct::Rain)
                        .then(|| row.get("chuva").or_else(|| row.get("rain")))
                        .flatten()
                })
                .context("BNDMET measurement missing")?;
            (at, raw)
        };
        let time = if let Some(s) = at.as_str() {
            if NaiveDateTime::parse_from_str(s, "%d/%m/%Y %H:%M").is_ok() {
                NaiveDateTime::parse_from_str(s, "%d/%m/%Y %H:%M")?
                    .format("%Y-%m-%dT%H:%M")
                    .to_string()
            } else {
                s.to_owned()
            }
        } else {
            DateTime::from_timestamp_millis(at.as_i64().context("invalid BNDMET timestamp")?)
                .context("BNDMET timestamp out of range")?
                .to_rfc3339()
        };
        if !in_range(&time, range)? {
            continue;
        }
        let value = if raw.is_null() || raw.as_str().is_some_and(|s| matches!(s.trim(), "" | "-")) {
            None
        } else {
            Some(
                raw.as_f64()
                    .or_else(|| raw.as_str()?.parse().ok())
                    .context("invalid BNDMET value")?,
            )
        };
        builder.push(&time, value)?;
    }
    if builder.is_empty() {
        Ok(Vec::new())
    } else {
        Ok(vec![builder.finish()?])
    }
}

#[derive(Deserialize)]
struct OnsRow {
    id_reservatorio: String,
    din_instante: String,
    val_vazaoafluente: String,
    val_vazaodefluente: String,
}
pub fn ons(
    bytes: impl Read,
    reservoirs: &BTreeSet<String>,
    range: DateRange,
) -> Result<Vec<Batch>> {
    let mut csv = csv::ReaderBuilder::new()
        .delimiter(b';')
        .trim(csv::Trim::All)
        .from_reader(bytes);
    let mut builders = BTreeMap::new();
    for row in csv.deserialize::<OnsRow>() {
        let row = row?;
        if !reservoirs.is_empty() && !reservoirs.contains(&row.id_reservatorio) {
            continue;
        }
        if !in_range(&row.din_instante, range)? {
            continue;
        }
        for (variable, raw) in [
            ("inflow", row.val_vazaoafluente),
            ("outflow", row.val_vazaodefluente),
        ] {
            let value = if raw.is_empty() {
                None
            } else {
                Some(raw.parse::<f64>().context("invalid ONS flow")?)
            };
            let key = format!("ons/hourly/{}/{variable}", row.id_reservatorio);
            let builder = builders.entry(key.clone()).or_insert_with(|| {
                SeriesBuilder::new(
                    &key,
                    "ons",
                    "hourly",
                    &row.id_reservatorio,
                    variable,
                    "m3/s",
                    "as_published",
                    "America/Sao_Paulo",
                )
            });
            // Source 23:59 labels, negative measurements and fractional values stay intact.
            builder.push(&row.din_instante, value)?;
        }
    }
    builders.into_values().map(SeriesBuilder::finish).collect()
}
