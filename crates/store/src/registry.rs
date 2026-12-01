use crate::{Dataset, Station};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;

pub(super) fn station(db: &Connection, provider: &str, code: &str) -> Result<Option<Station>> {
    Ok(db.query_row("SELECT provider,code,name,municipality,region,uf,latitude,longitude,elevation_m,founded_on FROM station WHERE provider=?1 AND code=?2",params![provider,code],|r|Ok(Station{provider:r.get(0)?,code:r.get(1)?,name:r.get(2)?,municipality:r.get(3)?,region:r.get(4)?,uf:r.get(5)?,latitude:r.get(6)?,longitude:r.get(7)?,elevation_m:r.get(8)?,founded_on:r.get(9)?})).optional()?)
}

pub(super) fn dataset(db: &Connection, id: &str) -> Result<Dataset> {
    let mut dataset=db.query_row("SELECT d.id,d.provider,d.product,d.variable,d.units,d.statistic,d.time_basis,s.provider,s.code,s.name,s.municipality,s.region,s.uf,s.latitude,s.longitude,s.elevation_m,s.founded_on FROM dataset d LEFT JOIN station s ON s.provider=d.provider AND s.code=d.station_code WHERE d.id=?1",[id],|r| {
        let station=if r.get::<_,Option<String>>(8)?.is_some(){Some(Station{provider:r.get(7)?,code:r.get(8)?,name:r.get(9)?,municipality:r.get(10)?,region:r.get(11)?,uf:r.get(12)?,latitude:r.get(13)?,longitude:r.get(14)?,elevation_m:r.get(15)?,founded_on:r.get(16)?})}else{None};
        Ok(Dataset{id:r.get(0)?,provider:r.get(1)?,product:r.get(2)?,variable:r.get(3)?,units:r.get(4)?,statistic:r.get(5)?,time_basis:r.get(6)?,station,attributes:BTreeMap::new()})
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
    db.execute(
        "INSERT OR IGNORE INTO dataset VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            d.id,
            d.provider,
            d.product,
            d.station.as_ref().map(|s| &s.code),
            d.variable,
            d.units,
            d.statistic,
            d.time_basis,
            directory
        ],
    )?;
    let mut insert=db.prepare_cached("INSERT INTO dataset_attribute VALUES(?1,?2,?3) ON CONFLICT(dataset,name) DO UPDATE SET value=excluded.value")?;
    for (key, value) in &d.attributes {
        insert.execute(params![d.id, key, value])?;
    }
    Ok(())
}
