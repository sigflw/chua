# CABra

`--source cabra` fetches native daily measurement tables from the published
[CABra version 5 release](https://zenodo.org/records/7612350), linked by the
[concept DOI](https://doi.org/10.5281/zenodo.4070146). The route downloads the
streamflow archive and/or the climate archive according to the selected
variables. The climate archive is approximately 840 MB; station and date filters
reduce emitted data, not the archive download. Archives stream to temporary
files in `--downloads` and are removed after use.

```sh
chua fetch --source cabra --stations 100 --variables discharge,quality_flag \
  --start 1980-10-01 --end 1980-10-31 --collection runs/cabra
chua fetch --source cabra --stations 100 --variables precipitation,temperature_air_min,evapotranspiration_potential_penman_monteith \
  --start 1980-01-01 --end 1980-01-31 --collection runs/cabra
chua import --source cabra --file /path/to/native-release-directory \
  --stations 100 --start 1980-01-01 --end 1980-12-31 --collection runs/cabra
```

Station selection uses **CABra IDs**, such as `100`, rather than ANA IDs. ANA IDs
are retained as dataset attribute `ana_id`. Omit station or variable selection
(or use `all`) to select everything published in the input. Dates are inclusive.

| Product | Native variable names |
| --- | --- |
| `streamflow` | `Streamflow`, `Quality` |
| `climate-ens` | `p_ens`, `tmin_ens`, `tmax_ens`, `rh_ens`, `wnd_ens`, `srad_ens`, `et_ens`, `pet_pm`, `pet_pt`, `pet_hg` |
| `climate-era5` | `p_era5`, `tmin_era5`, `tmax_era5`, `rh_era5`, `wnd_era5`, `srad_era5`, `et_era5`, `pet_pm`, `pet_pt`, `pet_hg` |
| `climate-ref` | `p_ref`, `tmin_ref`, `tmax_ref`, `rh_ref`, `wnd_ref`, `srad_ref`, `et_ref`, `pet_pm`, `pet_pt`, `pet_hg` |

Dataset IDs are `cabra/<product>/<CABra ID>/<canonical variable>`. Use
`discharge`, `quality_flag`, `precipitation`, `temperature_air_min`,
`temperature_air_max`, `humidity_relative`, `wind_speed`, `radiation_solar_surface_downward`,
`evapotranspiration_actual` or one of the PET codes
`evapotranspiration_potential_penman_monteith`,
`evapotranspiration_potential_priestley_taylor`, and
`evapotranspiration_potential_hargreaves`. A selected climate variable
returns separate series for the applicable native climate products. Native
column names and publisher description text are retained, including mistakes in
the source descriptions. The route does not reinterpret their method labels.

Daily year/month/day columns become calendar date labels, without a timezone or
an assumed observation-day boundary. Native units remain `mm`, `°C`, `%`,
`m s¯¹`, `MJ m¯²`, and `(m³s¯¹)` as printed in the tables. The categorical
`Quality` column has a blank native unit cell; it uses dimensionless `1` to meet
the store's nonempty-unit requirement, with `native_units` retaining the empty
source cell. Values are parsed as f64 without rounding, unit conversion,
interpolation, or quality filtering. `NaN` becomes a missing mask; zeroes,
negative values, and source quality flags remain intact. Quality flags are never
used to alter or mask streamflow values.

Native TXT files, ZIP archives, and recursively scanned directories are accepted.
Every daily file supplies outlet longitude and latitude. Its published
`Elevation` value describes catchment mean elevation and is retained separately
as `native_header_elevation`, rather than assigned to station elevation. Fetch
reads only outlet location/administrative fields from
`CABra_general_attributes.txt` and `elev_gauge` from
`CABra_topography_attributes.txt` in the small attributes archive. A directory
import attaches hydrographic region/state and gauge elevation when the relevant
tables (or their archive) are present. No station-only writes are performed. Catchment attributes,
geometries, drainage products, and demand projections are not imported.

Twenty native REF files contain the publisher's outside-Xavier-coverage notice
instead of measurements. They emit no series and produce report warnings; ENS
and ERA5 are still available.

Parsing emits at most 366 selected dates per station/variable batch. Invalid
schemas, malformed rows, nonfinite values other than `NaN`, and duplicate or
unordered dates fail explicitly. Pressure levels, forecast cycles, bounding
boxes, and timezone overrides are unsupported and rejected.
