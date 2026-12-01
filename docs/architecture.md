# Architecture

The workspace separates provider acquisition, canonical storage, analysis and
export. A thin CLI and the root `chua` library compose the four crates.

| Crate | Owns |
| --- | --- |
| `chua-store` | Dataset definitions, registry, NetCDF encoding, current-value append/replacement and window reads |
| `chua-acquisition` | Provider clients, source catalogs, parsers, request windows and acquisition into a collection |
| `chua-analysis` | Streaming count/missing/minimum/maximum/mean over explicit dataset selections |
| `chua-export` | Streaming long-form CSV export of explicit selections |

Acquisition, analysis and export depend on store; store depends on none of them.
The root library exposes each crate. Clients such as `mgb-ops` can use these
interfaces without invoking the CLI. The `mgb-ops` integration itself is still
consumer work; its model-specific and operational storage has not moved here.

## Storage boundary

The extracted parts of `mgb-ops` are the NetCDF dimension-scale encoding, station
and grid data patterns, and provider-specific transport/parsing. The shared
store does not include model mini-basins, forcing/results, station offsets,
local replacements, QC flags, recipes, run caches, input sets or assistant state.
Its registry is independent of observations and supports station series and
numeric multidimensional grids through the same dataset/block interface.

NetCDF values are row-major with time first and zero or more named numeric axes.
Original source time labels accompany the numeric time coordinate. Store uses
`rust-hdf5` for NetCDF-4/HDF5 writing and native hyperslab reads. Its encoding
uses NetCDF dimension scales adapted from `mgb-ops`; it does not import that
application's broader private store framework.

## Acquisition and access

Provider parsers produce `Batch { dataset, block }`. Native measurements are
retained without hourly aggregation, level rounding, forecast deaccumulation,
negative-value clipping or conversion into an operation timezone. See
[provider details](providers.md) for the source-specific representation.

`Collection::append` writes bounded NetCDF files. Existing source timestamps
are replaced when explicitly returned again; other samples remain. Only current
data is cataloged. There is no checksum, provenance, request history, revision
history or local editing layer. Downloads are temporary files in a caller-chosen
directory, with the CLI defaulting to `runs/downloads`.

`Collection::find` filters structural metadata. `visit` reads selected time
ranges and numeric-axis index windows, passing each artifact window to a
callback. `read` collects those windows for callers wanting an owned block.
Analysis and CSV export use `visit`, so they do not load a whole collection.

The CLI accepts source dates rather than a database timezone. Incremental CLI
retrieval resumes from stored samples and rereads the boundary day; it does not
record successful empty requests. Conversion, resampling and multi-source time
alignment are explicit downstream operations and are not implemented here.

See [collection layout and APIs](collections.md). Additional exporters and
analytical functions are future work, not current commands.
