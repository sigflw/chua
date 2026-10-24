# SQLite application schema

The CLI creates a fresh application database. This is a prototype schema with
no migrations, old-schema detection, or backward compatibility. Use a new
database and re-import after schema changes. The reference database at
`scratch/history.sqlite` is inspected read-only and is never an application
database.

## Core observation tables

The core names follow the reference history database, with extra columns and
identity dimensions needed to preserve the imported sources:

| Table | Responsibility |
| --- | --- |
| `provider` | Provider code/name/type, active status, source URL, and creation time. |
| `station` | Provider-qualified station code and type, name, municipality/state, region, coordinates, altitude, and source metadata. |
| `variable` | Variable code/name, default unit, description, interval/statistic, and provider mapping. |
| `station_observed_variable` | Variables registered for each station when a series is created. |
| `observed_series` | Station/variable/editorial state plus source product, interval, statistic, consistency, and time basis. |
| `observed_value` | Numeric or missing value, original time/value/unit, source quality metadata, and latest import provenance. |

Station and series IDs remain integers. Station codes remain text, preserving
leading zeroes. Stations are unique by provider, station type, and station code.
An unavailable station name falls back to its code; a later unnamed import
preserves an existing name. ANA municipalities and INMET regions are stored
separately. Providers default to type `observation` and active status.
Variable names initially use their source-specific variable codes; descriptions
retain the source meaning.
Series start with editorial state `raw`; ANA consistency is a separate source
dimension and does not imply editorial approval. `curated` and `approved` are
allowed states, but the CLI does not perform those editorial workflows.

Observation identity is `(series_id, observed_at, source_record_key)`. The extra
record key preserves distinct source measurements at the same timestamp.
Repeated imports update the same record and its latest import linkage. Source
quality fields stay on observations; no separate QC tables are created.

## Request provenance and recovery

`request` records the requested and resolved scope, lifecycle, counts/results,
and errors. Its nullable `request_window_days` stores the effective ANA
telemetry remote-window size before retrieval, including the default; other
routes leave it null.

`http_attempt` records catalog, frontend, and data-transfer attempts, including
failures and retries. `manifest` records each logical archive or telemetry
window, its bounds, download metadata, counts, and completion status.
`publication_coverage` links manifests to observed source coverage.
`sync_state` records successful per-series boundaries for `--start latest`.
Observation values, coverage, successful checkpoints, and manifest completion
are committed together. Historical request/attempt/manifest records remain
when values are updated; there is no observation-revision table.

The application omits unused reference entities such as forecast/QC tables,
assets, historical flood levels, and station level thresholds. It does not
alter or import the reference database's records.
