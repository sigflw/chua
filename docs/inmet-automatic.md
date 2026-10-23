# INMET automatic annual archives

The CLI retrieves INMET automatic-station annual ZIP archives from 2000 onward,
parses their station CSVs, and imports observations into SQLite. It uses public
HTTP only. It does not request credentials or switch to another provider when
an archive cannot be fetched.

```sh
cargo run -- fetch \
  --provider inmet --station-type automatic \
  --stations A001 --mode historical \
  --start 2000-01-01 --end 2000-12-31 \
  --variables all --db observations.sqlite

cargo run -- status --db observations.sqlite
```

Use comma-separated station codes or `all`. Station codes retain leading zeroes.
`--variables all` selects all 17 mapped observation fields; a comma-separated
list may select canonical codes from the table below. Unknown station types,
providers, variables, and unmapped nonempty source columns fail explicitly.

| Canonical variable | Unit | Source meaning |
| --- | --- | --- |
| `precipitation_total_hourly` | mm | Hourly precipitation total |
| `station_pressure_hourly` | hPa | Station pressure reading |
| `station_pressure_max_previous_hour` | hPa | Maximum pressure in previous hour |
| `station_pressure_min_previous_hour` | hPa | Minimum pressure in previous hour |
| `global_radiation_hourly` | kJ/m2 | Hourly global radiation total |
| `air_temperature_hourly` | °C | Dry-bulb temperature reading |
| `dew_point_temperature_hourly` | °C | Dew-point temperature reading |
| `air_temperature_max_previous_hour` | °C | Maximum air temperature in previous hour |
| `air_temperature_min_previous_hour` | °C | Minimum air temperature in previous hour |
| `dew_point_max_previous_hour` | °C | Maximum dew point in previous hour |
| `dew_point_min_previous_hour` | °C | Minimum dew point in previous hour |
| `relative_humidity_max_previous_hour` | % | Maximum relative humidity in previous hour |
| `relative_humidity_min_previous_hour` | % | Minimum relative humidity in previous hour |
| `relative_humidity_hourly` | % | Relative-humidity reading |
| `wind_direction_hourly` | degree | Wind-direction reading |
| `wind_gust_max_hourly` | m/s | Maximum hourly wind gust |
| `wind_speed_hourly` | m/s | Wind-speed reading |

Both `historical` and `incremental` modes use the annual archive source. Start
accepts `YYYY-MM-DD` or `latest`; end accepts `YYYY-MM-DD` or `now`. `now` is
resolved once to the current UTC date. `latest` uses the successful per-station,
per-variable checkpoint and refreshes that boundary date inclusively. It fails
when any selected series has no successful checkpoint, so an initial retrieval
must use an explicit date. Incremental intervals longer than 60 elapsed days
warn and continue; exactly 60 days does not warn. Historical intervals do not
produce that warning.

INMET annual archives are mutable, especially the current year. Manifest
publication coverage records the actual source timestamps and row count per
series, separately from the requested interval. When the requested end is later
than the latest timestamp found for a selected series, the command warns that
publication may lag and reports the verified boundary. If no observations occur
in the requested interval for a selected series, it reports that separately.
A successful import advances a series checkpoint only through its latest
timestamp found within the requested range; it does not claim coverage through a
future requested date. The source CSV rows are hourly UTC, but checkpoint dates
and the public CLI's date bounds are calendar dates.

Station metadata is taken from each station CSV. The parser supports the
verified legacy `YYYY-MM-DD` / `HH:MM` export and the verified modern
`YYYY/MM/DD` / `HHMM UTC` format. It preserves valid zero readings. Blank and
`-9999` values become SQL `NULL`, with the original source field retained on the
observation. Each observation retains the source timestamp, source unit, latest
import request, and import time. Re-imports update revised values at the same
station/product/variable/time identity. Pressure series use canonical `hPa` in
the variable catalog while retaining the source header unit (`mB` or `hPa`) on
each imported value.

Requests, HTTP attempts, response validators, hashes, actual coverage, counts,
and errors are retained in SQLite. A local sibling lock file serializes
writable CLI runs for the same canonical database path. On the next run, any
request left resolving or running, its incomplete HTTP attempts, and its
downloading/importing manifests are marked interrupted or failed. Downloads use
a sibling `<database>.downloads/` directory and a `.zip.part` file. ZIP entries
are streamed without extraction; parser staging uses temporary SQLite storage in
batches. Completed archive files are deleted after import. Interrupted downloads
can resume with `Range` and `If-Range` when a strong ETag or Last-Modified value
is available. Weak ETags are not used as range validators. A full HTTP 200
response to a range request restarts the file; a 206 response must match its
range and validator. HTTP 416 only accepts a complete ZIP when its size and
validator match. A complete downloaded archive can be re-imported after a
process interruption. Transfers are deliberately serial, with at least one
second between request starts, a 20-second connect timeout, a 10-minute request
timeout, and at most three retries after the first attempt. The parser caps each
actual decompressed ZIP entry at 1 GiB, total decompression per archive at 8 GiB,
and each CSV record at 64 KiB before the CSV parser allocates it. These bounds
avoid unbounded decompression, records, and transfer concurrency without
claiming parallel download throughput or an agency rate quota.

For `--stations all --start latest`, the current-year archive is scanned for
active station codes and those are combined with stations already known in the
local database. An archive with no supported station CSV files fails and is
recorded as failed. The source offers no independent catalog in this workflow,
so a retired station absent from both the current archive and local database
cannot be discovered through this command. All-station retrieval also requires
a successful checkpoint for every selected series when `latest` is used.

The workflow has been smoke-tested against the public 2000 archive for station
A001 and parser-tested against a small fixture extracted from the 2025 A001
export. It has not been run across the nationwide archive set or all historical
format variants. ANA HidroWeb conventional CSV imports support seven verified
observation products: rainfall, climate, level, discharge, discharge summaries,
sediments, and water quality. Rating curves and cross-sections remain outside
observation-series import. Conventional INMET/BDMEP imports are not implemented.
ANA telemetry retrieval and import are implemented, with unknown cadence kept
as `as_published`, padded UTC-date windows, and older-revision refresh limits
summarized in [ANA source status](ana-status.md).
