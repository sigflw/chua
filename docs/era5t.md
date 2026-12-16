# ERA5T through CDS

`--source era5t` fetches native GRIB from the CDS
[ERA5 single levels](https://cds.climate.copernicus.eu/datasets/reanalysis-era5-single-levels)
and [ERA5 pressure levels](https://cds.climate.copernicus.eu/datasets/reanalysis-era5-pressure-levels)
reanalysis products. Local native GRIB1 and GRIB2 files can also be imported.
This route is independent of the public ERA5 Icechunk repository and IFS analyses.

CDS combines preliminary ERA5T and final ERA5 in these datasets. Its selection
form does not expose a preliminary-only experiment selector. Chua reads the
native ECMWF MARS experiment label: `0005` becomes product `preliminary`, and
`0001` becomes product `final`, with separate dataset identifiers. Final data is
never labelled ERA5T preliminary. See the official
[ERA5 data documentation](https://confluence.ecmwf.int/pages/viewpage.action?pageId=181128119)
for the native experiment labels. Other experiment versions, archives other than
class `ea` / stream `oper`, and ensemble fields are rejected. This route does
not stitch the products or choose one version over another.

Configure the current CDS personal access token through `CDSAPI_KEY`, or the
`key:` entry in `~/.cdsapirc` (`CDSAPI_RC` selects another configuration file).
`CDSAPI_URL` / `url:` may override the default
`https://cds.climate.copernicus.eu/api`. Environment values take precedence.
Legacy `UID:KEY` credentials are rejected. Tokens are sensitive headers and are
not included in errors; signed download URLs are not logged and do not receive
the CDS token. Accept the datasets' licences manually in CDS before fetching.
See [CDS API setup](https://cds.climate.copernicus.eu/how-to-api).

```sh
chua fetch --source era5t --collection runs/era5t-collection \
  --start 2026-11-20 --end 2026-11-20 --bbox=-45,-24,-44,-23 \
  --variables temperature_air,precipitation --pressure-levels 500,850
```

The collection must already exist (`chua init --collection runs/era5t-collection`).
A bbox is required in west,south,east,north order. Station selection, a source
timezone, and a forecast cycle are rejected. The selected dates are inclusive
UTC validity dates. Omit variables to request every implemented variable below;
omit pressure levels to request the 37 CDS levels (1 through 1000 hPa). Each
request contains one variable, one day, all 24 native hourly times, and the bbox.
Results stream to scratch files, with a 512 MiB limit per result; narrow the bbox
or pressure selection if necessary. Jobs poll every 10 seconds for up to 24
hours, then fail locally without deleting the remote job. Failed/rejected jobs
and HTTP errors stop the operation. API redirects and authenticated links to
other origins are rejected; signed asset downloads can follow redirects.

## Implemented variables

Select canonical variable codes in the left column. Unsupported codes or native parameters fail
explicitly. This is a supported catalog, not a claim to cover every CDS field.

| Surface/single level | CDS variable |
| --- | --- |
| `geopotential` | geopotential |
| `temperature_air` | 2m_temperature |
| `temperature_dew_point` | 2m_dewpoint_temperature |
| `wind_u`, `wind_v` | 10m_u_component_of_wind, 10m_v_component_of_wind |
| `pressure_surface`, `pressure_mean_sea_level` | surface_pressure, mean_sea_level_pressure |
| `precipitation`, `snowfall` | total_precipitation, snowfall |
| `snow_water_equivalent`, `temperature_surface` | snow_depth, skin_temperature |
| `temperature_soil_layer_1`, `soil_moisture_layer_1` | soil_temperature_level_1, volumetric_soil_water_layer_1 |
| `radiation_solar_surface_downward`, `radiation_thermal_surface_downward` | surface_solar_radiation_downwards, surface_thermal_radiation_downwards |
| `radiation_solar_surface_net`, `radiation_thermal_surface_net` | surface_net_solar_radiation, surface_net_thermal_radiation |
| `evaporation`, `runoff` | evaporation, runoff |
| `cloud_cover_total`, `water_vapor_total_column` | total_cloud_cover, total_column_water_vapour |

| Pressure level | CDS variable |
| --- | --- |
| `geopotential`, `temperature_air` | geopotential, temperature |
| `wind_u`, `wind_v` | u_component_of_wind, v_component_of_wind |
| `humidity_specific`, `humidity_relative` | specific_humidity, relative_humidity |
| `velocity_vertical` | vertical_velocity |
| `vorticity`, `divergence` | vorticity, divergence |
| `ozone_mass_mixing_ratio` | ozone_mass_mixing_ratio |
| `cloud_liquid_water_specific`, `cloud_ice_water_specific` | specific_cloud_liquid_water_content, specific_cloud_ice_water_content |
| `cloud_cover_fraction` | fraction_of_cloud_cover |

The route preserves decoded published values, units (including Kelvin), missing
masks, UTC validity labels, native statistics, and accumulation interval starts.
Native parameter codes are part of dataset identity, keeping distinct encodings
with different native units separate (for example GRIB2 total precipitation
`0/1/52` in mass per area and ECMWF `0/1/193` in metres).
Each pressure level has a numeric singleton `pressure` axis in hPa and a distinct
dataset identifier. Intervals retain their reference time and interval start in
dataset identity and attributes. Native analysis/forecast kind is part of every
dataset identity, and forecast records retain their reference time even when
instantaneous; forecasts from different cycles with the same valid time stay
separate. No temporal aggregation, deaccumulation,
quality control, unit conversion, interpolation, or CSV intermediary is applied.
Parameter matching checks native fixed surfaces, layer boundaries, and the
statistical process. Surface radiation and precipitation amounts require native
accumulation statistics; rate fields and top-of-atmosphere radiation are rejected.
Evaporation and runoff also require accumulation; remaining catalog variables
require instantaneous records.
Total cloud cover and total column water vapour require the native surface-to-top
column in GRIB2. Soil layer 1 requires the encoded 0–7 cm boundaries in GRIB1,
or 0–0.07 m in GRIB2; deeper layers and missing boundaries are rejected.

Native units come from the exact accepted ecCodes parameter/statistic concepts,
including when the decoder has a nonempty static rate-unit label. Accumulated
GRIB2 precipitation `0/1/52` and snowfall `0/1/53` use `kg m**-2`; accumulated
surface radiation uses `J m**-2`. ECMWF local precipitation `0/1/193` uses metres.
Standard GRIB2 snow-water equivalent `0/1/60` uses `kg m**-2`, while local `0/1/254`
uses metres of water equivalent. Standard total cloud cover `0/6/1` uses percent;
ECMWF local `0/6/192` uses a fraction. Values remain unchanged. The authoritative
[ecCodes units definitions](https://github.com/ecmwf/eccodes/blob/develop/definitions/grib2/units.def)
and [ECMWF local definitions](https://github.com/ecmwf/eccodes/blob/develop/definitions/grib2/localConcepts/ecmf/units.def)
define these meanings.
Native archive imports are checked; generic unlabeled GRIB files are rejected.

Protocol implementation follows the official
[datastores client processing code](https://github.com/ecmwf/ecmwf-datastores-client/blob/main/ecmwf/datastores/processing.py)
(`POST /retrieve/v1/processes/{dataset}/execution` with `inputs`, `PRIVATE-TOKEN`
authentication, monitor status links, and `asset.value` results). Rust handles
requests and native GRIB reading; Python is not required at runtime.

Tests use a local HTTP server and the repository's public
[ecCodes GRIB samples](../tests/fixtures/ecmwf/README.md), building archive-label,
parameter, bound, statistic, and bitmap variants only in ignored `runs/` directories. Authenticated live CDS access has not been
verified without user credentials.
