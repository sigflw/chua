# Time declarations and alignment

Acquisition preserves native values and time labels. A dataset has exactly one
`TimeBasis`:

| Kind | Timezone authority | Native label example |
| --- | --- | --- |
| `OffsetTimestamps` | Each timestamp's offset | `2025-01-01T12:15:12.125-03:00` |
| `LocalDateTime { timezone }` | Dataset metadata: fixed offset or IANA zone | `2025-01-01T12:15:12.125` |
| `CalendarDate { observation_day }` | Calendar date; optional complete observation-day metadata | `2025-01-01` |

`Timezone` represents a fixed UTC offset in seconds or a parsed IANA name.
String parsing accepts `UTC`, `Z`, offsets such as `-03:00`, and names such as
`America/Sao_Paulo`. Invalid zones fail. An embedded timestamp offset and a
metadata timezone cannot both be supplied. Labels cannot mix time kinds within
one dataset, and an existing dataset's time declaration cannot change on append.

Provider routes with unzoned clocks require `Request.source_timezone` (CLI
`--source-timezone`). See [provider declarations](providers.md). Acquisition
date filters still use inclusive native calendar dates. Declaring a source zone
does not shift a label or change which source date it belongs to.

NetCDF `time_label` retains native text. Only offset-bearing timestamps have a
UTC epoch `time` coordinate. Local clocks and dates use a dimensionless `sample`
index, with time kind and source timezone in metadata. Complete typed metadata
is also embedded in each artifact; registry time fields have separate columns.

## Analysis API

`chua::analysis::align_time(&dataset, &block, &options)` is the conversion entry
point. Choose a target fixed offset or IANA zone. Output timestamps include
their resulting offsets, and `source_times` retains the native labels.

```rust,no_run
use chua::{
    analysis::{align_time, AlignmentOptions, TimeSelection},
    store::{Collection, Selection},
};

# fn main() -> anyhow::Result<()> {
let collection = Collection::open("runs/example-v3")?;
let dataset = collection.dataset("inmet/automatic/A001/rain")?;
let mut options = AlignmentOptions::new("America/Sao_Paulo".parse()?);
options.selection = TimeSelection {
    start: Some("2024-12-31T21:00:00-03:00".parse()?),
    end: Some("2024-12-31T22:00:00-03:00".parse()?),
};
collection.visit(&dataset.id, &Selection::default(), |native| {
    let aligned = align_time(&dataset, &native, &options)?;
    // Consume aligned.times, aligned.values and aligned.axes together.
    assert_eq!(aligned.times.len(), aligned.source_times.len());
    Ok(())
})?;
# Ok(())
# }
```

Source IANA zones use historical timezone rules from `chrono-tz`. Ambiguous
local clocks during a fallback and nonexistent clocks during a forward jump
fail. There is no choice of an arbitrary DST occurrence; repeated clocks need
explicit source offsets. Target IANA zones may produce different offsets for
different samples.

Alignment preserves sample order, fractional seconds, numeric axes, values and
missing entries. It performs no aggregation, resampling, rounding, filling or
joining. Explicit source intervals are converted with their bounds: IMERG uses
`interval_seconds` plus `timestamp_position`, while forecast accumulations use
`interval_start` and the sample's valid time. Duration is elapsed seconds;
alignment does not turn accumulated quantities into rates or increments.

`TimeSelection` has offset-bearing `DateTime<FixedOffset>` bounds. They are
inclusive for point observations. Interval observations use overlap: an interval
`[start, end)` is selected when `end > query.start` and `start <= query.end`.
Windows with no matching observations return no samples; inverted bounds fail. Native
store `Selection` bounds must match their dataset's native kind; an offset bound
cannot silently select a local clock or calendar date. For bounded-memory
alignment, use `Collection::visit` and align each native block as above.

## Calendar observations

A date alone does not identify midnight or any other instant. Alignment requires
an `ObservationDay` with all three fields:

```rust
use chua::store::{DayLabel, ObservationDay};
let day = ObservationDay {
    timezone: "America/Sao_Paulo".parse().unwrap(),
    start: "07:00:00".parse().unwrap(),
    label: DayLabel::EndDate,
};
```

`StartDate` labels the date on which the observation day begins; `EndDate`
labels the following boundary's date. In this example, label `2025-01-02` means
the interval from January 1 at 07:00 to January 2 at 07:00 in the declared zone.
The boundary and label convention must come from the source's documented
meaning or the caller's explicit interpretation.

Store can retain this complete declaration in `TimeBasis::CalendarDate`.
Otherwise the analysis caller supplies `AlignmentOptions.observation_day`.
It cannot override a declaration already stored in the dataset. An extra zone
alone is insufficient. Current conventional ANA date-only imports leave the day
undefined and require the analysis caller to supply it.

Each boundary resolves independently on its own calendar date. A day crossing
DST may last 23 or 25 hours; an ambiguous or nonexistent boundary fails.
`AlignedTime::CalendarDay` returns the interval, preserving the original date in
`source_times`. It does not invent an observation instant or redistribute the
measurement across hours.

These are library APIs. The CLI continues to export and summarize native time
selections; it does not currently expose an alignment command. Registry schema 3
requires a fresh collection and re-import of earlier schema 1/2 data.
