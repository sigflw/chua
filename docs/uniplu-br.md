# UNIPLU-BR

`uniplu-br` retrieves the original **UNIPLU-BR v1.0** publication from
[Zenodo record 18883358](https://zenodo.org/records/18883358). The source is
`Brazilian Unified Rainfall Dataset (1885 - 2025).zip`, containing state/year
archives (`UF_YEAR.zip`), each with `table_info.parquet` and
`table_data.parquet`. This is the original publication, not the downstream
AIRCentre hourly/QC/MySQL derivative.

```sh
chua fetch --source uniplu-br --collection runs/uniplu-collection \
  --downloads runs/uniplu-downloads --start 2020-01-01 --end 2020-12-31
chua import --source uniplu-br --collection runs/uniplu-sample \
  --file tests/fixtures/uniplu-br/AC_1961.zip --start 1961-01-01 --end 1961-12-31
```

Imports accept the outer ZIP, a state/year ZIP, or a directory containing the
two extracted Parquet tables. Downloads stream the full approximately 1.63 GB
publication to disk; date and state filters skip irrelevant outer ZIP members
before extracting or decoding their Parquet tables. No Python runtime, CSV conversion,
or national in-memory table is used. Temporary ZIP members go to `runs/uniplu-br`;
only one selected state/year is extracted at a time. Parquet decodes native row
groups into record batches of at most 4,096 rows, and emits at most 4,096 samples
per block. Individual extracted archive members are limited to 4 GiB.

The CLI and `fetch_with_options` retain the complete release ZIP under the
download directory, with reuse enabled explicitly by `--reuse-downloads`.
`--states`, `--networks` and `--max-cadence-seconds` intersect with explicit
station selections. Selected observations are spooled on disk to detect
conflicting timestamps across row groups before publishing a station. The
default policy reports a rejected station and continues with unaffected ones;
identical duplicate observations are accepted. The older `fetch` and
`import_file` library entry points retain strict, incremental behavior. See
[regional acquisition](regional-acquisition.md) for commands and reports.

`precipitation` (millimetres, statistic `as_published`) reads the native `rain_mm` column. Empty
station selection imports every published gauge; explicit `--stations` selects
native `gauge_code` values. Inclusive date filtering uses the published clock's
calendar date. Bbox, forecast cycles, pressure levels, other variables, and
`--source-timezone` are rejected.

The reader accepts every published network and cadence without a network
allowlist: CEMADEN, ICEA, Telemetria, Hidroweb diário, INMET diário and INMET
subdiário are represented by the native metadata. The product is `gauges`.
Network, cadence and the source clock remain distinct dataset metadata.
IDs keep the native gauge code and readable network/cadence labels, for example
`uniplu-br/network=INMET diário;cadence=1440;utc=-18000;time=local_datetime/82704/precipitation`.
Only delimiters, percent signs and traversal components are escaped reversibly;
the store independently escapes filesystem names.
Station city, state, latitude, longitude and elevation are retained; network,
responsible agency, `time_step` and `UTC` are dataset attributes. The store's
station registry keeps current metadata per provider/gauge code.

The official Parquet `datetime` is a timestamp without timezone. Its integer
encoding is decoded as a **local clock**, preserving the declared unit's
fractional precision; it is not treated as a UTC instant. `table_info.UTC`
contains the station's fixed offset in hours and supplies the single time-basis
authority. No geographical IANA timezone inference, historical daylight-saving
rule, clock shift or daily aggregation is applied. A midnight timestamp at daily
cadence remains a timestamp. `time_step` is descriptive metadata and does not
invent interval bounds or an observation-day definition. Native Parquet date
fields remain calendar dates. If a Parquet timestamp explicitly embeds a
timezone, that declaration is the authority and its labels carry offsets;
station UTC is then descriptive metadata only. Date-only and embedded-zone
inputs accept missing or invalid station UTC declarations; valid ancillary UTC
metadata is retained. Naive timestamps require a valid station UTC offset.
Historical embedded IANA offsets containing seconds are explicitly rejected:
the collection's offset labels cannot represent those offsets without changing
the instant. The original publication's naive fixed-offset clocks are unaffected.

Zero, positive and negative values are retained. Parquet nulls and IEEE NaN
missing measurements become recorded missing values. No additional QC,
physical consistency checks, outlier filtering, resampling or flags are added.
Infinite values cannot be represented by the collection and cause an error.
If a single metadata table gives one gauge code conflicting network/cadence or
timezone definitions, the importer rejects that ambiguity because the original
data table has no network discriminator with which to assign its rows safely.
The full national archive has not been downloaded in validation; the original
small AC/1961 archive and synthetic native Parquet/ZIP archives exercise the
same parser, including network/cadence distinctions and mocked HTTP fetching.
