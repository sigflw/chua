//! Selection and execution controls for regional bulk acquisition.
use crate::store::{Dataset, Station};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorPolicy {
    Stop,
    #[default]
    Continue,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PardigLayout {
    #[default]
    Auto,
    Spatial,
    Timeseries,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StationFilter {
    pub states: Vec<String>,
    pub networks: Vec<String>,
    pub catalog_ids: Vec<String>,
    pub max_cadence_seconds: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AcquisitionOptions {
    pub filter: StationFilter,
    pub on_error: ErrorPolicy,
    pub reuse_downloads: bool,
    pub pardig_layout: PardigLayout,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub station: Station,
    pub catalog_id: Option<String>,
    pub network: Option<String>,
    pub cadence_seconds: Option<u32>,
    pub first: Option<String>,
    pub last: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AcquisitionOutcome {
    Failed,
    Empty,
    Excluded,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AcquisitionIssue {
    pub source: super::Source,
    pub station: Option<String>,
    pub variable: Option<String>,
    pub start: String,
    pub end: String,
    /// failed, empty, or excluded. Exclusions and empty responses are not failures.
    pub outcome: AcquisitionOutcome,
    pub message: String,
}

/// Normalize Brazilian administrative names for selection only; stored metadata
/// remains exactly as supplied by the provider.
pub fn state_code(value: &str) -> Option<&'static str> {
    let name = value.trim().to_uppercase();
    const STATES: [(&str, &str); 27] = [
        ("AC", "ACRE"),
        ("AL", "ALAGOAS"),
        ("AP", "AMAPÁ"),
        ("AM", "AMAZONAS"),
        ("BA", "BAHIA"),
        ("CE", "CEARÁ"),
        ("DF", "DISTRITO FEDERAL"),
        ("ES", "ESPÍRITO SANTO"),
        ("GO", "GOIÁS"),
        ("MA", "MARANHÃO"),
        ("MT", "MATO GROSSO"),
        ("MS", "MATO GROSSO DO SUL"),
        ("MG", "MINAS GERAIS"),
        ("PA", "PARÁ"),
        ("PB", "PARAÍBA"),
        ("PR", "PARANÁ"),
        ("PE", "PERNAMBUCO"),
        ("PI", "PIAUÍ"),
        ("RJ", "RIO DE JANEIRO"),
        ("RN", "RIO GRANDE DO NORTE"),
        ("RS", "RIO GRANDE DO SUL"),
        ("RO", "RONDÔNIA"),
        ("RR", "RORAIMA"),
        ("SC", "SANTA CATARINA"),
        ("SP", "SÃO PAULO"),
        ("SE", "SERGIPE"),
        ("TO", "TOCANTINS"),
    ];
    STATES
        .into_iter()
        .find(|(code, full)| name == *code || name == *full)
        .map(|s| s.0)
}
impl StationFilter {
    pub(crate) fn validate(&self) -> Result<()> {
        for state in &self.states {
            ensure!(
                state_code(state).is_some(),
                "unknown Brazilian state {state:?}"
            );
        }
        ensure!(
            self.max_cadence_seconds != Some(0),
            "maximum cadence must be positive"
        );
        ensure!(
            self.networks.iter().all(|n| !n.trim().is_empty()),
            "network names must not be empty"
        );
        ensure!(
            self.catalog_ids.iter().all(|id| !id.is_empty()
                && id.len() <= 20
                && id.bytes().all(|b| b.is_ascii_digit())),
            "ANA catalog IDs must contain digits"
        );
        Ok(())
    }
    pub(crate) fn matches_station(&self, station: &Station) -> bool {
        self.states.is_empty()
            || station
                .uf
                .as_deref()
                .and_then(state_code)
                .is_some_and(|code| self.states.iter().any(|s| state_code(s) == Some(code)))
    }
    pub(crate) fn matches_catalog(&self, entry: &CatalogEntry) -> bool {
        self.matches_station(&entry.station)
            && (self.networks.is_empty()
                || entry
                    .network
                    .as_ref()
                    .is_some_and(|n| self.networks.contains(n)))
            && (self.catalog_ids.is_empty()
                || entry
                    .catalog_id
                    .as_ref()
                    .is_some_and(|id| self.catalog_ids.contains(id)))
            && self
                .max_cadence_seconds
                .zip(entry.cadence_seconds)
                .is_none_or(|(max, actual)| actual <= max)
    }
    pub(crate) fn matches_dataset(&self, d: &Dataset) -> bool {
        d.station.as_ref().is_none_or(|s| self.matches_station(s))
            && (self.networks.is_empty()
                || d.attributes
                    .get("network")
                    .is_some_and(|n| self.networks.contains(n)))
    }
}

impl std::str::FromStr for ErrorPolicy {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "continue" => Ok(Self::Continue),
            "stop" => Ok(Self::Stop),
            _ => Err("use continue or stop".into()),
        }
    }
}
impl std::str::FromStr for PardigLayout {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "auto" => Ok(Self::Auto),
            "spatial" => Ok(Self::Spatial),
            "timeseries" => Ok(Self::Timeseries),
            _ => Err("use auto, spatial or timeseries".into()),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StationOption {
    State,
    Network,
    CatalogId,
    Cadence,
}
