use crate::store::{Dataset, DayLabel, Station, TimeBasis, Timezone};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;

pub(super) fn station(db: &Connection, provider: &str, code: &str) -> Result<Option<Station>> {
    Ok(db.query_row("SELECT provider,code,name,municipality,region,uf,latitude,longitude,elevation_m,founded_on FROM station WHERE provider=?1 AND code=?2",params![provider,code],|r|Ok(Station{provider:r.get(0)?,code:r.get(1)?,name:r.get(2)?,municipality:r.get(3)?,region:r.get(4)?,uf:r.get(5)?,latitude:r.get(6)?,longitude:r.get(7)?,elevation_m:r.get(8)?,founded_on:r.get(9)?})).optional()?)
}

pub(super) fn dataset(db: &Connection, id: &str) -> Result<Dataset> {
    let mut dataset=db.query_row("SELECT d.id,d.provider,d.product,d.variable,d.units,d.statistic,d.time_kind,d.utc_offset_seconds,d.timezone_name,d.day_start,d.day_label,s.provider,s.code,s.name,s.municipality,s.region,s.uf,s.latitude,s.longitude,s.elevation_m,s.founded_on FROM dataset d LEFT JOIN station s ON s.provider=d.provider AND s.code=d.station_code WHERE d.id=?1",[id],|r| {
        let station=if r.get::<_,Option<String>>(12)?.is_some(){Some(Station{provider:r.get(11)?,code:r.get(12)?,name:r.get(13)?,municipality:r.get(14)?,region:r.get(15)?,uf:r.get(16)?,latitude:r.get(17)?,longitude:r.get(18)?,elevation_m:r.get(19)?,founded_on:r.get(20)?})}else{None};
        let basis=crate::store::time::from_columns(r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?).map_err(|e|rusqlite::Error::FromSqlConversionFailure(6,rusqlite::types::Type::Text,e.into()))?;
        Ok(Dataset{id:r.get(0)?,provider:r.get(1)?,product:r.get(2)?,variable:r.get(3)?,units:r.get(4)?,statistic:r.get(5)?,time_basis:basis,station,attributes:BTreeMap::new()})
    }).with_context(||format!("unknown dataset {id:?}"))?;
    let mut query =
        db.prepare("SELECT name,value FROM dataset_attribute WHERE dataset=?1 ORDER BY name")?;
    dataset.attributes = query
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(dataset)
}

pub(super) fn write_dataset(db: &Connection, d: &Dataset, directory: &str) -> Result<()> {
    if let Some(s) = &d.station {
        db.execute("INSERT INTO station VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
            ON CONFLICT(provider,code) DO UPDATE SET name=coalesce(excluded.name,station.name),municipality=coalesce(excluded.municipality,station.municipality),region=coalesce(excluded.region,station.region),uf=coalesce(excluded.uf,station.uf),latitude=coalesce(excluded.latitude,station.latitude),longitude=coalesce(excluded.longitude,station.longitude),elevation_m=coalesce(excluded.elevation_m,station.elevation_m),founded_on=coalesce(excluded.founded_on,station.founded_on)",params![s.provider,s.code,s.name,s.municipality,s.region,s.uf,s.latitude,s.longitude,s.elevation_m,s.founded_on])?;
    }
    let (offset, name) = match d.time_basis.timezone() {
        Some(Timezone::FixedOffset(seconds)) => (Some(*seconds), None),
        Some(Timezone::Iana(zone)) => (None, Some(zone.to_string())),
        None => (None, None),
    };
    let day = match &d.time_basis {
        TimeBasis::CalendarDate { observation_day } => observation_day.as_ref(),
        _ => None,
    };
    db.execute(
        "INSERT OR IGNORE INTO dataset VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            d.id,
            d.provider,
            d.product,
            d.station.as_ref().map(|s| &s.code),
            d.variable,
            d.units,
            d.statistic,
            d.time_basis.kind(),
            offset,
            name,
            day.map(|d| d.start.to_string()),
            day.map(|d| match d.label {
                DayLabel::StartDate => "start_date",
                DayLabel::EndDate => "end_date",
            }),
            directory
        ],
    )?;
    let mut insert=db.prepare_cached("INSERT INTO dataset_attribute VALUES(?1,?2,?3) ON CONFLICT(dataset,name) DO UPDATE SET value=excluded.value")?;
    for (key, value) in &d.attributes {
        insert.execute(params![d.id, key, value])?;
    }
    Ok(())
}
