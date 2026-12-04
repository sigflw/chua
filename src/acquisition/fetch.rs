use crate::acquisition::{Batch, Report, Request, Source, providers};
use crate::store::Collection;
use anyhow::{Context, Result};
use std::path::Path;
fn store(
    request: &Request,
    collection: &mut Collection,
    report: &mut Report,
    mut batch: Batch,
) -> Result<()> {
    if !request.selected(&batch) {
        return Ok(());
    }
    let frame = batch.block.frame_size();
    let mut times = Vec::new();
    let mut values = Vec::new();
    for (i, time) in batch.block.times.iter().enumerate() {
        let date = chrono::NaiveDate::parse_from_str(
            time.get(..10).context("short source timestamp")?,
            "%Y-%m-%d",
        )?;
        if request.range.contains(date) {
            times.push(time.clone());
            values.extend_from_slice(&batch.block.values[i * frame..(i + 1) * frame]);
        }
    }
    if times.is_empty() {
        return Ok(());
    }
    batch.block.times = times;
    batch.block.values = values;
    batch.store(collection)?;
    report.batches += 1;
    report.samples += batch.block.times.len();
    report.values += batch.block.values.len();
    Ok(())
}
pub fn fetch(collection: &mut Collection, request: &Request, path: &Path) -> Result<Report> {
    request.validate()?;
    std::fs::create_dir_all(path)?;
    let mut report = Report::default();
    let mut emit = |batch| store(request, collection, &mut report, batch);
    let warnings = match request.source {
        Source::Era5t => {
            providers::ecmwf::era5t::validate(request)?;
            providers::ecmwf::era5t::fetch(request, path, &mut emit)?
        }
        Source::Cabra => {
            providers::cabra::validate(request)?;
            providers::cabra::fetch(request, path, &mut emit)?
        }
        Source::PardigNrt => providers::google::pardig_nrt::fetch(request, path, &mut emit)?,
        Source::PardigLr => providers::google::pardig_lr::fetch(request, path, &mut emit)?,
        Source::UnipluBr => providers::uniplu_br::fetch(request, path, &mut emit)?,
        Source::IfsAnalysis => {
            providers::ecmwf::ifs_analysis::validate(request)?;
            providers::ecmwf::ifs_analysis::fetch(request, path, &mut emit)?
        }
        Source::Era5Icechunk => {
            providers::ecmwf::era5_icechunk::validate(request)?;
            providers::ecmwf::era5_icechunk::fetch(request, path, &mut emit)?
        }
        Source::AnaConventional => {
            providers::ana::conventional::validate(request)?;
            providers::ana::conventional::fetch(request, path, &mut emit)?
        }
        Source::AnaTelemetry => {
            providers::ana::telemetry_json::validate(request)?;
            providers::ana::telemetry_json::fetch(request, path, &mut emit)?
        }
        Source::AnaXml => {
            providers::ana::telemetry_xml::validate(request)?;
            providers::ana::telemetry_xml::fetch(request, path, &mut emit)?
        }
        Source::InmetAutomatic => {
            providers::inmet::automatic::validate(request)?;
            providers::inmet::automatic::fetch(request, path, &mut emit)?
        }
        Source::Bndmet => {
            providers::inmet::bndmet::validate(request)?;
            providers::inmet::bndmet::fetch(request, path, &mut emit)?
        }
        Source::Ons => {
            providers::ons::hourly::validate(request)?;
            providers::ons::hourly::fetch(request, path, &mut emit)?
        }
        Source::Imerg => {
            providers::nasa::imerg_early::validate(request)?;
            providers::nasa::imerg_early::fetch(request, path, &mut emit)?
        }
        Source::Ecmwf => {
            providers::ecmwf::ifs::validate(request)?;
            providers::ecmwf::ifs::fetch(request, path, &mut emit)?
        }
        Source::CamelsBr => {
            providers::camels_br::validate(request)?;
            providers::camels_br::fetch(request, path, &mut emit)?
        }
        Source::Noaa => {
            providers::noaa::gfs::validate(request)?;
            providers::noaa::gfs::fetch(request, path, &mut emit)?
        }
    };
    report.warnings.extend(warnings);
    Ok(report)
}

pub fn import_file(collection: &mut Collection, request: &Request, path: &Path) -> Result<Report> {
    request.validate()?;
    let mut report = Report::default();
    let mut emit = |batch| store(request, collection, &mut report, batch);
    let warnings = match request.source {
        Source::Era5t => {
            providers::ecmwf::era5t::validate(request)?;
            providers::ecmwf::era5t::import_file(request, path, &mut emit)?
        }
        Source::Cabra => {
            providers::cabra::validate(request)?;
            providers::cabra::import_file(request, path, &mut emit)?
        }
        Source::PardigNrt => providers::google::pardig_nrt::import_file(request, path, &mut emit)?,
        Source::PardigLr => providers::google::pardig_lr::import_file(request, path, &mut emit)?,
        Source::UnipluBr => providers::uniplu_br::import_file(request, path, &mut emit)?,
        Source::IfsAnalysis => {
            providers::ecmwf::ifs_analysis::validate(request)?;
            providers::ecmwf::ifs_analysis::import_file(request, path, &mut emit)?
        }
        Source::Era5Icechunk => {
            providers::ecmwf::era5_icechunk::validate(request)?;
            providers::ecmwf::era5_icechunk::import_file(request, path, &mut emit)?
        }
        Source::AnaConventional => {
            providers::ana::conventional::validate(request)?;
            providers::ana::conventional::import_file(request, path, &mut emit)?
        }
        Source::AnaTelemetry => {
            providers::ana::telemetry_json::validate(request)?;
            providers::ana::telemetry_json::import_file(request, path, &mut emit)?
        }
        Source::AnaXml => {
            providers::ana::telemetry_xml::validate(request)?;
            providers::ana::telemetry_xml::import_file(request, path, &mut emit)?
        }
        Source::InmetAutomatic => {
            providers::inmet::automatic::validate(request)?;
            providers::inmet::automatic::import_file(request, path, &mut emit)?
        }
        Source::Bndmet => {
            providers::inmet::bndmet::validate(request)?;
            providers::inmet::bndmet::import_file(request, path, &mut emit)?
        }
        Source::Ons => {
            providers::ons::hourly::validate(request)?;
            providers::ons::hourly::import_file(request, path, &mut emit)?
        }
        Source::Imerg => {
            providers::nasa::imerg_early::validate(request)?;
            providers::nasa::imerg_early::import_file(request, path, &mut emit)?
        }
        Source::Ecmwf => {
            providers::ecmwf::ifs::validate(request)?;
            providers::ecmwf::ifs::import_file(request, path, &mut emit)?
        }
        Source::CamelsBr => {
            providers::camels_br::validate(request)?;
            providers::camels_br::import_file(request, path, &mut emit)?
        }
        Source::Noaa => {
            providers::noaa::gfs::validate(request)?;
            providers::noaa::gfs::import_file(request, path, &mut emit)?
        }
    };
    report.warnings.extend(warnings);
    Ok(report)
}
