//! Provider-native data acquisition, organized by provider route.
mod common;
mod fetch;
pub mod providers;
mod types;
pub(crate) use common::series::SeriesBuilder;
pub use fetch::{fetch, import_file};
pub use types::{Batch, DateRange, Report, Request, Source};
