# Provider acquisition

The CLI uses the [regional bulk acquisition](regional-acquisition.md) options
entry points: station/state/network/cadence selection, retained inputs, typed
per-unit failures, and coverage/integrity reports. Existing `fetch` and
`import_file` library functions remain strict/incremental. `ana-hidroweb` aliases
`ana-telemetry`. Requests use the collection's canonical variable codes.

`fetch --source SOURCE` downloads into a collection. `import --source SOURCE
--file PATH` uses the same parsers on retained provider files. Both accept
`--stations`, `--variables`, `--start`, `--end` and `--collection`. A comma-separated
selection or `all` is accepted. Unsupported variable names fail.

Dates are inclusive source-calendar dates. Source time labels are retained;
`now` resolves to the current UTC calendar date. Explicit stations are required
by ANA XML and BNDMET. INMET, ANA HidroWeb and ONS can discover/select all stations
available in their respective sources. All-station operation has not been
qualified nationwide.

Timestamp labels with offsets are authoritative. ANA telemetry JSON/XML and
BNDMET local clock labels require `--source-timezone -03:00` or an IANA name
such as `--source-timezone America/Sao_Paulo`; use the declaration established
for your source. No zone is guessed. Supplying this option for offset-bearing
labels fails. Conventional ANA dates remain dates; the option applies only to
rows with source clock labels. A rain-only ZIP selection skips unselected
clock-based products before parsing them.

INMET automatic, IMERG and forecasts provide UTC timestamps. ONS hourly keeps
its declared `America/Sao_Paulo` zone in metadata. These routes reject an extra
`--source-timezone` declaration. BNDMET epoch-millisecond records are absolute
instants and produce UTC labels. See [time declarations and alignment](time.md)
for analysis conversion and observation-day requirements.

| Source | Measurements | Representation |
| --- | --- | --- |
| `ana-conventional` | `precipitation`, `water_level`, `discharge` | Daily native date or source-hour labels; distinct methods, measurement types and provider consistency levels remain distinct datasets |
| `ana-telemetry` | `precipitation`, `water_level`, `discharge` | HidroWeb JSON as published; public station code mapped to internal catalog ID |
| `ana-xml` | `precipitation`, `water_level`, `discharge` | Telemetry web service XML, with source time precision and fractional levels retained |
| `inmet-automatic` | 17 automatic station measurements | Annual archives; native UTC hours, maxima/minima and other statistics remain distinct |
| `bndmet` | `precipitation`, `wind_speed`, `wind_direction` | Original observation times; separate wind components, no hourly rain aggregation |
| `ons` | `discharge_inflow`, `discharge_outflow` | Original reservoir records, including 23:59 labels and finite signed values |
| `imerg` | `precipitation` | Early V07 half-hour mean rates in mm/hr, cropped to the requested bbox |
| `ecmwf`, `noaa` | `precipitation` | Native IFS/GFS surface accumulations in m / kg m^-2; no differencing, clipping or unit conversion |
| [`camels-br`](camels-br.md) | Published discharge, meteorological and quality columns | Daily original measurement products; gauge metadata from native GeoPackages |
| [`cabra`](cabra.md) | Discharge and ENS/ERA5/REF climate columns | Daily published series and outlet metadata; unavailable REF tables produce warnings |
| [`uniplu-br`](uniplu-br.md) | `precipitation` | Original ZIP/Parquet publication; native clocks, network/cadence distinctions and fixed UTC metadata |
| [`era5-icechunk`](era5-icechunk.md) | Supported surface and pressure fields | Public Earthmover ERA5 spatial groups, native values and coordinates |
| [`era5t`](era5t.md) | Documented CDS surface/pressure catalog | Native GRIB1/2; experiment versions and forecast references remain distinct |
| [`ifs-analysis`](ifs-analysis.md) | Documented operational surface/pressure catalog | Authenticated MARS analyses on requested 0.1° grid; forecasts are rejected |
| [`pardig-nrt`, `pardig-lr`](pardig.md) | `precipitation` | Instantaneous native m/h rates at 15-minute cadence; NRT historical/live and LR remain distinct |

BNDMET uses `INMET_API_KEY` and IMERG uses `EARTHDATA_TOKEN`, read at request time.
Credentials are neither written to artifacts nor included in request errors.
The ANA HidroWeb routes retain public frontend token handling from the existing
implementation; they do not use personal credentials.

ERA5 Icechunk is public. PARDIG attempts public access and can use Google
Application Default Credentials when authentication is required. ERA5T uses
`CDSAPI_KEY` or `.cdsapirc`; IFS analyses use `ECMWF_API_KEY` and
`ECMWF_API_EMAIL` or `.ecmwfapirc`. The route documents describe endpoint and
configuration options. Credential values are not stored in collection metadata.

Gridded sources require `--bbox west,south,east,north`. Live forecasts also
require an explicit UTC `--cycle`, for example `2026-07-20T00:00:00Z`. Forecast
messages retain cycle and accumulation start in dataset metadata; time labels
identify the source valid time. Different accumulation starts remain distinct
datasets. Retained IMERG HDF5 import uses `--cycle` as the granule start time.
A forecast import reads source cycle metadata from the GRIB file.

ERA5 Icechunk, ERA5T, IFS analyses and PARDIG require a bbox and reject a forecast
cycle. `--pressure-levels` selects published levels in hPa for ERA5 Icechunk,
ERA5T and IFS analyses; omitted levels select all available levels. Other sources
reject the option. Pressure coordinates retain their source units and ordering;
the query alone is converted when necessary. No gridded route interpolates data
locally. MARS provides the requested 0.1° IFS analysis grid.

CAMELS-BR and CABra retain calendar dates without invented observation-day
boundaries. UNIPLU's native naive timestamps use its published fixed UTC-offset
metadata, without geographic timezone inference. Reanalysis and PARDIG times
carry explicit UTC offsets. PARDIG cadence does not create an integration
interval. Native GRIB statistical processes and bounds distinguish instantaneous
fields, means and accumulations; decoder unit labels account for those processes
without changing encoded physical values.

```sh
cargo run -- import --source ecmwf \
  --file tests/fixtures/forecast/ecmwf.grib2 \
  --bbox=-0.1,-0.1,0.35,0.35 \
  --start 2026-07-20 --end 2026-07-20 --collection runs/forecast
```

Retained BNDMET JSON import requires exactly one `--variables` selection. ANA
conventional CSV names must identify Chuvas, Cotas or Vazoes; ZIPs may contain
those products together. Other recognized ANA products are skipped with a
warning, and archives containing no supported product fail. Extracted ANA
inspection tables have a separate [retained CSV command](ana-inspection.md).

Serial request windows are bounded: ANA XML/BNDMET use 30-day windows,
HidroWeb telemetry uses 365-day windows with one-day remote padding, ONS uses
monthly CSVs, IMERG catalogs one UTC day at a time, and forecasts use explicit
provider lead schedules. The CLI and options-based library workflow retain
complete native station inputs for explicit reuse and validate station units
before publication; see [regional acquisition](regional-acquisition.md).
The older INMET `fetch` entry point streams annual downloads to temporary files
and parses station CSVs one at a time. There is no persisted HTTP history,
acquisition coverage or retry checkpoint. Earlier completed batches remain when
a later transfer fails, and rerunning the request replaces matching samples.

Current tests exercise retained ANA and INMET fixtures, native XML/BNDMET/ONS
records, native IMERG crop data, GRIB parsing, and the collection/export pipeline.
Live endpoints, forecast availability, credentials and nationwide completeness
have not been qualified by this refactor.

## Rust route modules

The facade's `Request`, `Source`, `fetch` and `import_file` remain the common
entry points. Parsers and route-specific behavior live together in:

| Source | Module under `acquisition::providers` |
| --- | --- |
| `ana-conventional` | `ana::conventional` |
| `ana-telemetry` | `ana::telemetry_json` |
| `ana-xml` | `ana::telemetry_xml` |
| `inmet-automatic` | `inmet::automatic` |
| `bndmet` | `inmet::bndmet` |
| `ons` | `ons::hourly` |
| `imerg` | `nasa::imerg_early` |
| `ecmwf` | `ecmwf::ifs` |
| `noaa` | `noaa::gfs` |
| `camels-br` | `camels_br` |
| `cabra` | `cabra` |
| `uniplu-br` | `uniplu_br` |
| `era5-icechunk` | `ecmwf::era5_icechunk` |
| `era5t` | `ecmwf::era5t` |
| `ifs-analysis` | `ecmwf::ifs_analysis` |
| `pardig-nrt`, `pardig-lr` | `google::pardig_nrt`, `google::pardig_lr` |

The old mixed `station`, `grid` and provider-client modules are removed.
`ana::conventional` and `inmet::automatic` expose `parse_csv`/`parse_zip`;
telemetry JSON, telemetry XML, BNDMET and ONS expose `parse`; gridded routes
expose `parse_file`. Station facts use `chua::store::Station`, and CSV export
is `Collection::export_csv` in store.

The CLI and options-based library APIs publish gridded batches through one
bounded NetCDF writer. IMERG supplies half-hour HDF5 granules. ECMWF IFS
forecasts, ERA5T, IFS analyses and NOAA GFS supply decoded GRIB fields.
ERA5 Icechunk and PARDIG supply Zarr frames. The writer applies the requested
source dates and combines consecutive frames only when dataset definitions and
axes match and times increase. Different forecast cycles or accumulation
origins keep their own dataset IDs. An out-of-order or replacement frame
starts another append so collection replacement rules still apply.

PARDIG's historical spatial and time-series archives have different chunk
layouts. Its layout reader compares their decoded cost and stages cropped
float32 tiles on disk to emit time-ordered blocks. Both PARDIG acquisition
interfaces use the same cloud traversal, credential fallback and treatment of
unpublished live frames.

## Transient native intake

`NativeClient::fetch` and `import_native` send independent `NativeSource` units
into a caller-owned sink without creating a collection. The supported live
routes are ANA XML, BNDMET, ONS hourly, IMERG Early, ECMWF IFS and NOAA GFS.
The same provider request and parsing path feeds the collection fetch API.
A unit contains native datasets/blocks and a `SourceReceipt`: provider identity,
SHA-256 and byte length of the actual source bytes, requested dates, and declared
native intervals, cycle and lead when known. IMERG catalog responses have a
separate catalog receipt. Temporary paths and credentials are not source identities.

The caller owns durable publication, revisions, coverage, replay and retention.
A successful sink call counts one accepted source, including a valid empty
station response. `StreamError` distinguishes unavailable, invalid,
authentication, cancellation, local setup/I/O and sink failures and records the
number of sources accepted before failure. It makes no claim that the caller
persisted them. A later failure cannot undo earlier successful sink calls.

`NativeOptions` selects bounded HTTP timeouts, station window sizes, an explicit
forecast lead order, cancellable request pacing and a cancellation callback.
A blocking request completes or reaches its configured timeout; cancellation is
checked between requests and during pacing. NOAA defaults to ten seconds between
lead requests. An explicit pacing option can override this for mirrors/tests.
Explicit lead requests still respect the inclusive source-calendar date range.
Credentials may be supplied transiently or read from the existing environment
variables; neither is included in receipts.

For ANA XML and BNDMET, `source_timezone_is_default` explicitly permits mixed
source labels: offset-bearing timestamps remain authoritative, and the supplied
zone resolves only unzoned clocks. Their `parse_with_timezone_default` entry
points expose the same interpretation for retained data. Different time kinds
become distinct native fragments, preserving original labels. Ordinary parser
calls retain the strict single-declaration behavior above. Equal instants with
different offset spellings deduplicate equal measurements and reject conflicts.

Native file import takes an explicit scratch directory. It copies and hashes in
bounded chunks into a private snapshot retaining the original basename, then
parses those same bytes. The caller's file remains untouched even if it changes
while decoding. `import_native_with_options` checks cooperative cancellation
through copying, around decoding and before the sink; unaccepted snapshots are
removed on cancellation or failure. Scratch storage remains caller-owned for
process-interruption recovery.

`ana_invalid_measurements_as_missing` explicitly maps malformed or nonfinite ANA
field numbers to missing native measurements. The default rejects them. With the
fallback-zone interpretation, the supplied zone also defines source-calendar date
selection for offset-bearing ANA/BNDMET labels, without replacing their offsets.

Each accepted source also carries opaque `source_artifacts` guards. Keep these
through canonical publication or an explicit abort; dropping the last guard
removes only its owned staging. Receipts contain no temporary paths. ECMWF index
responses have separate supporting receipts and guards. `NativeClient` reuses
HTTP connections for the selected timeout and preserves pacing between serial
fetch calls, including an unavailable NOAA cycle followed by an older cycle.

`ons_record_policy = OnsRecordPolicy::Review` preserves duplicate native records
in independent fragments for downstream review. Malformed and nonfinite numbers
become missing with typed station/variable/time diagnostics. Strict parsing remains
the default. Chua retains the published clocks, including 23:59; the caller owns
its operational hour convention and can omit conflicting hours while keeping
valid neighboring records.

Forecast batches retain physical geographic cell spacing in dataset attributes,
exposed by `Dataset::geographic_spacing`, including a one-cell crop. Forecast
selection includes cells whose physical footprints touch the requested bounding
box. Decoder coordinates and native precipitation units remain intact; a signed
bounding box can select native longitudes in 0–360 degrees without rewriting them.
