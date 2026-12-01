//! Native PARDIG-LR instantaneous precipitation rates.
use super::pardig::Variant;
use crate::{Batch, Request};
use anyhow::Result;
use std::path::Path;

pub(crate) fn fetch(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    super::pardig::fetch(Variant::Lr, request, path, emit)
}
pub(crate) fn import_file(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    super::pardig::import_file(Variant::Lr, request, path, emit)
}
