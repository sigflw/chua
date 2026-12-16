//! ANA station observations that need identity beyond a time-series sample.
use super::Collection;
use anyhow::{Context, Result, ensure};
use chrono::{NaiveDate, NaiveTime};
use rusqlite::{Connection, DatabaseName, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, fs, path::Path};

const FILE: &str = "ana-inspection.sqlite";
const SCHEMA: &str = include_str!("ana_schema.sql");
pub(crate) type SourceFields = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum InspectionFormat {
    HidrowebCsv,
    MdbCsv,
}

impl InspectionFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HidrowebCsv => "hidroweb-csv",
            Self::MdbCsv => "mdb-csv",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Gauging {
    pub source: InspectionFormat,
    pub id: String,
    pub station: String,
    pub date: NaiveDate,
    pub time: Option<NaiveTime>,
    pub number: Option<String>,
    pub consistency: Option<String>,
    pub stage_cm: Option<f64>,
    pub discharge_m3_s: Option<f64>,
    pub wetted_area_m2: Option<f64>,
    pub width_m: Option<f64>,
    pub mean_velocity_m_s: Option<f64>,
    pub depth_m: Option<f64>,
    pub instrument: Option<String>,
    pub fields: SourceFields,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RatingSegment {
    pub source: InspectionFormat,
    pub id: String,
    pub station: String,
    pub start: NaiveDate,
    pub end: Option<NaiveDate>,
    pub number: String,
    pub consistency: Option<String>,
    pub curve_type: Option<String>,
    pub equation_type: Option<String>,
    pub stage_min_cm: Option<f64>,
    pub stage_max_cm: Option<f64>,
    pub a: Option<f64>,
    pub h0: Option<f64>,
    pub n: Option<f64>,
    pub polynomial: [Option<f64>; 4],
    pub fields: SourceFields,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Survey {
    pub source: InspectionFormat,
    pub id: String,
    pub station: String,
    pub date: NaiveDate,
    pub time: Option<NaiveTime>,
    pub number: Option<String>,
    pub verticals: Option<String>,
    pub fields: SourceFields,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SurveyPoint {
    pub order: usize,
    pub distance_m: Option<f64>,
    pub elevation_cm: Option<f64>,
    pub fields: SourceFields,
}

#[derive(Default)]
pub(crate) struct InspectionBatch {
    pub gaugings: Vec<Gauging>,
    pub segments: Vec<RatingSegment>,
    pub surveys: Vec<Survey>,
    pub points: BTreeMap<String, Vec<SurveyPoint>>,
}

#[derive(Default, Debug, Serialize)]
pub struct InspectionImport {
    pub gaugings: usize,
    pub rating_segments: usize,
    pub surveys: usize,
    pub points: usize,
    pub unmatched_points: usize,
    pub unmatched_survey_ids: Vec<String>,
}

#[derive(Default, Debug, Serialize)]
pub struct Inspection {
    pub gaugings: Vec<Gauging>,
    pub rating_segments: Vec<RatingSegment>,
    pub surveys: Vec<Survey>,
}

impl Collection {
    pub(crate) fn write_ana_inspection(
        &self,
        source: InspectionFormat,
        batch: InspectionBatch,
    ) -> Result<InspectionImport> {
        ensure!(
            !self.db.is_readonly(DatabaseName::Main)?,
            "collection opened read-only"
        );
        let mut db = Connection::open(self.root.join(FILE))?;
        let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match version(&transaction)? {
            0 => transaction.execute_batch(SCHEMA)?,
            1 => {}
            _ => anyhow::bail!("unsupported ANA inspection schema"),
        }

        let mut insert = transaction.prepare_cached(
            "INSERT INTO record (kind, source, station, id, start, end, payload)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(kind,source,station,id) DO UPDATE
             SET start=excluded.start, end=excluded.end, payload=excluded.payload",
        )?;
        let source = source.as_str();
        for row in &batch.gaugings {
            let date = row.date.to_string();
            insert.execute(params![
                "gauging",
                source,
                row.station,
                row.id,
                date,
                date,
                serde_json::to_string(row)?
            ])?;
        }
        for row in &batch.segments {
            insert.execute(params![
                "segment",
                source,
                row.station,
                row.id,
                row.start.to_string(),
                row.end.map(|d| d.to_string()),
                serde_json::to_string(row)?
            ])?;
        }
        for row in &batch.surveys {
            let date = row.date.to_string();
            insert.execute(params![
                "survey",
                source,
                row.station,
                row.id,
                date,
                date,
                serde_json::to_string(row)?
            ])?;
        }
        drop(insert);
        let mut delete =
            transaction.prepare_cached("DELETE FROM point WHERE source=?1 AND survey_id=?2")?;
        let mut insert = transaction.prepare_cached("INSERT INTO point VALUES (?1,?2,?3,?4)")?;
        for (id, points) in &batch.points {
            delete.execute(params![source, id])?;
            for point in points {
                insert.execute(params![
                    source,
                    id,
                    point.order,
                    serde_json::to_string(point)?
                ])?;
            }
        }
        drop(delete);
        drop(insert);

        let mut unmatched = transaction.prepare(
            "SELECT p.survey_id, COUNT(*) FROM point p
             WHERE p.source=?1 AND NOT EXISTS (
                 SELECT 1 FROM record s WHERE s.kind='survey'
                 AND s.source=p.source AND s.id=p.survey_id
             ) GROUP BY p.survey_id ORDER BY p.survey_id",
        )?;
        let mut report = InspectionImport {
            gaugings: batch.gaugings.len(),
            rating_segments: batch.segments.len(),
            surveys: batch.surveys.len(),
            points: batch.points.values().map(Vec::len).sum(),
            ..Default::default()
        };
        for row in
            unmatched.query_map([source], |row| Ok((row.get(0)?, row.get::<_, usize>(1)?)))?
        {
            let (id, count) = row?;
            report.unmatched_points += count;
            report.unmatched_survey_ids.push(id);
        }
        drop(unmatched);
        transaction.commit()?;
        Ok(report)
    }

    /// Read the station codes with stored inspection records.
    pub fn ana_inspection_stations(&self) -> Result<Vec<String>> {
        let Some(db) = open_optional(&self.root)? else {
            return Ok(Vec::new());
        };
        let mut select = db.prepare("SELECT DISTINCT station FROM record ORDER BY station")?;
        Ok(select
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Read gaugings and survey headers inside the inclusive source-date window,
    /// and segments whose source validity overlaps it.
    pub fn ana_inspection(
        &self,
        station: &str,
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
    ) -> Result<Inspection> {
        ensure!(
            start.zip(end).is_none_or(|(a, b)| a <= b),
            "start follows end"
        );
        let Some(db) = open_optional(&self.root)? else {
            return Ok(Inspection::default());
        };
        // One statement observes a consistent snapshot across the three families.
        let mut select = db.prepare(
            "SELECT kind, payload FROM record WHERE station=?1
             AND (?2 IS NULL OR end IS NULL OR end>=?2) AND (?3 IS NULL OR start<=?3)
             ORDER BY start,source,id",
        )?;
        let mut result = Inspection::default();
        let mut rows = select.query(params![
            station,
            start.map(|d| d.to_string()),
            end.map(|d| d.to_string())
        ])?;
        while let Some(row) = rows.next()? {
            let payload: String = row.get(1)?;
            match row.get_ref(0)?.as_str()? {
                "gauging" => result.gaugings.push(decode(&payload)?),
                "segment" => result.rating_segments.push(decode(&payload)?),
                "survey" => result.surveys.push(decode(&payload)?),
                _ => anyhow::bail!("invalid ANA inspection record kind"),
            }
        }
        result.gaugings.sort_by_key(|a| (a.date, a.time));
        Ok(result)
    }

    /// Read the points of a station's survey in the retained source order.
    pub fn ana_survey_points(
        &self,
        station: &str,
        source: InspectionFormat,
        id: &str,
    ) -> Result<Vec<SurveyPoint>> {
        let Some(db) = open_optional(&self.root)? else {
            return Ok(Vec::new());
        };
        let mut select = db.prepare(
            "SELECT p.payload FROM record s JOIN point p ON p.source=s.source AND p.survey_id=s.id
             WHERE s.kind='survey' AND s.source=?1 AND s.station=?2 AND s.id=?3 ORDER BY p.ordinal",
        )?;
        select
            .query_map(params![source.as_str(), station, id], |row| {
                row.get::<_, String>(0)
            })?
            .map(|row| decode(&row?))
            .collect()
    }
}

fn decode<T: DeserializeOwned>(data: &str) -> Result<T> {
    serde_json::from_str(data).context("decode stored ANA inspection record")
}

fn version(db: &Connection) -> Result<i64> {
    Ok(db.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

fn open_optional(root: &Path) -> Result<Option<Connection>> {
    let path = root.join(FILE);
    match fs::metadata(&path) {
        Ok(_) => {
            let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            match version(&db)? {
                // A first import can create the file before it commits the schema.
                0 => Ok(None),
                1 => Ok(Some(db)),
                _ => anyhow::bail!("unsupported ANA inspection schema"),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
