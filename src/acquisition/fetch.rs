use crate::acquisition::{Batch, Report, Request, Source, providers};
use crate::store::Collection;
use anyhow::{Context, Result};
use std::path::Path;
/// Apply the source-calendar selection before choosing a publication strategy.
pub(super) fn selected(request: &Request, mut batch: Batch) -> Result<Option<Batch>> {
    if !request.selected(&batch) || batch.block.times.is_empty() {
        return Ok(None);
    }
    let frame = batch.block.frame_size();
    let mut retained = Vec::new();
    for (i, time) in batch.block.times.iter().enumerate() {
        let date = chrono::NaiveDate::parse_from_str(
            time.get(..10).context("short source timestamp")?,
            "%Y-%m-%d",
        )?;
        if request.range.contains(date) {
            retained.push(i);
        }
    }
    if retained.is_empty() {
        return Ok(None);
    }
    if retained.len() != batch.block.times.len() {
        batch.block.times = retained
            .iter()
            .map(|&i| batch.block.times[i].clone())
            .collect();
        batch.block.values = retained
            .into_iter()
            .flat_map(|i| {
                batch.block.values[i * frame..(i + 1) * frame]
                    .iter()
                    .copied()
            })
            .collect();
    }
    Ok(Some(batch))
}

fn store(
    request: &Request,
    collection: &mut Collection,
    report: &mut Report,
    batch: Batch,
) -> Result<()> {
    let Some(batch) = selected(request, batch)? else {
        return Ok(());
    };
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
    report.warnings = fetch_batches(request, path, &mut |b| {
        store(request, collection, &mut report, b)
    })?;
    Ok(report)
}

pub(super) fn fetch_batches(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    match request.source {
        Source::Era5t => {
            providers::ecmwf::era5t::validate(request)?;
            providers::ecmwf::era5t::fetch(request, path, emit)
        }
        Source::Cabra => {
            providers::cabra::validate(request)?;
            providers::cabra::fetch(request, path, emit)
        }
        Source::PardigNrt => providers::google::pardig_nrt::fetch(request, path, emit),
        Source::PardigLr => providers::google::pardig_lr::fetch(request, path, emit),
        Source::UnipluBr => providers::uniplu_br::fetch(request, path, emit),
        Source::IfsAnalysis => {
            providers::ecmwf::ifs_analysis::validate(request)?;
            providers::ecmwf::ifs_analysis::fetch(request, path, emit)
        }
        Source::Era5Icechunk => {
            providers::ecmwf::era5_icechunk::validate(request)?;
            providers::ecmwf::era5_icechunk::fetch(request, path, emit)
        }
        Source::AnaConventional => {
            providers::ana::conventional::validate(request)?;
            providers::ana::conventional::fetch(request, path, emit)
        }
        Source::AnaTelemetry => {
            providers::ana::telemetry_json::validate(request)?;
            providers::ana::telemetry_json::fetch(request, path, emit)
        }
        Source::AnaXml => {
            providers::ana::telemetry_xml::validate(request)?;
            providers::ana::telemetry_xml::fetch(request, path, emit)
        }
        Source::InmetAutomatic => {
            providers::inmet::automatic::validate(request)?;
            providers::inmet::automatic::fetch(request, path, emit)
        }
        Source::Bndmet => {
            providers::inmet::bndmet::validate(request)?;
            providers::inmet::bndmet::fetch(request, path, emit)
        }
        Source::Ons => {
            providers::ons::hourly::validate(request)?;
            providers::ons::hourly::fetch(request, path, emit)
        }
        Source::Imerg => {
            providers::nasa::imerg_early::validate(request)?;
            providers::nasa::imerg_early::fetch(request, path, emit)
        }
        Source::Ecmwf => {
            providers::ecmwf::ifs::validate(request)?;
            providers::ecmwf::ifs::fetch(request, path, emit)
        }
        Source::CamelsBr => {
            providers::camels_br::validate(request)?;
            providers::camels_br::fetch(request, path, emit)
        }
        Source::Noaa => {
            providers::noaa::gfs::validate(request)?;
            providers::noaa::gfs::fetch(request, path, emit)
        }
    }
}

pub fn import_file(collection: &mut Collection, request: &Request, path: &Path) -> Result<Report> {
    request.validate()?;
    let mut report = Report::default();
    report.warnings = import_file_batches(request, path, &mut |b| {
        store(request, collection, &mut report, b)
    })?;
    Ok(report)
}

pub(super) fn import_file_batches(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    match request.source {
        Source::Era5t => {
            providers::ecmwf::era5t::validate(request)?;
            providers::ecmwf::era5t::import_file(request, path, emit)
        }
        Source::Cabra => {
            providers::cabra::validate(request)?;
            providers::cabra::import_file(request, path, emit)
        }
        Source::PardigNrt => providers::google::pardig_nrt::import_file(request, path, emit),
        Source::PardigLr => providers::google::pardig_lr::import_file(request, path, emit),
        Source::UnipluBr => providers::uniplu_br::import_file(request, path, emit),
        Source::IfsAnalysis => {
            providers::ecmwf::ifs_analysis::validate(request)?;
            providers::ecmwf::ifs_analysis::import_file(request, path, emit)
        }
        Source::Era5Icechunk => {
            providers::ecmwf::era5_icechunk::validate(request)?;
            providers::ecmwf::era5_icechunk::import_file(request, path, emit)
        }
        Source::AnaConventional => {
            providers::ana::conventional::validate(request)?;
            providers::ana::conventional::import_file(request, path, emit)
        }
        Source::AnaTelemetry => {
            providers::ana::telemetry_json::validate(request)?;
            providers::ana::telemetry_json::import_file(request, path, emit)
        }
        Source::AnaXml => {
            providers::ana::telemetry_xml::validate(request)?;
            providers::ana::telemetry_xml::import_file(request, path, emit)
        }
        Source::InmetAutomatic => {
            providers::inmet::automatic::validate(request)?;
            providers::inmet::automatic::import_file(request, path, emit)
        }
        Source::Bndmet => {
            providers::inmet::bndmet::validate(request)?;
            providers::inmet::bndmet::import_file(request, path, emit)
        }
        Source::Ons => {
            providers::ons::hourly::validate(request)?;
            providers::ons::hourly::import_file(request, path, emit)
        }
        Source::Imerg => {
            providers::nasa::imerg_early::validate(request)?;
            providers::nasa::imerg_early::import_file(request, path, emit)
        }
        Source::Ecmwf => {
            providers::ecmwf::ifs::validate(request)?;
            providers::ecmwf::ifs::import_file(request, path, emit)
        }
        Source::CamelsBr => {
            providers::camels_br::validate(request)?;
            providers::camels_br::import_file(request, path, emit)
        }
        Source::Noaa => {
            providers::noaa::gfs::validate(request)?;
            providers::noaa::gfs::import_file(request, path, emit)
        }
    }
}
