# Planned observed-data contract

This supersedes the observation-model and bookkeeping
choices in [the earlier implementation plan](implementation-plan.md).
See [the current database documentation](../docs/database.md) for implemented
behavior. No application changes are included in this plan.

## Inventory and variable definitions

Keep the observation model centered on station inventory, a shared variable
catalog, and registered station–variable pairs. Store each metadata fact once.

| Object | Responsibility |
| --- | --- |
| `stations` | Station identity and inventory metadata, including provider, original station number, name, location, and other useful station attributes. |
| `variables` | Variable code, readable name, unit, and optional description. |
| `station_variables` | Registered station–variable pairs and their measurement metadata, including interval and statistic where needed. |
| `observed_value_versions` | Stored observations, separated by provider or local curation version. |
| `retrieval_coverage` | Successfully checked station–variable periods, including periods returning no data. |
| `database_config` | Database time convention. |
| `observed_values` | A view returning the preferred version at each station, variable, and timestamp. |

Use provider-qualified station identifiers, such as `ana:74100000` and
`inmet:A001`, in the `station_number` keys below. Keep the original unqualified
station number separately in inventory, as text to preserve leading zeroes.

Variables describe measurements rather than retrieval sources: for example,
`rain`, `level`, and `flow`. Use readable names such as “Precipitation” instead
of repeating the code in the name. Provider API fields and source-column
mappings belong in importers, not in the variable catalog.

Define a station's measurement interval and statistic once in
`station_variables`. Hourly and daily rainfall are different measurements and
must not overwrite each other. They are not expected to coexist for the same
station and variable; if both are needed, use distinct catalog codes such as
`rain_hourly` and `rain_daily`.

There is no series table or stored series identifier. Derive the readable series
name as `{station_number}.{variable}` when needed, for example
`ana:74100000.flow`.

## Stored values and preferred-value view

`observed_value_versions` contains:

| Column | Meaning |
| --- | --- |
| `station_number` | Provider-qualified station identifier. |
| `variable` | Registered variable code. |
| `observed_at` | Observation timestamp or date, following the database time rules below. |
| `version` | One of `provider_raw`, `provider_curated`, or `local_curated`. |
| `value` | Nullable numeric measurement. |

The primary key is `(station_number, variable, observed_at, version)`. A foreign
key to `station_variables` ensures that observations belong to a registered
station–variable pair. Registration also references `stations` and `variables`.

Later runs insert new observations and update existing observations of the same
version. No duplicate rows are allowed for that key. Provider imports write
only their provider versions; manual curation writes `local_curated`.

The `observed_values` view exposes `station_number`, `variable`, `observed_at`,
and `value`, with one row per `(station_number, variable, observed_at)`. It
selects the first existing version in this order:

1. `local_curated`
2. `provider_curated`
3. `provider_raw`

Select by version presence, not by non-null value. A curated `NULL` wins over a
lower-priority numeric value, allowing an observation to be explicitly marked
missing or invalid. Removing a local override reveals the preferred remaining
provider version. Do not maintain a second stored copy of the preferred value
through triggers.

For example, raw flow of 120, provider-curated flow of 125, and locally curated
flow of 123 at the same station and timestamp produce one view row with 123.

Do not repeat original source time, source value, source unit, time basis,
source record keys, quality JSON, or per-value import identifiers and timestamps
on stored observations. Source curation distinctions are represented by
`version`. Any other source distinctions that affect measurement meaning must
be resolved explicitly by the importer and inventory definition; do not let
processing order silently select among incompatible measurements.

This contract stores current versions, not a history of manual edits.

## Retrieval coverage

`retrieval_coverage` contains:

| Column | Meaning |
| --- | --- |
| `station_number` | Provider-qualified station identifier. |
| `variable` | Registered variable checked. |
| `start` | Inclusive beginning of the successfully checked period. |
| `end` | Exclusive end of that period. |
| `retrieved_at` | Timestamp of the successful retrieval. |

Coverage references registered station–variable pairs. It describes the scope
successfully checked, not the first and last timestamps found in observations.
Do not infer coverage from stored values.

Provider versions arrive per row within a response. Record one covered period
per station and variable, without a version dimension, while importing each row
under its own provider version.

- Successful retrieval with observations saves values and coverage together.
- Successful retrieval with no observations still saves coverage.
- Failed or incomplete retrieval leaves unfinished periods uncovered. A source
  error or unrecognized response is not a successful no-data response.
- Normal requests subtract existing coverage and retrieve only uncovered gaps.
- An explicit `--refresh` bypasses coverage for the requested period.
- Merge overlapping or adjacent coverage for the same station and variable.
  For a merged period, `retrieved_at` is the latest successful retrieval
  contributing to it; it does not claim every part was checked at that time.
- Commit imported values and their successful coverage atomically. Independently
  completed retrieval periods may commit separately.

For example, successful January coverage suppresses another January retrieval
even if January returned no values. A January–February request retrieves only
the uncovered February period.

Refreshing a period does not delete existing observations omitted by the new
response. Explicitly reported missing values update their provider version to
`NULL`. Imports never overwrite `local_curated`.

This replaces persistent `request`, `http_attempt`, `manifest`,
`publication_coverage`, and `sync_state` tables for the agreed bookkeeping
purpose. Keep retrieval diagnostics in ordinary logs, without secrets.
Runtime retry and recovery handling still need to work; they do not justify a
permanent request history in this contract.

## Database time convention

Store a user-selected `timezone` setting in `database_config`, defaulting to
the constant offset `-03:00` (GMT−3, without daylight-saving adjustments).

- Interpret source timestamps with an unknown timezone using this setting.
- Convert source timestamps with known timezones into the configured database
  timezone.
- Use a consistent offset-bearing timestamp representation so equivalent
  instants produce the same observation key.
- Preserve date-only observations as dates; do not fabricate midnight timestamps.
- Apply the same time convention and consistent boundary representation to
  retrieval coverage.
- Choose the setting when creating the database. A later timezone change
  requires conversion of existing timestamps and coverage boundaries; changing
  only the setting is insufficient. Date-only observations remain dates.

## Implementation follow-up

Implementation is a separate task. Use a fresh application database and leave
`scratch/history.sqlite` unchanged.

1. Replace the schema and shared database operations with the agreed tables,
   constraints, preferred-value view, coverage operations, and timezone setting.
2. Update all importers to register inventory, map canonical variables and
   provider versions, normalize time, and upsert their own versions. Preserve
   missing-value handling and valid zeroes.
3. Update CLI retrieval decisions, including `--refresh` and existing date and
   `latest` handling, to use successful coverage rather than observation maxima
   or the removed bookkeeping tables.
4. Update affected callers, fixtures, tests, and current-behavior documentation
   when the implementation changes. Do not describe this plan as implemented.

Focused verification must cover version precedence (including curated `NULL`),
repeat-import updates, preservation of local curation, provider-qualified station
identity, registration constraints, no-data coverage, failed retrievals, gap
selection, interval merging, refresh behavior, atomic commits, timezone
conversion, and date-only observations. Generated test databases and diagnostics
belong under the ignored `runs/` directory.

Exact station inventory attributes, CLI setting syntax, and the manual editing
interface are implementation details not specified by this agreement. An edit
audit trail and additional source-history storage are outside this plan.
