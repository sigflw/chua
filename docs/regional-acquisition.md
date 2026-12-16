# Regional bulk acquisition

CHUA writes independently readable NetCDF-4 files under `COLLECTION/data/`.
`registry.sqlite` indexes those files; it does not hold the observation arrays.
New collections use the [flat schema-4 layout](collections.md). Dataset IDs
remain stable. Use `list --files` to discover relative NetCDF paths, and
prepend the collection root when opening them.

## Acquire with the CLI

These commands select 2023–2024 RS/SC data without a Python acquisition helper.
Use a new output directory. Run each source separately so a source failure does
not prevent requesting the other sources.

```sh
chua fetch --source uniplu-br --states RS,SC --networks Telemetria \
  --max-cadence-seconds 3600 --variables rain_mm \
  --start 2023-01-01 --end 2024-12-31 \
  --collection runs/regional --downloads runs/regional-inputs \
  --report-dir runs/regional-reports/rain

chua fetch --source ana-hidroweb --states RS,SC \
  --max-cadence-seconds 3600 --variables level,flow \
  --start 2023-01-01 --end 2024-12-31 \
  --collection runs/regional --downloads runs/regional-inputs \
  --report-dir runs/regional-reports/ana

chua fetch --source inmet-automatic --states RS,SC \
  --variables rain,wind_speed,wind_direction,air_temperature \
  --max-cadence-seconds 3600 --start 2023-01-01 --end 2024-12-31 \
  --collection runs/regional --downloads runs/regional-inputs \
  --report-dir runs/regional-reports/inmet

chua fetch --source pardig-nrt --pardig-layout auto \
  --bbox=-57.6497,-33.7508,-48.3585,-25.9558 \
  --start 2023-01-01 --end 2024-12-31 \
  --collection runs/regional --downloads runs/regional-inputs \
  --report-dir runs/regional-reports/pardig

chua list --files --collection runs/regional
chua coverage --collection runs/regional --output runs/regional-coverage.csv
chua check --collection runs/regional
```

PARDIG retains every selected native grid center in the rectangle. There is no
polygon mask, interpolation, time aggregation or conversion of instantaneous
`m/h` rates into accumulated rain. Longitudes retain their published convention.
Station-source `--states` does not calculate a gridded bbox; provide it explicitly.

## Selection and source failures

`--states` accepts Brazilian UF codes or official state names, case-insensitively.
It normalizes selection only, preserving provider metadata. Explicit `--stations`
and other filters intersect. State and cadence filtering are supported by
HidroWeb telemetry, INMET automatic and UNIPLU-BR. Network selection is specific
to UNIPLU-BR. Unsupported combinations fail instead of being ignored.

Published cadence takes precedence. Where it is unavailable, selection estimates
the modal positive whole-second interval between distinct nonmissing observation
times across selected variables in the station work unit, choosing the shorter
interval on ties. Missing measurements in another selected variable are retained
when the station qualifies. Intra-second clusters
are retained, but do not establish nominal sampling cadence. An unknown cadence
cannot satisfy a requested maximum. Cadence filtering selects data; it never
resamples it or removes existing data from a collection.

The CLI defaults to `--on-error continue`: conflicting station inputs are
reported and unaffected station units continue. A failed unit contributes no
partially validated data. The CLI prints the report and returns nonzero if any
unit failed. Empty responses and selection exclusions are separate outcomes,
not failures or acquisition checkpoints. `--on-error stop` stops at the first
source-unit failure. Authentication, input-archive and storage failures remain
fatal. Previously completed units remain available in either case.

HidroWeb uses the frontend's bulk telemetry export, with up to ten stations per
request, 365-day windows, a shared session and the existing rate limiter and
transient retries. Oversized exports are split. Missing station results are
retried individually. `ana-hidroweb` aliases `ana-telemetry`; `ana-xml` remains a
separate web-service route, and `ana-conventional` remains the daily archive route.

Conflicting UNIPLU measurements at one native timestamp are rejected consistently
across row groups. Identical duplicate measurements are accepted. No conflicting
value, preferred catalog entry or fallback source is chosen automatically.

Use the catalog to inspect ambiguous public station codes:

```sh
chua catalog --source ana-hidroweb --stations 87153000 \
  --start 2023-01-01 --end 2024-12-31 --format csv
```

Then supply the desired `--catalog-ids` together with its public `--stations`
selection. Exactly one eligible catalog entry must remain per public code.
For a rejected UNIPLU gauge, explicitly request HidroWeb `rain` with the station
code and affected dates from the report. Its data remain a distinct source
product; CHUA does not splice it into the UNIPLU dataset.

## Retained inputs and reporting

Native INMET annual ZIPs, the UNIPLU release ZIP and HidroWeb station/window JSON
responses remain under `--downloads`. Downloads are installed atomically;
incomplete transfers are not reusable files. Normal fetches request current data.
Use `--reuse-downloads` deliberately to reuse retained inputs, or `import --file`
to replay a local input. Reused inputs can omit later provider corrections.
HidroWeb reuse still discovers current catalog metadata; a native JSON import
without state metadata cannot satisfy a state filter offline.

UNIPLU outer ZIPs are filtered by state/year before extracting their Parquet
members. Rows are decoded in batches, and selected station series are spooled
on disk while checking conflicts. The temporary SQLite spool is disposable and
is removed after the unit; it is neither final storage nor a request-history DB.
Publication has a bounded per-unit memory budget; exceptionally dense inputs
should be requested in smaller date windows. Variables, timestamps, precision,
source time declarations, zeros and missing values remain native.

PARDIG `auto` estimates decoded volume from intersecting chunks in the spatial
and historical time-series layouts. `spatial` and `timeseries` force a historical
layout. Each selected data chunk is fetched/decoded once and cropped float32
arrays are staged locally before temporal blocks are emitted. Live frames use
their published layout; unpublished live frames are reported and skipped.
There is no persistent PARDIG chunk cache. Temporary disk space must accommodate
the selected field; this avoids materializing an entire archive in memory.

`--report-dir` writes/replaces `acquisition.json`, `issues.csv`, `files.csv`,
`stations.csv` and `coverage.csv`. Coverage and inventory describe the current
collection, including data from earlier source requests; acquisition outcomes
refer to the current command. Reports distinguish present-but-missing values,
valid zeros and gaps between valid observations. They do not invent a regular
time axis or imply uninterrupted coverage. Empty tables contain no CSV rows.

`check` is read-only. It checks SQLite integrity/foreign keys, NetCDF definitions,
bounds, counts, time order, coordinates and masks, and reports unindexed files.
It does not delete an abandoned staging file or repair provider measurements.

## Library entry points

```rust,no_run
use chua::{acquisition::{self, AcquisitionOptions, DateRange, Request, Source}, store::Collection};
# fn main() -> anyhow::Result<()> {
let mut collection = Collection::create("runs/regional-library")?;
let request = Request::new(Source::AnaTelemetry,
    DateRange::new("2023-01-01".parse()?, "2024-12-31".parse()?)?);
let mut options = AcquisitionOptions::default();
options.filter.states = vec!["RS".into(), "SC".into()];
options.filter.max_cadence_seconds = Some(3600);
let report = acquisition::fetch_with_options(
    &mut collection, &request, std::path::Path::new("runs/regional-inputs"), &options)?;
if report.has_failures() {
    // Inspect typed AcquisitionIssue outcomes; unaffected results remain stored.
}
# Ok(())
# }
```

`discover_stations` exposes `CatalogEntry` metadata. `import_with_options` uses
the same selection and source-unit validation as bulk fetch. The existing
`fetch`, `import_file` and direct route parsers remain strict/incremental entry
points; use the options entry points for station-unit isolation and regional
controls. `analysis::coverage`, `Collection::files` and `Collection::check` expose
the reporting functions independently of the CLI.

`Collection::append_many` publishes a caller-supplied cohort in one registry
transaction and returns the number of installed NetCDF files. Overlapping
incoming samples have ordered append/replacement semantics, including missing
values. Files are finalized, synced once, installed and their directories synced
before the index commits. Failures retain previously committed data. Normal
append remains durable; no preload shim or deferred-durability option is needed.

ANA XML and BNDMET also accept `--max-cadence-seconds` with explicit station
codes. The CLI validates each 30-day ANA XML station window before publishing
it. BNDMET requests each variable separately, so its failure reports and
observed cadence apply to one station, window and variable. A failed wind
response can therefore be retried without requesting rain again. Authentication
and collection write failures stop the command. State and network filters
require source metadata and are unavailable for these two routes.
