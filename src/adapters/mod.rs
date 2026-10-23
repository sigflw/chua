use serde::Serialize;

use crate::db::ImportCounts;

pub mod ana_hidroweb_conventional;
pub mod ana_hidroweb_telemetry;
pub mod inmet_automatic_archives;

#[derive(Clone, Debug, Serialize)]
pub struct FetchResult {
    pub end: String,
    pub years: Vec<i32>,
    pub artifacts: Vec<String>,
    pub stations: usize,
    pub variables: Vec<String>,
    pub counts: ImportCounts,
    pub warnings: Vec<String>,
    pub failures: Vec<String>,
}
