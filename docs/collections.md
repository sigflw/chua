# Collections

A collection is a directory:

```text
collection/
  registry.sqlite
  .write.lock
  data/
    inmet-automatic/
      rain--A001--2025-01-01T000000Z--2025-01-01T010000Z.nc
```

New collections use registry schema 4:

| Table | Fields and role |
| --- | --- |
| `station` | Provider/code key; name, municipality, region, state, numeric latitude/longitude/elevation and founding date |
| `dataset` | ID, provider, product, station reference, variable, units, statistic, time kind, offset/zone, observation-day boundary/label, relative file stem and optional grid reference |
| `dataset_attribute` | One route-specific named measurement property per row |
| `artifact` | Dataset reference, relative filename, numeric time bounds, original boundary labels and sample count |

Stations are keyed by provider and original text code, preserving leading zeroes.
Dataset discovery uses ordinary indexed provider/product/station/variable columns.
Coordinates and sample arrays remain in NetCDF. No complete dataset definition
is serialized into a registry text column.

A collection with imported [ANA station inspection records](ana-inspection.md)
also contains `ana-inspection.sqlite`. Keep this file alongside
`registry.sqlite` and `data/` when moving or backing up the collection, and
finish active writes before copying it. The inspection file is optional.
Schema 3 and 4 collections can accept an inspection import.
`Collection::ana_inspection` reads a station's records by native source date,
and `Collection::ana_survey_points` reads an individual profile's points.

Each provider and route has one folder under `data/`. The filename combines
the variable, the station code or grid reference, available measurement
qualifiers, and the artifact's native time range. Grid references use the
stored spatial coordinates and grid spacing when declared. Where available,
pressure levels, consistency and forecast cycle distinguish dataset variants.
The registry records an independent logical dataset ID and the actual file
path. Use `chua list --files` to look up paths by ID.

Source time ranges retain fractional precision and offsets. Colons are
removed for filesystem compatibility and date-only labels stay dates.
Unsafe filename characters are percent-escaped. Long names use a shortened
prefix and a deterministic digest. Case-insensitive conflicts use suffixes
such as `--set-2` for a dataset stem and `-2` for a file. Replacement
installs a new file before the registry transaction commits, then removes
superseded files. Files outside the registry are preserved.

## Copy an existing collection to the flat layout

Schema-3 collections still open and accept writes with their original paths.
Create a flat copy in a new directory when ready to switch:

```sh
chua migrate-layout --collection runs/old --destination runs/flat
chua check --collection runs/flat
```

The destination's parent must exist, and the destination must be outside
the source collection. The copy preserves dataset IDs, source metadata,
indexed NetCDF contents and the optional ANA inspection database. It needs
space for a second copy of the indexed files. The source collection remains
usable at its existing path. Schema 1 and 2 still require re-import.

## Inspection and batched publication

`Collection::files(Some(dataset_id))` lists indexed NetCDF paths and native bounds;
`None` selects all datasets. Paths are relative to the collection root.
`Collection::check()` performs read-only registry and artifact validation and
reports missing, inconsistent or unindexed files. `analysis::coverage` streams
native sample/value, missing/zero and interval statistics.

`append_many` durably publishes multiple dataset/block pairs in one transaction,
with the same ordered replacement behavior as sequential `append` calls. It
returns the number of installed files. NetCDF finalization avoids redundant
syncs; each completed file is synced before installation and affected directories
are synced before registry commit. Failed cohorts roll back and remove their
new files, preserving previously committed artifacts. Acquisition coalesces
bounded source blocks before invoking this writer.

## Dataset and block APIs

```rust,no_run
use chua::store::{Collection, Filter, Selection};

# fn main() -> anyhow::Result<()> {
let collection = Collection::open("runs/example-v3")?;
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

`Dataset.station` is `Option<Station>`. A station has typed provider/code
identity, optional names and administrative fields, optional f64 coordinates and
elevation, and an optional founding-date label. For example,
`Station::new("inmet", "A001")` creates an identity with unknown metadata. Source
metadata updates supplied fields in place; omitted fields preserve known values.
Every dataset referring to that station reads its current metadata from the
registry. Standalone NetCDF station metadata is written when each artifact is
produced; later station updates do not rewrite existing sample files. Measurement
properties such as consistency and accumulation start remain dataset attributes.

`Collection::export_csv(dataset_id, &selection, writer)` streams long-form CSV
with time, numeric axis coordinates and value columns. Missing values are blank;
an empty selection still writes the appropriate column header.

A `Block` contains original time labels, named numeric axes and optional f64
values. Shape is `[time, axis_1, axis_2, ...]`; a station series has shape `[time]`.
Grid axes retain coordinate order, including descending latitude. Missing values
are `None`, distinct from valid zero and absent timestamps. Signed and
fractional values are retained. Unsupported nonfinite measurements are rejected.

`Selection` accepts inclusive native time bounds and half-open index ranges
on named numeric axes. For example `axes.insert("latitude".into(), 2..5)` selects
three latitude coordinates. Values and masks are read through native HDF5
hyperslabs. Unknown axes and out-of-range slices fail, including when the selected
time range is empty. `visit` passes one selected artifact window at a time;
`read` combines those blocks in memory.

## Time representation

`Dataset.time_basis` is typed: `OffsetTimestamps`, `LocalDateTime { timezone }`
or `CalendarDate { observation_day }`. Timezones are fixed offsets in seconds
east of UTC or IANA names. The registry stores these as separate columns;
offset-bearing labels cannot also carry a metadata timezone.

`time_label` retains native labels and fractional precision. Offset timestamps
have an i64 `time` coordinate in nanoseconds since the UTC epoch. Local clocks
and dates use a dimensionless `sample` index and retain their time declaration
in metadata; they have no UTC epoch coordinate. Store never resolves local
clocks into instants. Analysis uses [the single `align_time` API](time.md).

Labels must agree with the dataset's time kind and be strictly ascending within
a block. Native local clocks and dates sort by calendar fields; offset timestamps
sort by instant. Timestamp indexes support approximately 1678–2261; calendar
dates use day indexes. Equivalent offset instants share a sample key. Repeated
wall clocks across a DST fallback require source offsets to remain distinct.

`Selection` bounds must have the dataset's native time kind: offsets for
`OffsetTimestamps`, unzoned date-times for `LocalDateTime`, and dates for
`CalendarDate`. There is no inferred timezone for bounds. To select by instants
across time kinds, use offset-bearing `analysis::TimeSelection` bounds with
`align_time`, after reading the native blocks.

## Append and replacement

`Collection::append(&dataset, &block)` appends new source samples. At overlapping
timestamps the incoming value wins, including `None`; samples not returned in
the new block remain. Overlapping files are rewritten and removed after the new
files are registered. There is no history of superseded measurements. Dataset
identity/measurement definitions and spatial axes must agree across appends;
station metadata and descriptive measurement attributes can be updated without
creating a new dataset. Time-interpretation fields (`time_basis`, `interval_start`,
`interval_seconds`, `timestamp_position`) must match, so an append cannot
reinterpret older samples.

Files contain at most 65,536 time labels, targeting roughly one million value
cells per file (a single larger frame stays intact). Appending means adding
files to the dataset, not extending a published NetCDF file in place. A simple
collection lock serializes writers and protects readers while files are replaced.
Array files are installed before a SQLite transaction selects them.

`create` requires a new registry. `open` is read-only; `open_writable` opens an
existing collection. No migration or import of the old observation database is
provided. Schema 1 and 2 registries are also rejected with fresh-collection/re-import
guidance and are left unchanged. Use fresh collections. `scratch/history.sqlite` is never opened by
these APIs.

NetCDF artifacts contain coordinates, f64 values, a validity mask, source labels
and dataset metadata. They are readable independently with NetCDF4 and xarray.
No external Python runtime is required by the Rust application.
