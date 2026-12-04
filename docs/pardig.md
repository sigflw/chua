# Google PARDIG precipitation

The CLI and `fetch_with_options` support `--pardig-layout auto|spatial|timeseries`
for historical archives. Auto estimates intersecting decoded chunk volume. The
new reader retrieves each selected data chunk once and uses bounded float32 disk
staging before emitting temporal blocks. Local native Zarr imports use the same
chunk-wise reader. Legacy direct route entry points retain the reader described
below. See [regional acquisition](regional-acquisition.md) for controls and
resource/error behavior.

`pardig-nrt` (also `pardig`) and `pardig-lr` read Google's native Zarr v3
precipitation arrays directly into canonical collections. Both routes require
`--bbox west,south,east,north`, expressed in conventional -180..180 longitude.
The only variable is the native `precipitation` array; omitting `--variables`
selects it. Stations, source timezone, forecast cycle and pressure levels are
rejected.

```sh
cargo run -- fetch --source pardig-nrt --start 2026-09-01 --end 2026-09-01 \
  --bbox=-75,40,-74,41 --collection runs/pardig-example
cargo run -- fetch --source pardig-lr --start 2023-12-31 --end 2023-12-31 \
  --bbox=-75,40,-74,41 --collection runs/pardig-lr-example
cargo run -- import --source pardig-nrt --start 2026-09-01 --end 2026-09-01 \
  --bbox=-75,40,-74,41 --file runs/retained/predictions.zarr \
  --collection runs/pardig-import
```

The import input is an existing, complete local Zarr directory, including its
coordinate arrays and selected chunks. No CSV or Python conversion is used.
Fetch reads the `pardig_1` GCS bucket. Public access is attempted first; a 401 or
403 triggers one retry using Google's Application Default Credentials (ADC).
The GCS client supports `GOOGLE_APPLICATION_CREDENTIALS`, local ADC files and
workload credentials. Do not put credentials into the repository. Errors omit
upstream response bodies and credential details.

## Routes and coverage

| Source | Native GCS prefix | Coverage |
| --- | --- | --- |
| `pardig-lr` | `LR/zarr/1999_to_2023/predictions.zarr` | 1999 through 2023 |
| `pardig-nrt` | `NRT/zarr/2016_to_2025/predictions.zarr` | 2016-01-01 07:45 UTC through 2025 |
| `pardig-nrt` | `NRT/zarr/2026_to_present/YYYYMMDDTHHMMSS/predictions.zarr` | 2026 onward, as published |

Dates are inclusive UTC calendar dates. Requests before a variant's first year
are rejected; LR requests after 2023 are rejected. NRT requests spanning the
2025/2026 boundary read the archive and the requested live dates. Live frame
paths are generated only for requested dates at the published 15-minute cadence,
without scanning the entire bucket. A missing live store (404) produces a counted
warning and no replacement sample. A missing historical archive, authentication
failure, server failure, corrupt metadata or unreadable chunk fails the request.
Successfully emitted frames may already be stored if a later read fails.

## Measurement and storage

The two routes have separate `google/pardig-nrt/precipitation/bbox=...` and
`google/pardig-lr/precipitation/bbox=...` dataset IDs, even for overlapping years.
Each selected field is emitted one native timestamp at a time. Archive time is
a dimension; current live time is a scalar coordinate. CF integer epochs and
numpy datetime coordinates are decoded without losing nanosecond precision.

Precipitation remains the published float32 value represented exactly as f64,
in **`m h**-1`**. It is an instantaneous rate at the UTC valid timestamp. The
900-second cadence is metadata, not an integration interval: no interval bounds,
accumulated depths, millimetre conversion, resampling, QC, filling or derived
series are produced. Native missing values remain missing. Published numeric
coordinates and their axis order are retained, including south-to-north latitude
and 0..360 longitude; bbox matching alone interprets conventional longitude.

Spatial selections read bounded source frames/chunks rather than materializing
the entire archive. The shared Zarr reader caps a selected frame at 16M cells.
The published archive chunks cover four global frames and live chunks can cover
a whole global frame, so even a small bbox can require a large source download.
The route does not maintain a persistent download cache or export a retained
Zarr tree during cloud fetch; local import uses a tree retained separately.

Provider reference: [Google PARDIG guide](https://developers.google.com/weathernext/guides/pardig).
