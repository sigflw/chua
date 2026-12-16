use anyhow::Result;
use chua::{
    acquisition::providers::ana::inspection::{InspectionFiles, import},
    store::ana::InspectionFormat,
};
use clap::{Args, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    HidrowebCsv,
    MdbCsv,
}

#[derive(Args)]
#[command(group(clap::ArgGroup::new("tables").required(true).multiple(true)))]
pub(super) struct Options {
    #[command(flatten)]
    location: super::Location,
    /// The exported source layout and delimiter.
    #[arg(long, value_enum)]
    format: Format,
    /// ResumoDescarga CSV of spot measurements.
    #[arg(long, group = "tables")]
    gaugings: Option<PathBuf>,
    /// CurvaDescarga CSV of published rating-curve segments.
    #[arg(long, group = "tables")]
    curves: Option<PathBuf>,
    /// PerfilTransversal CSV of survey headers.
    #[arg(long, group = "tables")]
    surveys: Option<PathBuf>,
    /// PerfilTransversalVert CSV of ordered vertical points.
    #[arg(long, group = "tables")]
    points: Option<PathBuf>,
}

impl Options {
    pub(super) fn run(self) -> Result<()> {
        let collection = super::collection_for_intake(&self.location.collection)?;
        let source = match self.format {
            Format::HidrowebCsv => InspectionFormat::HidrowebCsv,
            Format::MdbCsv => InspectionFormat::MdbCsv,
        };
        let report = import(
            &collection,
            source,
            InspectionFiles {
                gaugings: self.gaugings.as_deref(),
                curves: self.curves.as_deref(),
                surveys: self.surveys.as_deref(),
                points: self.points.as_deref(),
            },
        )?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        Ok(())
    }
}
