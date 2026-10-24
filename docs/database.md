# SQLite application schema

The CLI creates a fresh application database. There are no migrations; an
incompatible existing schema is rejected. Re-import into a fresh database
after schema changes. `scratch/history.sqlite` is a read-only reference and is
never an application database.

## Inventory and observations

| Table or view | Responsibility |
| --- | --- |
| `stations` | Provider-qualified station identity and useful inventory metadata. The original station number remains text. |
| `variables` | Canonical variable code, readable name, unit, and description. |
| `station_variables` | Registered station-variable pairs, interval, statistic, and any source definition needed to keep one meaning per pair. |
| `observed_value_versions` | Current values by station, variable, timestamp, and provider or local version. |
| `observed_values` | Preferred value at each station, variable, and timestamp. This is a view. |
| `retrieval_coverage` | Successfully checked half-open periods, including successful no-data responses. |
| `database_config` | Fixed database timezone offset. |

Station keys include the provider, for example `ana:74100000` and `inmet:A001`.
`station_variables` has one row per station and variable, so the same code can
have a daily interval at one station and an hourly interval at another.
Conventional ANA source definitions are recorded there so measurement type,
method, daily mode, and source hour cannot silently change the meaning of
`level` or `flow`. Incompatible definitions for a registered pair are rejected
before coverage is reused.

Codes identify measurements independently of provider and cadence. The ANA
routes share `rain`, `level`, and `flow`; INMET precipitation also uses `rain`.
This release does not migrate databases containing former cadence-suffixed
codes; re-import into a fresh database.

`observed_value_versions` has the primary key
`(station_number, variable, observed_at, version)` and a foreign key to
`station_variables`. Its version is one of `provider_raw`,
`provider_curated`, or `local_curated`. Provider imports update only their own
version; the application does not edit or delete a local override. Reimporting
the same version updates its value, including replacing a number with `NULL`.

The `observed_values` view selects by version presence in this order:

1. `local_curated`
2. `provider_curated`
3. `provider_raw`

A curated `NULL` remains the preferred value rather than revealing a lower
version. Removing a local override reveals the preferred provider value. No
duplicate preferred-value storage or trigger is used.

## Coverage and transactions

Coverage is stored as `[start, end)` for one station-variable pair, not inferred
from the first or last observation. Normal fetches subtract existing coverage
and request uncovered gaps. `--refresh` bypasses that check. Overlapping and
adjacent periods are merged; the merged row records the latest retrieval time
that contributed to it.

Observation upserts and successfully checked coverage commit together. A
successful response with no observations can still cover its scope. Failed,
malformed, incomplete, or missing source data leaves the affected periods
uncovered. Independent station, archive-year, or telemetry-window imports
commit independently. Parser staging uses a bounded temporary SQLite table; it
is not persistent application history.

There are no persistent `request`, `http_attempt`, `manifest`,
`publication_coverage`, or `sync_state` tables. The CLI prints retrieval
diagnostics and keeps run results in memory. INMET transfer validators are
stored in small sidecars beside partial downloads under the ignored `runs/`
directory and removed after successful import.

## Time

New databases default to fixed offset `-03:00`. Choose an offset with
`--timezone ±HH:MM` when creating the database. Later attempts to select a
different offset fail because observations and coverage would first need
conversion. Known-offset timestamps are converted to the database offset;
source wall times without an offset use the configured offset. Timestamps use
fixed nanosecond precision and retain the offset. Equivalent instants normalize
to the same key. Date-only observations remain date-only.

Coverage boundaries use the same offset-bearing timestamp form. CLI dates are
calendar dates in the database timezone; `--end` is inclusive and is converted
to an exclusive midnight boundary internally. `now` is resolved once in that
timezone.

The schema intentionally omits request history, per-value source payloads,
source quality JSON, series IDs, and an edit audit trail. See the
[architecture](architecture.md) and current [ANA](ana-status.md) and
[INMET](inmet-automatic.md) route limits.
