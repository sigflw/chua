# Operational IFS analyses

`ifs-analysis` retrieves operational ECMWF IFS **analyses** from the authenticated
MARS Web API and imports native GRIB1/GRIB2 files. It is separate from the
`ecmwf` precipitation forecast route and the `era5t` reanalysis route.

## Retrieval

A bounding box (`west,south,east,north`) is required. Date bounds select UTC
calendar days; acquisition requests the analysis times 00, 06, 12, and 18 UTC.
The MARS selection is `class=od,stream=oper,type=an,expver=1,step=0`.
Surface and pressure fields are requested separately, one day at a time.
The request explicitly asks MARS for regular latitude/longitude output with
`grid=0.1/0.1` and the requested area. This is provider-side interpolation;
the application does not interpolate decoded grids or alter their values.

```sh
chua fetch --source ifs-analysis --collection runs/ifs-collection \
  --start 2025-01-01 --end 2025-01-01 \
  --bbox=-55,-25,-54,-24 --variables temperature_air,pressure_surface,wind_u,wind_v \
  --pressure-levels 850,500
```

Omitting `--pressure-levels` requests `levelist=all`, selecting the archive's
published pressure levels for the selected fields and dates. It does not
manufacture absent levels. Surface fields remain selected independently.
Omitting `--variables` selects the supported catalog below. Forecast cycles,
station selections, and source timezone overrides are not applicable.

Configure `ECMWF_API_KEY` and `ECMWF_API_EMAIL`, optionally `ECMWF_API_URL`
(default `https://api.ecmwf.int/v1`). A JSON `~/.ecmwfapirc` with `key`, `email`,
and `url` is also supported; `ECMWF_API_RC_FILE` selects another configuration
file. Environment values override configuration values. Credentials are sent
as sensitive API headers; they are not written into retained data or logs.
An ECMWF account needs authorization to retrieve the operational MARS archive;
public forecast access alone does not provide that authorization.

## Supported fields

Use the canonical codes below. Field availability depends on the archive and date.

| Level family | Variables | Description |
| --- | --- | --- |
| Surface | `temperature_air`, `temperature_dew_point` | 2 m temperature and dew point |
| Surface | `wind_u`, `wind_v` | 10 m wind components |
| Surface | `pressure_surface`, `pressure_mean_sea_level` | Surface and mean sea level pressure |
| Surface | `water_vapor_total_column`, `temperature_surface` | Total column water vapour and skin temperature |
| Pressure | `temperature_air`, `wind_u`, `wind_v` | Temperature and horizontal wind components |
| Pressure | `humidity_specific`, `humidity_relative` | Specific and relative humidity |
| Pressure | `geopotential`, `velocity_vertical` | Geopotential and pressure vertical velocity |

Total precipitation (`tp` or `precipitation`) is not supplied as an instantaneous
operational analysis by this route. Selecting it fails explicitly. Zero-lead
forecasts are never substituted for analyses.

## Native import and stored representation

```sh
chua import --source ifs-analysis --collection runs/ifs-collection \
  --start 2025-01-01 --end 2025-01-01 \
  --bbox=-55,-25,-54,-24 --variables temperature_air --pressure-levels 850 \
  --file runs/downloads/analyses.grib
```

Imports validate ECMWF MARS labels, including operational class, stream,
analysis type, and experiment version. An accepted field must be instantaneous
and valid at its reference time. Reanalysis files, forecasts (including zero
lead), and unlabeled files are rejected. GRIB1 table 128 and the corresponding
WMO GRIB2 parameters are supported on regular geographic grids. Other packing
or product templates unsupported by the native reader fail explicitly.

Each physical GRIB message is decoded separately and emitted before the next
is decoded, retaining its own coordinates and missing-value mask. The bbox
selects existing grid points. GRIB1 and GRIB2 values retain native units,
including Kelvin temperatures; no temperature conversion, deaccumulation,
aggregation, or CSV intermediary is applied. Pressure fields have a numeric
`pressure` coordinate in hPa. Different variables and levels have separate
datasets. Valid timestamps carry an explicit UTC offset, for example
`2025-01-01T12:00:00+00:00`.

The shared native GRIB decoder also exposes encoded statistical processes and
interval starts for other routes. IFS analysis accepts only instantaneous
messages; it does not infer accumulation or fabricate precipitation.

## Validation and access limits

Tests exercise native ecCodes GRIB1/GRIB2 sample imports, temperature units,
bitmap missing cells, pressure selection, mixed grids, strict archive labels,
and a local mock Web API submit/poll/download exchange. Sample templates are
not evidence of live archive access. Authenticated operational retrieval has
not been exercised without MARS credentials. Network, authorization, missing
archive fields, malformed replies, and incomplete transfers return errors.

## References

- [ECMWF Web API and MARS access](https://www.ecmwf.int/en/computing/software/ecmwf-web-api)
- [Access MARS](https://confluence.ecmwf.int/pages/viewpage.action?pageId=51711328)
- [Official Web API client protocol](https://github.com/ecmwf/ecmwf-api-client/blob/master/ecmwfapi/api.py)
- [MARS operational-analysis request examples](https://events.ecmwf.int/event/363/contributions/4108/attachments/2345/4086/mars%202023_v1.pdf)
- [ecCodes parameter and level definitions](https://github.com/ecmwf/eccodes/blob/develop/definitions/grib2/paramId.def)
