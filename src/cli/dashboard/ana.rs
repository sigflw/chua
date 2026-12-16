use super::{Reply, payload_response, text_response};
use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use chua::store::{Collection, ana::InspectionFormat};
use hyper::StatusCode;
use percent_encoding::percent_decode_str;
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};

pub(super) fn response(root: &Path, route: &str, args: Option<&str>) -> Result<Reply> {
    let args = match query(args) {
        Ok(args) => args,
        Err(_) => {
            return Ok(text_response(
                StatusCode::BAD_REQUEST,
                "Invalid ANA inspection selection.",
            ));
        }
    };
    let collection = Collection::open(root)?;
    match route {
        "stations" => json(&collection.ana_inspection_stations()?),
        "records" => {
            let Ok(station) = station(&args) else {
                return Ok(text_response(
                    StatusCode::BAD_REQUEST,
                    "Provide an ANA station code.",
                ));
            };
            let bounds = date(&args, "start").and_then(|start| Ok((start, date(&args, "end")?)));
            let Ok((start, end)) = bounds else {
                return Ok(text_response(
                    StatusCode::BAD_REQUEST,
                    "Use YYYY-MM-DD for ANA inspection dates.",
                ));
            };
            if start.zip(end).is_some_and(|(a, b)| a > b) {
                return Ok(text_response(
                    StatusCode::BAD_REQUEST,
                    "Start date follows end date.",
                ));
            }
            json(&collection.ana_inspection(station, start, end)?)
        }
        "points" => {
            let source = match args.get("source").map(String::as_str) {
                Some("mdb-csv") => InspectionFormat::MdbCsv,
                Some("hidroweb-csv") => InspectionFormat::HidrowebCsv,
                _ => {
                    return Ok(text_response(
                        StatusCode::BAD_REQUEST,
                        "Unknown ANA inspection format.",
                    ));
                }
            };
            let (Ok(station), Some(id)) = (station(&args), args.get("survey")) else {
                return Ok(text_response(
                    StatusCode::BAD_REQUEST,
                    "Provide a station and survey.",
                ));
            };
            json(&collection.ana_survey_points(station, source, id)?)
        }
        _ => Ok(text_response(
            StatusCode::NOT_FOUND,
            "Unknown ANA inspection route.",
        )),
    }
}

fn json(value: &impl Serialize) -> Result<Reply> {
    Ok(payload_response(
        StatusCode::OK,
        "application/json",
        serde_json::to_vec(value)?,
    ))
}

fn query(query: Option<&str>) -> Result<BTreeMap<String, String>> {
    let mut args = BTreeMap::new();
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').context("invalid query argument")?;
            let value = percent_decode_str(&value.replace('+', " "))
                .decode_utf8()?
                .into_owned();
            ensure!(
                args.insert(key.to_owned(), value).is_none(),
                "duplicate query argument"
            );
        }
    }
    Ok(args)
}

fn station(args: &BTreeMap<String, String>) -> Result<&str> {
    let code = args.get("station").context("missing station code")?;
    ensure!(
        !code.is_empty() && code.bytes().all(|byte| byte.is_ascii_digit()),
        "invalid station code"
    );
    Ok(code)
}

fn date(args: &BTreeMap<String, String>, key: &str) -> Result<Option<NaiveDate>> {
    args.get(key)
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d"))
        .transpose()
        .map_err(Into::into)
}
