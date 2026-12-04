//! Google precipitation products.
mod pardig;
pub mod pardig_lr;
pub mod pardig_nrt;

pub(crate) use pardig::fetch_bulk;
