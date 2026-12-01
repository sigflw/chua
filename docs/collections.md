# Collections

A collection is a directory:

```text
collection/
  registry.sqlite
  .write.lock
  data/
    <readable-dataset-label>-<unique-suffix>.nc
```

The registry indexes dataset definitions, current artifact filenames, sample
counts and time bounds. It stores no observation values, local overrides,
checksums, request records or historical revisions. Dataset metadata describes
provider/product, station if applicable, variable, units, statistic, time basis,
and useful structural attributes such as station coordinates or measurement
method. Provider/product/station/variable fields have an index for discovery.

## Dataset and block APIs

```rust,no_run
use chua::store::{Collection, Filter, Selection};

# fn main() -> anyhow::Result<()> {
let collection = Collection::open("runs/example")?;
let datasets = collection.find(&Filter {
    provider: Some("inmet"),
    station: Some("A001"),
    variable: Some("rain"),
    ..Default::default()
})?;
let data = collection.read(&datasets[0].dataset.id, &Selection {
    start: Some("2025-01-01T01:00:00Z".into()),
    ..Default::default()
})?;
assert_eq!(data.shape(), vec![1]);
# Ok(())
# }
```

A `Block` contains original time labels, named numeric axes and optional f64
values. Shape is `[time, axis_1, axis_2, ...]`; a station series has shape `[time]`.
Grid axes retain coordinate order, including descending latitude. Missing values
are `None`, distinct from valid zero and absent timestamps. Signed and
fractional values are retained. Unsupported nonfinite measurements are rejected.

`Selection` accepts inclusive source timestamp bounds and half-open index ranges
on named numeric axes. For example `axes.insert("latitude".into(), 2..5)` selects
three latitude coordinates. Values and masks are read through native HDF5
hyperslabs. Unknown axes and out-of-range slices fail, including when the selected
time range is empty. `visit` passes one selected artifact window at a time;
`read` combines those blocks in memory.

## Time representation

`time_label` retains source date-only, wall-time or offset-bearing text, including
fractional seconds. There is no chosen destination timezone and no automatic
aggregation or resampling. The numerical `time` coordinate is signed i64
nanoseconds since 1970-01-01: an offset-bearing timestamp identifies its original
instant; an unzoned label encodes its source wall-clock fields without assigning
a timezone. The dataset's `time_basis` records how its source is interpreted.
Unzoned data from different time bases must not be implicitly aligned.

Labels must be parseable ISO dates or timestamps and strictly ascending within a
block by their numeric key. The supported nanosecond coordinate range is
approximately 1678–2261. Equivalent offset-bearing instants have the same sample
key. Changing an offset without changing a clock label identifies a different
instant. Bounds for known-offset series should include an offset; date-only or
unzoned bounds use their own calendar fields.

## Append and replacement

`Collection::append(&dataset, &block)` appends new source samples. At overlapping
timestamps the incoming value wins, including `None`; samples not returned in
the new block remain. Overlapping files are rewritten and removed after the new
files are registered. There is no history of superseded measurements. Dataset
identity/measurement definitions and spatial axes must agree across appends;
source metadata attributes can be updated without creating a new dataset.

Files contain at most 65,536 time labels, targeting roughly one million value
cells per file (a single larger frame stays intact). Appending means adding
files to the dataset, not extending a published NetCDF file in place. A simple
collection lock serializes writers and protects readers while files are replaced.
Array files are installed before a SQLite transaction selects them.

`create` requires a new registry. `open` is read-only; `open_writable` opens an
existing collection. No migration or import of the old observation database is
provided. Use fresh collections. `scratch/history.sqlite` is never opened by
these APIs.

NetCDF artifacts contain coordinates, f64 values, a validity mask, source labels
and dataset metadata. They are readable independently with NetCDF4 and xarray.
No external Python runtime is required by the Rust application.
