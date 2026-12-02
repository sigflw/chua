# Future work: remove C dependencies

Status: proposed follow-up, not implemented. The single-package architecture
retains the existing dependency versions, features and backends. CHUA currently
requires native C dependencies; Rust APIs and the absence of a Python runtime do
not make the dependency graph pure Rust.

## Current dependency chains

This inventory describes the locked dependency graph at the module consolidation.
It covers third-party C/C++ libraries, rather than ordinary operating-system
interfaces used by Rust's standard library.

| Area | Dependency chain and use |
| --- | --- |
| SQLite | `rusqlite` -> `libsqlite3-sys` with bundled SQLite; used by the collection registry and CAMELS-BR GeoPackage metadata reads. |
| Blosc | `zarrs` -> `blosc-src`; native builds enable C/C++ Blosc, LZ4 (`lz4-sys`), Snappy (`snappy_src`), zlib and Zstandard. Zarr inputs serve PARDIG and ERA5 Icechunk. |
| Zstandard | `parquet` and `zarrs` -> `zstd 0.13`; `icechunk` and `icechunk-format` -> `zstd 0.14`; both currently reach `zstd-sys` and its C backend. Parquet reads UNIPLU-BR provider tables. |
| zlib | `zarrs` has an unconditional `libz-sys` build dependency; Blosc also enables `libz-sys`. Other Deflate users already select Rust implementations. |
| Authentication and TLS | `ring` is used directly for ANA token signing/randomness and transitively by TLS. Cloud storage and TLS also enable `aws-lc-rs` -> `aws-lc-sys`. Both crypto backends include native code. |

The selected `rust-hdf5` dependency already implements NetCDF-4/HDF5 access in
Rust; replacing it is not part of this proposed work. Recheck the full graph
before implementation, including build and test dependencies:

```sh
cargo tree --locked --edges normal,build --invert cc
cargo tree --locked --edges normal,build,dev
```

## Possible follow-up work

- Evaluate released dependency upgrades and Rust backend features before
  considering upstream changes. Parquet and matching Arrow versions may need
  to move together to use a Rust-capable Zstandard backend.
- Propose optional native Rust codec backends upstream in `zarrs`. Related WASM
  work was tracked in [issue #242](https://github.com/zarrs/zarrs/issues/242) and
  merged in [PR #369](https://github.com/zarrs/zarrs/pull/369). The newer
  [PR #497](https://github.com/zarrs/zarrs/pull/497) upgrades `blusc` to 0.0.7,
  including Rust Zstandard internally. These changes do not by themselves
  provide a C-free native `zarrs` configuration.
- Evaluate a Rust SQLite engine against the existing schema, SQL queries,
  transactions, read-only access and GeoPackage inputs.
- Replace direct native crypto use and configure Rust TLS and cloud-signing
  backends throughout the graph, including storage adapters.

No replacement libraries or backend design have been selected. Do not vendor
dependencies. Prefer released fixes or merged upstream commits over maintaining
forks; any contribution would require separate implementation and review.

## Acceptance criteria for the follow-up

Preserve all current providers, supported input formats, public module APIs,
schema-3 SQLite collections and NetCDF artifacts. Retain exact time labels,
missing values and bounded array reads. Verify existing collections and retained
provider fixtures, plus codec interoperability and authentication behavior.
Audit the resolved graph and demonstrate a clean build without compiling or
linking third-party C/C++ libraries before claiming pure Rust support.
