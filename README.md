# CHUA — Climate & Hydrology Unified Access

CHUA retrieves provider data into a collection of NetCDF artifacts, indexed by
`registry.sqlite`. Rust consumers can discover datasets, append observations,
read time and spatial slices, compute summaries, normalize temporal data on
demand, and export selections as CSV.
The CLI uses the same library. New collections group files by provider and
route, for example `data/inmet-automatic/rain--A001--2025-01-01T000000Z--2025-01-01T010000Z.nc`.

Source values and time labels are retained. Acquisition does not shift data
into an operation timezone, aggregate observations into hourly bins, round water
levels, or apply local edits. It keeps current provider data, with no checksum,
provenance, request-history or revision system.

The data contract is standalone **NetCDF-4 files** under `<collection>/data/`;
`registry.sqlite` is their auxiliary discovery index. Use `list --files` to list
NetCDF paths. Regional acquisition, source-unit failure reports, coverage and
integrity checks are described in [regional bulk acquisition](docs/regional-acquisition.md).

Run `chua dashboard --collection PATH` to open a local collection in your browser.
The [Dioxus dashboard](docs/browser-explorer.md) maps stations and grid footprints,
displays grid frames and station, cell and area-weighted rectangle series over
a shared date window, and shows monthly and annual coverage.
Acquisition and normalization use the Rust API and CLI.
Import [ANA station inspection records](docs/ana-inspection.md) to view spot
gaugings, published rating curves and cross sections in the dashboard.

## Use a collection

An offline example using a retained provider fixture:

```sh
cargo run -- import --source inmet-automatic \
  --file tests/fixtures/inmet-2025-a001.csv \
  --stations A001 --start 2025-01-01 --end 2025-01-01 \
  --collection runs/example-v3

cargo run -- list --collection runs/example-v3

cargo run -- export --collection runs/example-v3 \
  --dataset inmet/automatic/A001/rain \
  --start 2025-01-01T01:00:00Z --format csv

cargo run -- summary --collection runs/example-v3 \
  --dataset inmet/automatic/A001/rain
```

Live acquisition uses `fetch` with the same source, station, variable and date
arguments. `init` creates an empty collection; `fetch` and `import` also create
one when needed. `status` aliases `list`, and `slice` aliases `export`.

```sh
cargo run -- fetch --source ana-telemetry --stations 65310001 \
  --variables rain,level,flow --start 2026-10-20 --end 2026-10-20 \
  --collection runs/ana
```

Dates are inclusive source-calendar dates. `--end now` uses the current UTC
calendar date. `--start latest` requires explicit stations and variables with
stored data for every selected pair. It rereads the last stored day so later
arrivals and changed values can be appended. No request coverage is tracked;
empty responses do not move an acquisition checkpoint. Repeating an import
replaces matching source timestamps with the newly returned values, including
missing values, without deleting samples omitted from the new response.

Timezones have one authority: an offset in each timestamp, or a fixed offset /
IANA zone in dataset metadata. Unzoned clocks need a source declaration; routes
without published timezone metadata require `--source-timezone`. Date-only
observations remain calendar dates. The analysis
module's `align_time` resolves these declarations into a requested timezone,
requiring an explicit observation-day definition for dates. See
[time declarations and alignment](docs/time.md).

## Normalize time series and grids

Use `normalize` to aggregate, average, integrate rates or deaccumulate acquired
data into fixed time steps. The Rust library exposes the same calculations.
Native collections stay unchanged; QC and operator corrections remain downstream.

```sh
chua normalize --collection runs/example-v3 \
  --dataset inmet/automatic/A001/rain --method sum \
  --start 2025-01-01T00:00:00Z --end 2025-01-01T03:00:00Z \
  --step 1h --timezone America/Sao_Paulo --output runs/hourly.csv
```

Partial bins use available valid contributions; empty bins stay missing.
See [temporal normalization](docs/time.md#temporal-normalization) for rate
integration, forecast fragments, units, source support and streaming APIs.

## Implemented sources

| Source argument | Provider data |
| --- | --- |
| `ana-conventional` | HidroWeb conventional ZIP/CSV: daily rain, level, flow |
| `ana-hidroweb`, `ana-telemetry` | HidroWeb catalog and bulk telemetry JSON exports |
| `ana-xml` | ANA telemetry web-service XML measurements |
| `inmet-automatic` | INMET automatic annual ZIP/CSV, 17 variables |
| `bndmet` | BNDMET rain, wind speed and wind direction |
| `ons` | ONS reservoir inflow and outflow CSV |
| `imerg` | IMERG Early V07 native half-hour precipitation rates |
| `ecmwf`, `noaa` | IFS/GFS native surface precipitation accumulation messages |
| `camels-br` | All CAMELS-BR v1.2 measurement products and gauge metadata |
| `cabra` | Discharge and ENS/ERA5/REF daily climate series with outlet metadata |
| `uniplu-br` | Original published rainfall networks, native cadences and station metadata |
| `era5-icechunk` | Historical ERA5 surface and pressure fields from public Icechunk |
| `era5t` | CDS surface/pressure fields; preliminary and final products remain distinct |
| `ifs-analysis` | Operational IFS analysis fields on a provider-supplied 0.1° grid |
| `pardig-nrt`, `pardig-lr` | Native PARDIG instantaneous precipitation rates; `pardig` aliases NRT |

The acquisition and parser implementations combine this repository's ANA/INMET
routes with provider and NetCDF functionality extracted from `mgb-ops`.
Gridded routes require a bbox. ERA5, ERA5T and IFS analyses support
`--pressure-levels 1000,850,500` in hPa; omitting it selects published levels.
Only the forecast routes use `--cycle`. Native archives, Parquet, Zarr and
Icechunk inputs are read directly without a Python runtime or CSV intermediary.

Tests exercise retained provider records and native array formats. Small live
ERA5 and PARDIG reads and selected CAMELS-BR/CABra release imports were verified;
authenticated CDS/MARS retrieval and nationwide acquisition remain unqualified.
See [provider behavior](docs/providers.md),
[ANA limits](docs/ana-status.md) and [INMET behavior](docs/inmet-automatic.md).

## Rust library

The native `chua` package provides a library with public `store`, `acquisition`
and `analysis` modules, plus an executable with a private `cli` module.
Consumers depend on `chua` and use paths such as `chua::store::Collection` and
`chua::acquisition::providers`. Store owns CSV export through
`Collection::export_csv`. Acquisition exposes one module per provider route.
The former `chua-store`, `chua-acquisition` and `chua-analysis` packages have been
removed; their consumers must depend on `chua` and use the corresponding modules.
See [architecture](docs/architecture.md) and [collection APIs and layout](docs/collections.md).

The dependency graph still includes C libraries for SQLite, compression and
cryptography. Removing them is [future work](.dev/pure-rust.md).

CSV export is implemented. TIFF, Zarr and Parquet export are not yet implemented.
Model workflows, operational corrections, run management and integration of
`mgb-ops` callers remain outside this library. The sibling `mgb-ops` checkout
has not been changed.

New collections use registry schema 4. Schema-3 collections remain readable
and writable. Use `chua migrate-layout` to copy an existing schema-3
collection into the [flat layout](docs/collections.md#copy-an-existing-collection-to-the-flat-layout).
Schema 1 and 2 collections and previous observation databases require re-import.
`scratch/history.sqlite` remains a read-only reference. Repository examples,
downloads and diagnostic outputs belong under ignored `runs/`.

```sh
cargo build --locked
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --all --check
```
