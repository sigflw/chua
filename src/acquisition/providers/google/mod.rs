//! Google precipitation products.
mod pardig;
pub mod pardig_lr;
pub mod pardig_nrt;

mod pardig_bulk;
pub(crate) use pardig_bulk::fetch as fetch_bulk;
