# INMET automatic annual archives

The implemented INMET route downloads public annual ZIP archives from 2000
onward and parses automatic-station CSV files. It uses public HTTP only.

```sh
cargo run -- fetch --provider inmet --station-type automatic \
  --stations A001 --mode historical \
  --start 2025-01-01 --end 2025-01-02 \
  --variables rain_hourly --db observations.sqlite

cargo run -- status --db observations.sqlite
```

Use comma-separated station codes or `all`; text station codes preserve leading
zeroes. `--variables all` selects the 17 mapped variables below. Unmapped
nonempty source columns and unknown variables fail explicitly.

| Variable | Unit | Measurement |
| --- | --- | --- |
| `rain_hourly` | mm | Hourly precipitation total |
| `station_pressure_hourly` | hPa | Station pressure reading |
| `station_pressure_max_previous_hour` | hPa | Previous-hour maximum pressure |
| `station_pressure_min_previous_hour` | hPa | Previous-hour minimum pressure |
| `global_radiation_hourly` | kJ/m2 | Hourly global radiation total |
| `air_temperature_hourly` | °C | Dry-bulb temperature reading |
| `dew_point_temperature_hourly` | °C | Dew-point temperature reading |
| `air_temperature_max_previous_hour` | °C | Previous-hour maximum air temperature |
| `air_temperature_min_previous_hour` | °C | Previous-hour minimum air temperature |
| `dew_point_max_previous_hour` | °C | Previous-hour maximum dew point |
| `dew_point_min_previous_hour` | °C | Previous-hour minimum dew point |
| `relative_humidity_max_previous_hour` | % | Previous-hour maximum relative humidity |
| `relative_humidity_min_previous_hour` | % | Previous-hour minimum relative humidity |
| `relative_humidity_hourly` | % | Relative-humidity reading |
| `wind_direction_hourly` | degree | Wind-direction reading |
| `wind_gust_max_hourly` | m/s | Maximum wind gust in the hour |
| `wind_speed_hourly` | m/s | Wind-speed reading |

Both `historical` and `incremental` modes use the annual source. Start accepts
`YYYY-MM-DD` or `latest`; end accepts `YYYY-MM-DD` or `now`. End dates are
inclusive, and `now` is resolved in the database timezone. `latest` requires
successful coverage for every selected station-variable pair and resumes at
the latest covered end. A fully covered request is a successful no-op. Use
`--refresh` to retrieve an already-covered interval. Incremental ranges longer
than 60 elapsed days warn and continue.

The annual ZIP is indivisible, so when an explicit station selection has an
uncovered gap the archive is downloaded once for that source year. Rows are
filtered to the requested gap. Source UTC years are expanded as needed around
the database-timezone date boundaries. Coverage records the successfully
checked request scope, not the first or last row found. A valid station CSV
with no observations in the gap can still cover that scope; a missing station
CSV, malformed archive, or failed transfer cannot. Source-data lag warnings
report when returned timestamps end before the inclusive requested end; they do
not change the coverage boundary.

CSV source timestamps identify UTC hours. They are converted to the fixed
database offset and stored with nanosecond precision. Zero remains zero; blank
and `-9999` values become `NULL`. INMET values use `provider_raw`; source flags
do not imply provider curation. Refreshes update returned provider values but
do not delete omitted rows or change local curation. The parser supports the
verified legacy `YYYY-MM-DD` / `HH:MM` and modern `YYYY/MM/DD` / `HHMM UTC`
forms. Station-variable registration rejects a changed interval or statistic.

Transfers are serial, with at least one second between request starts, a
20-second connection timeout, a 10-minute request timeout, and up to three
retries after the initial attempt. Downloaded partial archives use HTTP
`Range`/`If-Range` only with a strong ETag or Last-Modified validator. Validators
are kept in a sidecar beside the partial file under ignored
`runs/<database>.downloads/`; successful imports delete both. ZIP entries are
streamed without extraction. The parser limits each decompressed entry to 1 GiB,
total decompression per archive to 8 GiB, and CSV records to 64 KiB. A sibling
run lock serializes writes to the same database.

For `--stations all --start latest`, the current-year archive is scanned for
active station codes and combined with stations already in the database. A
retired station absent from both sources cannot be discovered by this workflow.
All-station and nationwide archive coverage have not been established. The
implementation does not include INMET conventional BDMEP data or other INMET
APIs. ANA support is documented in [ANA status](ana-status.md).
