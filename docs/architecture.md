# Architecture

The native `chua` package separates provider acquisition, canonical storage,
analysis and export into library modules. The executable keeps command parsing
and dispatch in a private `cli` module with a thin `main` entrypoint.

| Module | Owns |
| --- | --- |
| `chua::store` | Typed stations, dataset definitions, relational registry, meaningful artifact names, NetCDF encoding, current-value append/replacement, window reads and CSV export |
| `chua::acquisition` | Provider clients, source catalogs, parsers, request windows and acquisition into a collection |
| `chua::analysis` | Explicit timezone alignment, fixed-step temporal normalization and streaming summaries over dataset selections |

Acquisition and analysis depend on store; store depends on neither of them.
The root library exposes each module. Clients such as `mgb-ops` can use these
interfaces without invoking the CLI. The `mgb-ops` integration itself is still
consumer work; its model-specific and operational storage has not moved here.

Third-party dependencies still include C implementations of SQLite, compression
and cryptography. The module consolidation preserves those backends and the
collection format. Their removal is [future work](../.dev/pure-rust.md).

## Storage boundary

The extracted parts of `mgb-ops` are the NetCDF dimension-scale encoding, station
and grid data patterns, and provider-specific transport/parsing. The shared
store does not include model mini-basins, forcing/results, station offsets,
local replacements, QC flags, recipes, run caches, input sets or assistant state.
Its registry is independent of observations and supports station series and
numeric multidimensional grids through the same dataset/block interface.
`station` stores typed provider/code identities and optional metadata. `dataset`
stores individual measurement columns, typed time declarations and its directory. `dataset_attribute`
stores route-specific properties one per row, and `artifact` indexes NetCDF files.
The registry does not serialize complete dataset definitions into a text column.
`Dataset.station` is an optional typed `Station`; station facts are shared across
the provider's datasets and are not stored as string-valued dataset attributes.

NetCDF values are row-major with time first and zero or more named numeric axes.
Original source time labels accompany the sample dimension. Offset-bearing
timestamps also have a numeric UTC instant coordinate; local clocks and calendar
dates have a plain sample index. Store uses
`rust-hdf5` for NetCDF-4/HDF5 writing and native hyperslab reads. Its encoding
uses NetCDF dimension scales adapted from `mgb-ops`; it does not import that
application's broader private store framework.

## Acquisition and access

Each public module under `acquisition::providers::<provider>::<route>` owns that
route's fetching, import handling, request parameters, validation, catalogs and
parsing. ANA conventional, telemetry JSON and telemetry XML are separate routes;
INMET automatic and BNDMET are separate routes; ONS hourly, IMERG Early, IFS and
GFS each have their own route module. Shared ANA frontend authentication stays
within the ANA namespace.

CAMELS-BR, CABra and UNIPLU-BR each own their published archive and table
formats. ERA5 Icechunk, CDS ERA5T and IFS operational analyses have separate
ECMWF route modules. PARDIG NRT and LR have separate Google route modules.
Route-specific catalogs, product identities and request behavior stay with the
route; shared helpers handle native Zarr windows and GRIB field decoding.

The acquisition facade dispatches `fetch` and `import_file`, filters batches and
counts results. Common helpers handle HTTP responses, size bounds, credentials,
date windows and series assembly. Shared GRIB decoding handles grid/array
mechanics; IFS and GFS independently validate their parameter metadata and units.
Common helpers do not switch between provider implementations.

Zarr and Icechunk readers retain source pressure coordinates and exact
integer/datetime64 timestamps. Their Rust storage adapters use both Rust and
C-backed codecs. GRIB reads
stream physical messages and retain their individual grids. The native reader
disables automatic unit normalization in a scoped configuration; route-level
parameter/statistic definitions supply the correct physical units. Original
UNIPLU Parquet tables decode through bounded Arrow batches. None of these paths
requires a Python runtime or an intermediate CSV export/import.

Provider parsers produce `Batch { dataset, block }`. Native measurements are
retained without hourly aggregation, level rounding, forecast deaccumulation,
negative-value clipping or conversion into an operation timezone. See
[provider details](providers.md) for the source-specific representation.

`Collection::append` writes bounded NetCDF files under directories derived from
the semantic dataset ID. Filenames describe the first and last source timestamps.
Unsafe path characters are escaped, traversal components are rejected, and
numeric suffixes resolve occupied names without overwriting unrelated files. Existing source timestamps
are replaced when explicitly returned again; other samples remain. Only current
data is cataloged. There is no checksum, provenance, request history, revision
history or local editing layer. Downloads are temporary files in a caller-chosen
directory, with the CLI defaulting to `runs/downloads`.

`Collection::find` filters structural metadata. `visit` reads selected time
ranges and numeric-axis index windows, passing each artifact window to a
callback. `read` collects those windows for callers wanting an owned block.
Analysis and store-owned `Collection::export_csv` use `visit`, so they do not load
a whole collection.

The CLI accepts source dates rather than a database timezone. Incremental CLI
retrieval resumes from stored samples and rereads the boundary day; it does not
record successful empty requests. `analysis::align_time` is the single conversion
path from native labels to instants in a requested timezone. It uses embedded
offsets or declared source zones, resolves named zones with historical DST rules,
and rejects ambiguous/nonexistent local clocks. Calendar dates require an explicit
observation day and become intervals. Conversion preserves values, precision,
coordinates and declared source intervals. Explicit temporal aggregation,
resampling, rate integration and deaccumulation are opt-in analysis operations.
Joining unrelated series remains a consumer task. See [time behavior](time.md).

See [collection layout and APIs](collections.md). Additional exporters and
analytical functions are future work, not current commands.

The [browser explorer](browser-explorer.md) is a separate Dioxus Web package.
Its browser worker reads schema-3 and schema-4 registries and NetCDF artifacts, and
the UI shares declared-cadence rules with native analysis.
