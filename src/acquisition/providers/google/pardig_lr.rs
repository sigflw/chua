//! Native PARDIG-LR instantaneous precipitation rates.
use super::pardig::Route;
use crate::acquisition::{Batch, Request};
use anyhow::Result;
use std::path::Path;

pub(super) const ROUTE: Route = Route {
    product: "pardig-lr",
    archive: "LR/zarr/1999_to_2023/predictions.zarr",
    first_year: 1999,
    last_archive_year: 2023,
    live_prefix: None,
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
