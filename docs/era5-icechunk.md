# ERA5 Icechunk acquisition

`era5-icechunk` reads historical **ERA5**, including surface and pressure-level
fields, from the public [Earthmover ERA5 AWS dataset](https://registry.opendata.aws/earthmover-era5/).
This is separate from the `ecmwf` IFS forecast route. The reader opens
`s3://earthmover-icechunk-era5/icechunkV2` anonymously in `us-east-1` at the
readonly `main` branch. No AWS credentials or Python runtime are required.

The spatial layouts are `/single/spatial` and `/pressure/spatial`. Acquisition
maps supported native array names to canonical variable codes. For example,
`t2m` and pressure-level `t` become `temperature_air`, `skt` becomes
`temperature_surface`, `tp` becomes `precipitation`, and `q` becomes
`humidity_specific`. Select by canonical code. Omitting `--variables` reads
available fields in the supported catalog. Surface and pressure-level fields
keep distinct dataset IDs and native axes.

```sh
cargo run -- init --collection runs/era5
cargo run -- fetch --source era5-icechunk \
  --variables temperature_air,precipitation,humidity_specific --pressure-levels 1000,850,500 \
  --bbox=-49,-26,-48,-25 --start 2000-01-01 --end 2000-01-02 \
  --collection runs/era5
```

A bounding box is required. It selects published grid centers inclusively;
longitude comparisons accept the command's usual -180..180 bounds while stored
longitude coordinates retain the source's 0..360 convention. Crossing the
antimeridian requires separate bounding boxes. Latitude order and the numeric
pressure coordinate, its units, and its order are preserved. Pressure selection
is expressed in hPa; omitting `--pressure-levels` selects all published levels.
Only query comparisons are converted when a coordinate is expressed in Pa.
Unavailable requested pressure levels and variable names fail.

Native values and units are retained. CF packed values, if supplied, are decoded
with their published `scale_factor` and `add_offset`; missing markers remain
missing, and negative measurements are retained. There is no precipitation
aggregation or accumulated-to-rate conversion. ERA5 time is UTC: CF epoch/time
units and calendar are retained as dataset attributes and emitted labels carry
an explicit `Z` offset. An extra `--source-timezone`, forecast `--cycle`, or
station selection is rejected.

Provider identity is `era5-icechunk`; products are `single-spatial` and
`pressure-spatial`. Dataset IDs include the route, spatial group, variable,
bounding box, and pressure selection, so distinct crops and selections remain
separate datasets.

A retained local Icechunk repository with the same group layout and a `main`
branch can be imported through the same reader:

```sh
cargo run -- import --source era5-icechunk --file runs/local-era5.icechunk \
  --variables temperature_air --pressure-levels 500 \
  --bbox=-49,-26,-48,-25 --start 2000-01-01 --end 2000-01-02 \
  --collection runs/era5
```

The native Rust reader uses Zarr codecs including PCodec, Blosc, and Zstandard.
For regular chunks it reads selected times in the same chunk together when the
decoded chunk and selected time slab fit the memory budget. Larger slabs use
individual frame reads. The CLI combines frames into bounded NetCDF blocks
before publication. The reader limits each selected source spatial/level
window to 16 million cells. Larger windows require a smaller bounding box or
fewer levels. Coordinate arrays are read in full; source chunks are decoded as
needed, and source compression can require a full global field even for a tiny
crop. If a later source read fails, the bulk failure message identifies the datasets
and time bounds of blocks already published. Rerunning the
same request replaces matching samples; no download checkpoint is persisted.

Local tests exercise both group layouts and the shared reader's dimension
permutation, scalar datetime64 time, exact integer CF time, missing values,
packing, crop, and pressure selection. An optional live check decodes the first
`t2m` and 500 hPa `t` frames from the public repository:

```sh
cargo test --lib live_first_surface_and_pressure_frames \
  -- --ignored --nocapture
```
