//! Provider-native data acquisition, organized by provider route.
mod bulk;
mod common;
mod fetch;
mod native;
mod options;
pub mod providers;
mod types;
pub use bulk::{discover_stations, fetch_with_options, import_with_options};
pub(crate) use common::series::SeriesBuilder;
pub use fetch::{fetch, import_file};
pub use native::{
    InvalidMeasurement, NativeClient, NativeOptions, NativeSource, ProviderEndpoints,
    SourceArtifact, SourceInterval, SourceKind, SourceReceipt, StreamError, StreamFailure,
    StreamReport, import_native, import_native_with_options,
};
pub use options::{
    AcquisitionIssue, AcquisitionOptions, AcquisitionOutcome, CatalogEntry, ErrorPolicy,
    PardigLayout, StationFilter, state_code,
};
pub use types::{Batch, DateRange, Report, Request, Source};
