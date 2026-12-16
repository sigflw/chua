//! Retained conventional ANA inspection CSVs (HidroWeb and MDB exports).
use super::conventional::decode_csv;
use crate::store::{
    Collection,
    ana::{
        Gauging, InspectionBatch, InspectionFormat, InspectionImport, RatingSegment, SourceFields,
        Survey, SurveyPoint,
    },
};
use anyhow::{Context, Result, ensure};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

#[derive(Default)]
pub struct InspectionFiles<'a> {
    pub gaugings: Option<&'a Path>,
    pub curves: Option<&'a Path>,
    pub surveys: Option<&'a Path>,
    pub points: Option<&'a Path>,
}

/// Import the selected tables atomically. Points may be supplied before their
/// survey headers. For each represented survey, import the complete point list.
pub fn import(
    collection: &Collection,
    source: InspectionFormat,
    files: InspectionFiles<'_>,
) -> Result<InspectionImport> {
    ensure!(
        [files.gaugings, files.curves, files.surveys, files.points]
            .iter()
            .any(Option::is_some),
        "supply at least one ANA inspection file"
    );
    let mut batch = InspectionBatch::default();
    if let Some(path) = files.gaugings {
        read(
            path,
            source,
            &["EstacaoCodigo", "Data", "Cota", "Vazao"],
            |row| {
                batch.gaugings.push(gauging(source, row)?);
                Ok(())
            },
        )?;
    }
    if let Some(path) = files.curves {
        read(
            path,
            source,
            &["EstacaoCodigo", "PeriodoValidadeInicio", "NumeroCurva"],
            |row| {
                batch.segments.push(segment(source, row)?);
                Ok(())
            },
        )?;
    }
    if let Some(path) = files.surveys {
        let required: &[&str] = match source {
            InspectionFormat::HidrowebCsv => &["EstacaoCodigo", "Data", "NumLevantamento"],
            InspectionFormat::MdbCsv => &["EstacaoCodigo", "Data", "RegistroID"],
        };
        read(path, source, required, |mut row| {
            // Keep the original packed field, but derive an identity from the header.
            let vertical = row
                .fields
                .extract_if(.., |name, _| name.eq_ignore_ascii_case("Vertical"))
                .next();
            let id = if source == InspectionFormat::MdbCsv {
                row.record_id().context("missing survey RegistroID")?
            } else {
                let key = row
                    .value("NumLevantamento")
                    .zip(row.value("NivelConsistencia"));
                row.id(key.map(|(number, consistency)| {
                    (row.value("EstacaoCodigo"), number, consistency)
                }))?
            };
            if let Some((name, value)) = vertical {
                let points = if value.trim().is_empty() {
                    Vec::new()
                } else {
                    let points = parse_vertical(value.trim())?;
                    if let Some(count) = row.text("NumVerticais") {
                        ensure!(
                            count.parse::<usize>()? == points.len(),
                            "Vertical count differs from NumVerticais"
                        );
                    }
                    points
                };
                batch.points.insert(id.clone(), points);
                row.fields.insert(name, value);
            }
            batch.surveys.push(survey(source, id, row)?);
            Ok(())
        })?;
    }
    if let Some(path) = files.points {
        ensure!(
            source == InspectionFormat::MdbCsv,
            "separate point CSV requires mdb-csv"
        );
        read(path, source, &["RegistroID", "Distancia", "Cota"], |row| {
            let id = row.record_id().context("missing point survey RegistroID")?;
            let points = batch.points.entry(id).or_default();
            points.push(SurveyPoint {
                order: points.len() + 1,
                distance_m: row.number("Distancia")?,
                elevation_cm: row.number("Cota")?,
                fields: row.fields,
            });
            Ok(())
        })?;
    }
    check_identities(
        batch
            .gaugings
            .iter()
            .map(|row| (&row.station, &row.id, &row.fields)),
    )?;
    check_identities(
        batch
            .segments
            .iter()
            .map(|row| (&row.station, &row.id, &row.fields)),
    )?;
    check_identities(
        batch
            .surveys
            .iter()
            .map(|row| (&row.station, &row.id, &row.fields)),
    )?;
    collection.write_ana_inspection(source, batch)
}

fn check_identities<'a>(
    rows: impl IntoIterator<Item = (&'a String, &'a String, &'a SourceFields)>,
) -> Result<()> {
    let mut seen = BTreeMap::new();
    for (station, id, fields) in rows {
        if let Some(previous) = seen.insert((station, id), fields) {
            ensure!(
                previous == fields,
                "conflicting ANA rows for station {station} and record {id}"
            );
        }
    }
    Ok(())
}

fn gauging(source: InspectionFormat, row: Row) -> Result<Gauging> {
    let date = row.date("Data")?;
    let key = row.value("NumMedicao").zip(row.value("NivelConsistencia"));
    Ok(Gauging {
        source,
        id: row.id(key.map(|(number, consistency)| (date, number, consistency)))?,
        station: row.station()?,
        date,
        time: row.time()?,
        number: row.text("NumMedicao"),
        consistency: row.text("NivelConsistencia"),
        stage_cm: row.number("Cota")?,
        discharge_m3_s: row.number("Vazao")?,
        wetted_area_m2: row.number("AreaMolhada")?,
        width_m: row.number("Largura")?,
        mean_velocity_m_s: row.number("VelMedia")?,
        depth_m: row.number("Profundidade")?,
        instrument: row.text("MedidorVazao"),
        fields: row.fields,
    })
}

fn segment(source: InspectionFormat, row: Row) -> Result<RatingSegment> {
    let start = row.date("PeriodoValidadeInicio")?;
    let end = row.optional_date("PeriodoValidadeFim")?;
    ensure!(
        end.is_none_or(|end| end >= start),
        "curve validity end precedes start"
    );
    let number = row.text("NumeroCurva").context("missing NumeroCurva")?;
    let key = row.value("NivelConsistencia").map(|consistency| {
        (
            start,
            &number,
            consistency,
            row.value("DataIns"),
            row.value("DataAlt"),
        )
    });
    Ok(RatingSegment {
        source,
        id: row.id(key)?,
        station: row.station()?,
        start,
        end,
        number,
        consistency: row.text("NivelConsistencia"),
        curve_type: row.text("TipoCurva"),
        equation_type: row.text("TipoEquacao"),
        stage_min_cm: row.number("CotaMinima")?,
        stage_max_cm: row.number("CotaMaxima")?,
        a: row.number("CoefA")?,
        h0: row.number("CoefH0")?,
        n: row.number("CoefN")?,
        polynomial: [
            row.number("CoefA0")?,
            row.number("CoefA1")?,
            row.number("CoefA2")?,
            row.number("CoefA3")?,
        ],
        fields: row.fields,
    })
}

fn survey(source: InspectionFormat, id: String, row: Row) -> Result<Survey> {
    Ok(Survey {
        source,
        id,
        station: row.station()?,
        date: row.date("Data")?,
        time: row.time()?,
        number: row.text("NumLevantamento"),
        verticals: row.text("NumVerticais"),
        fields: row.fields,
    })
}

// This HidroWeb export writes decimal-comma distances followed by an
// integer centimetre elevation, with a final comma separating the two.
fn parse_vertical(value: &str) -> Result<Vec<SurveyPoint>> {
    value
        .strip_suffix('|')
        .unwrap_or(value)
        .split('|')
        .enumerate()
        .map(|(index, entry)| {
            let (distance, elevation) = entry
                .rsplit_once(',')
                .context("invalid packed Vertical pair")?;
            let distance_m = distance
                .trim()
                .replace(',', ".")
                .parse::<f64>()
                .context("invalid packed Vertical distance")?;
            let elevation_cm = elevation
                .trim()
                .parse::<i64>()
                .context("invalid packed Vertical elevation")?;
            ensure!(
                distance_m.is_finite(),
                "non-finite packed Vertical distance"
            );
            Ok(SurveyPoint {
                order: index + 1,
                distance_m: Some(distance_m),
                elevation_cm: Some(elevation_cm as f64),
                fields: [("Vertical".to_owned(), entry.to_owned())].into(),
            })
        })
        .collect()
}

struct Row {
    fields: SourceFields,
}

impl Row {
    fn value(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
    }

    fn text(&self, key: &str) -> Option<String> {
        self.value(key).map(str::to_owned)
    }

    fn number(&self, key: &str) -> Result<Option<f64>> {
        self.value(key)
            .map(|value| {
                let number = value
                    .replace(',', ".")
                    .parse::<f64>()
                    .with_context(|| format!("invalid number in {key}"))?;
                ensure!(number.is_finite(), "non-finite number in {key}");
                Ok(number)
            })
            .transpose()
    }

    fn station(&self) -> Result<String> {
        let code = self
            .text("EstacaoCodigo")
            .context("missing EstacaoCodigo")?;
        ensure!(
            code.bytes().all(|byte| byte.is_ascii_digit()),
            "invalid ANA station code"
        );
        Ok(code)
    }

    fn optional_date(&self, key: &str) -> Result<Option<NaiveDate>> {
        self.value(key)
            .map(|value| {
                NaiveDate::parse_from_str(value, "%Y-%m-%d")
                    .or_else(|_| NaiveDate::parse_from_str(value, "%d/%m/%Y"))
                    .or_else(|_| {
                        NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f")
                            .map(|date_time| date_time.date())
                    })
                    .with_context(|| format!("invalid source date in {key}"))
            })
            .transpose()
    }

    fn date(&self, key: &str) -> Result<NaiveDate> {
        self.optional_date(key)?
            .with_context(|| format!("missing source date in {key}"))
    }

    fn time(&self) -> Result<Option<NaiveTime>> {
        self.value("Hora")
            .map(|value| {
                let clock = value
                    .rsplit_once([' ', 'T'])
                    .map_or(value, |(_, clock)| clock);
                NaiveTime::parse_from_str(clock, "%H:%M:%S%.f")
                    .or_else(|_| NaiveTime::parse_from_str(clock, "%H:%M"))
                    .context("invalid source time in Hora")
            })
            .transpose()
    }

    fn record_id(&self) -> Option<String> {
        let id = self.value("RegistroID")?;
        // MDB tools can export the integer source ID as a decimal with a
        // trailing zero fraction. Keep the original spelling in source fields.
        Some(match id.split_once('.') {
            Some((whole, fraction))
                if !whole.is_empty()
                    && !fraction.is_empty()
                    && whole.bytes().all(|byte| byte.is_ascii_digit())
                    && fraction.bytes().all(|byte| byte == b'0') =>
            {
                whole.to_owned()
            }
            _ => id.to_owned(),
        })
    }

    fn id(&self, key: Option<impl serde::Serialize>) -> Result<String> {
        if let Some(id) = self.record_id() {
            return Ok(id);
        }
        let (kind, bytes) = match key {
            Some(key) => ("key", serde_json::to_vec(&key)?),
            None => ("row", serde_json::to_vec(&self.fields)?),
        };
        let digest = Sha256::digest(bytes);
        Ok(format!("{kind}-{digest:x}"))
    }
}

fn read(
    path: &Path,
    source: InspectionFormat,
    required: &[&str],
    mut parse: impl FnMut(Row) -> Result<()>,
) -> Result<()> {
    let data = std::fs::read(path).with_context(|| format!("open {}", path.display()))?;
    let text = decode_csv(&data)?;
    let delimiter = match source {
        InspectionFormat::HidrowebCsv => b';',
        InspectionFormat::MdbCsv => b',',
    };
    let input = if source == InspectionFormat::MdbCsv {
        text.as_str()
    } else {
        let offset = text
            .split_inclusive('\n')
            .scan(0, |offset, line| {
                let current = *offset;
                *offset += line.len();
                Some((current, line))
            })
            .find(|(_, line)| {
                let columns: Vec<_> = line
                    .split(';')
                    .map(|field| field.trim().trim_matches('"'))
                    .collect();
                required
                    .iter()
                    .all(|want| columns.iter().any(|have| want.eq_ignore_ascii_case(have)))
            })
            .with_context(|| format!("missing ANA inspection header in {}", path.display()))?
            .0;
        &text[offset..]
    };
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .from_reader(input.as_bytes());
    let headers = reader.headers()?.iter().map(str::trim).collect::<Vec<_>>();
    let unique = headers
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect::<std::collections::BTreeSet<_>>();
    ensure!(
        unique.len() == headers.len()
            && !unique.contains("")
            && required
                .iter()
                .all(|name| unique.contains(&name.to_ascii_lowercase())),
        "invalid or missing ANA inspection columns in {} (expected {})",
        path.display(),
        required.join(", ")
    );
    let headers = headers
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>();
    for (index, record) in reader.records().enumerate() {
        let parse_record = || {
            let record = record?;
            let fields = headers
                .iter()
                .cloned()
                .zip(record.iter().map(str::to_owned))
                .collect();
            parse(Row { fields })
        };
        parse_record().with_context(|| format!("{} data record {}", path.display(), index + 1))?;
    }
    Ok(())
}
