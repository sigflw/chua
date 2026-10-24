# INMET automatic annual archives

The implemented INMET route downloads public annual ZIP archives from 2000
onward and parses automatic-station CSV files. It uses public HTTP only.

```sh
cargo run -- fetch --provider inmet --station-type automatic \
  --stations A001 --mode historical \
  --start 2025-01-01 --end 2025-01-02 \
  --variables rain --db observations.sqlite

cargo run -- status --db observations.sqlite
```

Use comma-separated station codes or `all`; text station codes preserve leading
zeroes. `--variables all` selects the 17 mapped variables below. Unmapped
nonempty source columns and unknown variables fail explicitly.

Variable codes identify measurements, independent of cadence. The interval and
statistic are recorded for each station-variable pair; `rain` is hourly total
precipitation here, while ANA may register `rain` as daily or as published.

| Variable | Unit | Measurement |
| --- | --- | --- |
| `rain` | mm | Precipitation |
| `station_pressure` | hPa | Station pressure |
| `station_pressure_max` | hPa | Maximum station pressure |
| `station_pressure_min` | hPa | Minimum station pressure |
| `global_radiation` | kJ/m2 | Global solar radiation |
| `air_temperature` | °C | Dry-bulb air temperature |
| `dew_point_temperature` | °C | Dew-point temperature |
| `air_temperature_max` | °C | Maximum air temperature |
| `air_temperature_min` | °C | Minimum air temperature |
| `dew_point_max` | °C | Maximum dew-point temperature |
| `dew_point_min` | °C | Minimum dew-point temperature |
| `relative_humidity_max` | % | Maximum relative humidity |
| `relative_humidity_min` | % | Minimum relative humidity |
| `relative_humidity` | % | Relative humidity |
| `wind_direction` | degree | Wind direction |
| `wind_gust_max` | m/s | Maximum wind gust |
| `wind_speed` | m/s | Wind speed |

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

The registered intervals distinguish hourly observations from preceding-hour
maximum and minimum values. CSV source timestamps identify UTC hours. They are
converted to the fixed database offset and stored with nanosecond precision.
Zero remains zero; blank and `-9999` values become `NULL`. INMET values use
`provider_raw`; source flags do not imply provider curation. Refreshes update
returned provider values but do not delete omitted rows or change local
curation. The parser supports the verified legacy `YYYY-MM-DD` / `HH:MM` and
modern `YYYY/MM/DD` / `HHMM UTC` forms. Station-variable registration rejects
a changed interval or statistic.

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
