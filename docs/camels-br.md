# CAMELS-BR acquisition

`--source camels-br` reads the official [CAMELS-BR 1.2 release](https://zenodo.org/records/15025488) (March 2025). The [author's release readme](https://zenodo.org/records/15025488/files/CAMELS_BR_readme.txt) defines the native columns, missing values, and products; the [dataset paper](https://doi.org/10.5194/essd-12-2075-2020) describes CAMELS-BR.

Fetch downloads native release ZIP archives, reads their TXT members directly, and attaches station names and coordinates from the two gauge-location GeoPackages. Downloads remain under `--downloads` (default `runs/downloads`). Variable selection avoids unrelated measurement archives; station and date selection apply while parsing. Zenodo distributes whole archives, so selecting a single station still downloads the relevant archives. No credentials are required.

```sh
cargo run -- fetch --source camels-br --collection runs/camels-br \
  --stations 10500000 --start 1980-01-01 --end 1980-12-31 \
  --variables precipitation,discharge_simulated
cargo run -- import --source camels-br --collection runs/camels-br \
  --file runs/downloads/05_CAMELS_BR_precipitation.zip \
  --start 1980-01-01 --end 1980-12-31
```

Import accepts a native station TXT, a native ZIP, or a directory containing these and native `.gpkg` files. To attach station metadata during import, place the gauge-location ZIP or extracted GeoPackages in the same input directory as the measurement files. Metadata enriches measurement datasets; metadata-only input does not create measurement datasets. Full catchment attributes and catchment boundaries are outside this route's scope.

The following native columns are decoded at acquisition:

| Measurement group / product | Variables | Source units |
| --- | --- | --- |
| `streamflow-all-catchments` | `streamflow_m3s`, `qual_control_by_ana`, `qual_flag` | m3/s; flags dimensionless |
| `streamflow-selected-catchments` | `streamflow_m3s`, `streamflow_mm`, `qual_control_by_ana`, `qual_flag` | m3/s, mm/day; flags dimensionless |
| `streamflow-simulated` | `simulated_streamflow_m3s` (MGB-SA) | m3/s |
| `precipitation` | `p_brdwgd`, `p_chirps`, `p_cpc`, `p_era5land`, `p_mswep` | mm/day |
| `actual-evapotransp` | `aet_gleam`, `aet_era5land`, `aet_mgb` | mm/day |
| `potential-evapotransp` | `pet_gleam`, `pet_era5land` | mm/day |
| `reference-evapotransp` | `eto_brdwgd` | mm/day |
| `temperature` | `tmax_cpc`, `tmax_era5land`, `tmax_brdwgd`, `tmean_era5land`, `tmin_cpc`, `tmin_era5land`, `tmin_brdwgd` | degC |
| `soil-moisture` | `sm_surface_gleam`, `sm_rootzone_gleam`, `sm_layer1_era5land`, `sm_layer2_era5land`, `sm_layer3_era5land`, `sm_layer4_era5land` | m3/m3 |
| `precipitation-ana-gauges` | `p_ana_gauge`, `qual_control_by_ana`, `qual_flag` | mm/day; flags dimensionless |

Use canonical codes in requests, including `discharge`, `discharge_simulated`,
`runoff_depth`, `quality_control`, `quality_flag`, `precipitation`,
`evapotranspiration_actual`, `evapotranspiration_potential`,
`evapotranspiration_reference`, `temperature_air_max`, `temperature_air_mean`,
`temperature_air_min`, `soil_moisture_surface`, `soil_moisture_root_zone`, and
`soil_moisture_layer_1` through `soil_moisture_layer_4`. The native column remains
in `source_variable`. Dataset IDs append the native source product when several
columns in one group share a canonical code. Rain gauges retain their native
station codes.

All release measurement labels are daily calendar dates. The importer stores `CalendarDate` without assigning a timezone or observation-day boundary. Source `nan` becomes a missing measurement; negative, zero, fractional, and flagged values retain their native numeric values. Quality columns are stored as published and never applied to mask measurements. The route does not recompute published millimeter discharge, combine products, normalize units, round values, resample, or derive rainfall or flow. Batches contain at most 366 dates per series. Tables must have valid, strictly increasing dates and finite numeric measurements or `nan`.

`--pressure-levels`, `--bbox`, `--cycle`, and `--source-timezone` are unsupported. Individual source products and stations cover different date ranges; an absent observation is not synthesized. Native TXT imports without companion metadata retain the station code only. The route supports the published v1.2 schemas, not earlier release layouts.
