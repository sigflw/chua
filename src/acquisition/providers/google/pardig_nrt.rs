//! Native PARDIG-NRT instantaneous precipitation rates.
use super::pardig::Route;
use crate::acquisition::{Batch, Request};
use anyhow::Result;
use std::path::Path;

pub(super) const ROUTE: Route = Route {
    product: "pardig-nrt",
    archive: "NRT/zarr/2016_to_2025/predictions.zarr",
    first_year: 2016,
    last_archive_year: 2025,
    live_prefix: Some("NRT/zarr/2026_to_present"),
};

pub(crate) fn fetch(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    super::pardig::fetch(ROUTE, request, path, emit)
}
pub(crate) fn import_file(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    super::pardig::import_file(ROUTE, request, path, emit)
}
