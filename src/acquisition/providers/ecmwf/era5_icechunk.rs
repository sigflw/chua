//! Historical ERA5 fields from Earthmover's public Icechunk repository.
use crate::acquisition::{
    Batch, Request,
    common::{grib, zarr},
};
use crate::store::{Dataset, TimeBasis};
use anyhow::{Context, Result, ensure};
use icechunk::{
    Repository,
    repository::VersionInfo,
    storage::{S3Credentials, S3Options},
};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use zarrs::{array::Array, node::Node};
use zarrs_icechunk::AsyncIcechunkStore;

pub(crate) fn validate(request: &Request) -> Result<()> {
    request.reject_source_timezone()?;
    grib::validate_bbox(request.bbox.context("ERA5 Icechunk requires bbox")?)?;
    ensure!(
        request.cycle.is_none(),
        "ERA5 is historical reanalysis; do not supply a forecast cycle"
    );
    ensure!(
        request.stations.is_empty(),
        "ERA5 uses a geographic bbox, not stations"
    );
    request.variables(
        &super::VARIABLES
            .iter()
            .map(|(_, code)| *code)
            .collect::<Vec<_>>(),
    )
}

pub(crate) fn fetch(
    request: &Request,
    _path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(request)?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let mut options = S3Options::default();
        options.region = Some("us-east-1".into());
        options.anonymous = true;
        let storage = icechunk::new_s3_object_store_storage(
            options,
            "earthmover-icechunk-era5".into(),
            Some("icechunkV2".into()),
            Some(S3Credentials::Anonymous),
            vec![],
            vec![],
        )
        .await?;
        read_repository(request, Repository::open(storage).execute().await?, emit).await
    })?;
    Ok(vec![])
}

/// Import an existing local Icechunk repository at its readonly main branch.
pub(crate) fn import_file(
    request: &Request,
    path: &Path,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<Vec<String>> {
    validate(request)?;
    tokio::runtime::Runtime::new()?.block_on(async {
        let storage = icechunk::new_local_filesystem_storage(path).await?;
        read_repository(request, Repository::open(storage).execute().await?, emit).await
    })?;
    Ok(vec![])
}

async fn read_repository(
    request: &Request,
    repo: Repository,
    emit: &mut dyn FnMut(Batch) -> Result<()>,
) -> Result<()> {
    let session = repo
        .readonly_session(&VersionInfo::BranchTipRef("main".into()))
        .await?;
    let store = Arc::new(AsyncIcechunkStore::new(session));
    let mut fields = Vec::new();
    // Inspect only the spatial layouts. The temporal layouts contain the same fields.
    for group in ["/single/spatial", "/pressure/spatial"] {
        let hierarchy = Node::async_open(store.clone(), group)
            .await
            .with_context(|| format!("open ERA5 group {group}"))?;
        for child in hierarchy.children() {
            let native = child.name().as_str().to_owned();
            let Some(variable) = super::variable(&native) else {
                continue;
            };
            if !request.variables.is_empty()
                && !request.variables.iter().any(|code| code == variable)
            {
                continue;
            }
            let array = Array::async_open(store.clone(), &format!("{group}/{native}")).await?;
            let dimensions = zarr::dimensions(&array)?;
            if dimensions.iter().any(|d| d == "valid_time")
                && dimensions.iter().any(|d| d == "latitude")
                && dimensions.iter().any(|d| d == "longitude")
            {
                ensure!(
                    !fields
                        .iter()
                        .any(|(existing_group, _, code)| *existing_group == group
                            && *code == variable),
                    "multiple ERA5 arrays in {group} map to {variable}"
                );
                fields.push((group, native, variable));
            }
        }
    }
    for variable in &request.variables {
        ensure!(
            fields.iter().any(|(_, _, code)| *code == variable),
            "ERA5 variable {variable:?} is unavailable in spatial groups"
        );
    }
    ensure!(
        !fields.is_empty(),
        "ERA5 repository has no selected spatial time-varying fields"
    );
    let bbox = request.bbox.context("ERA5 Icechunk requires bbox")?;
    let levels = if request.pressure_levels.is_empty() {
        "all".into()
    } else {
        let mut levels = request.pressure_levels.clone();
        levels.sort_unstable();
        levels
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(",")
    };
    for (group, native, variable) in fields {
        let product = group.trim_start_matches('/').replace('/', "-");
        let id = format!(
            "era5-icechunk/{product}/{variable}/bbox={}/levels={}",
            grib::bbox_key(bbox),
            if group.starts_with("/pressure/") {
                levels.as_str()
            } else {
                "surface"
            }
        );
        let dataset = Dataset {
            id,
            provider: "era5-icechunk".into(),
            product,
            station: None,
            variable: variable.into(),
            units: String::new(),
            statistic: "published".into(),
            time_basis: TimeBasis::OffsetTimestamps,
            attributes: BTreeMap::from([("cadence_seconds".into(), "3600".into())]),
        };
        zarr::read_variable(
            store.clone(),
            group,
            &native,
            request,
            dataset,
            zarr::TimePolicy::Utc,
            emit,
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::{DateRange, Source};
    use chrono::NaiveDate;
    use zarrs::{
        array::{ArrayBuilder, data_type},
        group::GroupBuilder,
    };
    async fn array(
        store: Arc<AsyncIcechunkStore>,
        path: &str,
        shape: Vec<u64>,
        dims: &[&str],
        data: &[f64],
        units: &str,
    ) -> Result<()> {
        let chunks = shape.clone();
        let mut a = ArrayBuilder::new(shape, chunks, data_type::float64(), f64::NAN)
            .dimension_names(Some(dims.iter().copied()))
            .build(store, path)?;
        a.attributes_mut().insert("units".into(), units.into());
        a.async_store_metadata().await?;
        a.async_store_array_subset(&a.subset_all(), data).await?;
        Ok(())
    }
    fn request() -> Request {
        let date = NaiveDate::from_ymd_opt(1940, 1, 1).unwrap();
        let mut request = Request::new(Source::Ecmwf, DateRange::new(date, date).unwrap());
        request.bbox = Some([-11., -1., 1., 1.]);
        request.variables = vec!["temperature_air".into()];
        request.pressure_levels = vec![500];
        request
    }
    #[test]
    fn imports_both_spatial_groups_from_local_icechunk() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("runs");
        std::fs::create_dir_all(&root)?;
        let dir = tempfile::tempdir_in(root)?;
        tokio::runtime::Runtime::new()?.block_on(async {
            let repo =
                Repository::create(icechunk::new_local_filesystem_storage(dir.path()).await?)
                    .execute()
                    .await?;
            let store = Arc::new(AsyncIcechunkStore::new(
                repo.writable_session("main").await?,
            ));
            for group in [
                "/",
                "/single",
                "/single/spatial",
                "/pressure",
                "/pressure/spatial",
            ] {
                GroupBuilder::new()
                    .build(store.clone(), group)?
                    .async_store_metadata()
                    .await?;
            }
            for group in ["/single/spatial", "/pressure/spatial"] {
                array(
                    store.clone(),
                    &format!("{group}/valid_time"),
                    vec![2],
                    &["valid_time"],
                    &[0., 24.],
                    "hours since 1940-01-01 00:00:00",
                )
                .await?;
                array(
                    store.clone(),
                    &format!("{group}/latitude"),
                    vec![3],
                    &["latitude"],
                    &[90., 0., -90.],
                    "degrees_north",
                )
                .await?;
                array(
                    store.clone(),
                    &format!("{group}/longitude"),
                    vec![3],
                    &["longitude"],
                    &[0., 180., 350.],
                    "degrees_east",
                )
                .await?;
            }
            array(
                store.clone(),
                "/single/spatial/t2m",
                vec![2, 3, 3],
                &["valid_time", "latitude", "longitude"],
                &(0..18).map(f64::from).collect::<Vec<_>>(),
                "K",
            )
            .await?;
            array(
                store.clone(),
                "/pressure/spatial/pressure_level",
                vec![2],
                &["pressure_level"],
                &[1000., 500.],
                "hPa",
            )
            .await?;
            array(
                store.clone(),
                "/pressure/spatial/t",
                vec![2, 2, 3, 3],
                &["valid_time", "pressure_level", "latitude", "longitude"],
                &(0..36).map(f64::from).collect::<Vec<_>>(),
                "K",
            )
            .await?;
            store
                .session()
                .write()
                .await
                .commit("tiny source fixture")
                .execute()
                .await?;
            Ok::<_, anyhow::Error>(())
        })?;
        let mut batches = vec![];
        import_file(&request(), dir.path(), &mut |b| {
            batches.push(b);
            Ok(())
        })?;
        assert_eq!(batches.len(), 2);
        let single = batches
            .iter()
            .find(|b| b.dataset.product == "single-spatial")
            .unwrap();
        let pressure = batches
            .iter()
            .find(|b| b.dataset.product == "pressure-spatial")
            .unwrap();
        assert_eq!(single.dataset.provider, "era5-icechunk");
        assert_eq!(single.dataset.variable, "temperature_air");
        assert_eq!(single.dataset.attributes["source_variable"], "t2m");
        assert_eq!(single.dataset.product, "single-spatial");
        assert_eq!(single.block.times, ["1940-01-01T00:00:00Z"]);
        assert_eq!(single.block.values, [Some(3.), Some(5.)]);
        assert_eq!(single.block.axes[1].values, [0., 350.]);
        assert_eq!(pressure.dataset.product, "pressure-spatial");
        assert_eq!(pressure.dataset.variable, "temperature_air");
        assert_eq!(pressure.dataset.attributes["source_variable"], "t");
        assert_eq!(pressure.block.axes[0].values, [500.]);
        assert_eq!(pressure.block.axes[0].units, "hPa");
        assert_eq!(pressure.block.values, [Some(12.), Some(14.)]);
        let mut all = request();
        all.pressure_levels.clear();
        all.variables = vec!["temperature_air".into()];
        let mut all_batches = vec![];
        import_file(&all, dir.path(), &mut |b| {
            all_batches.push(b);
            Ok(())
        })?;
        let pressure_all = all_batches
            .iter()
            .find(|b| b.dataset.product == "pressure-spatial")
            .unwrap();
        assert_eq!(pressure_all.block.axes[0].values, [1000., 500.]);
        assert_ne!(pressure_all.dataset.id, pressure.dataset.id);
        all.variables = vec!["t2m".into()];
        assert!(validate(&all).is_err());
        Ok(())
    }
    #[test]
    #[ignore = "reads the public Earthmover S3 Icechunk repository"]
    fn live_first_surface_and_pressure_frames() -> Result<()> {
        // Stop after one frame per field to keep the live check small.
        for variable in ["t2m", "t"] {
            let mut request = request();
            request.variables = vec![super::super::variable(variable).unwrap().into()];
            request.bbox = Some([-0.1, 89.9, 0.1, 90.]);
            let mut first = None;
            let result = fetch(&request, Path::new("."), &mut |b| {
                first = Some(b);
                anyhow::bail!("live-first-frame-complete")
            });
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("live-first-frame-complete")
            );
            let batch = first.context("live field emitted no frame")?;
            assert_eq!(batch.block.times, ["1940-01-01T00:00:00Z"]);
            assert_eq!(batch.block.values.len(), 1);
            assert!(batch.block.values[0].is_some());
            println!(
                "{variable}: {:?}, axes={:?}, units={}",
                batch.block.values, batch.block.axes, batch.dataset.units
            );
        }
        Ok(())
    }
}
