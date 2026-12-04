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

## Temporal normalization

Normalization is an explicit analysis operation over acquired data. It does not
change native measurements, collection files or acquisition behavior. The same
implementation handles scalar station series and grids with numeric axes.

`normalize_time(&dataset, &block, &options)` returns an owned `NormalizedBlock`.
For a collection, `visit_normalized` emits bounded blocks without collecting the
whole result. Both use `TemporalOptions` and the existing `align_time` conversion.

```rust,no_run
use chua::{
    analysis::{visit_normalized, TemporalMethod, TemporalOptions, TimeInterval},
    store::{Collection, Selection},
};
# fn main() -> anyhow::Result<()> {
let collection = Collection::open("runs/example-v3")?;
let mut options = TemporalOptions::new(
    TimeInterval {
        start: "2025-01-01T00:00:00Z".parse()?,
        end: "2025-01-01T03:00:00Z".parse()?,
    },
    TemporalMethod::Sum,
);
options.target_timezone = "America/Sao_Paulo".parse()?;
visit_normalized(
    &collection,
    &["inmet/automatic/A001/rain".into()],
    &Selection::default(),
    &options,
    |normalized| {
        // Values are time-major, followed by normalized.axes.
        // Each interval has an explicit start and end with timezone offsets.
        assert_eq!(normalized.intervals.len(), 1);
        Ok(())
    },
)?;
# Ok(())
# }
```

`TemporalOptions::new` defaults to one-hour steps, UTC output and source units.
Choose `step`, `target_timezone` and optional `output_units` as needed. The output
window must contain a positive whole number of steps. Steps are fixed elapsed
durations: a one-day step is 86,400 seconds. Output intervals are anchored at the
requested start and labelled by their ends. Timezone conversion preserves
repeated local hours through explicit offsets. Date-only observations reuse
`observation_day` and its actual 23-, 24- or 25-hour source bounds.

| Method | Calculation |
| --- | --- |
| `Sum` | Add point increments within `(bin_start, bin_end]`. Declared interval totals are distributed in proportion to elapsed overlap, assuming uniform distribution within each source interval. |
| `Mean` | Arithmetic mean of point samples within `(bin_start, bin_end]`; duration-weighted mean of declared interval means. |
| `Integrate` | Integrate declared mean rates over their intervals. Instantaneous rates use forward constant holding, capped at the selected source step or the next sample, whichever comes first. |
| `Deaccumulate` | Difference cumulative readings sharing an accumulation origin, then distribute interval increments uniformly into target bins. |

**Partial bins use available contributions.** Missing cells do not contribute.
A bin with no valid contribution is missing; a valid zero remains zero. For
example, one available half-hour at 2 mm/hour contributes 1 mm to its output
hour. Means use only available samples or durations. These results do not assert
that every output bin has complete source coverage.

Normalization reads `interval_start`, `interval_seconds` and `timestamp_position`
when declared. For undeclared interval totals or means, set `source_step`; source
labels default to interval ends, with `timestamp_position` available to select
starts. An explicit position can use declared cadence when no source step was
supplied. Options cannot contradict existing interval bounds.

For rate integration, `statistic = "mean"` denotes interval-mean rates. Without
declared bounds, their duration comes from `source_step` or declared cadence;
normalization fails if neither is available. Labels default to interval ends,
and `timestamp_position` can select starts.

Instantaneous-rate integration is specifically the forward-hold approximation,
not a claim that the provider supplied interval accumulations. It uses
`source_step` or declared cadence and does not hold values across longer gaps.
PARDIG's declared 900-second cadence therefore supports the selected integration:
0.001, 0.002, 0.003 and 0.004 m/hour over four successive quarters produce
2.5 mm. An optional timestamp position for this method must be `Start`.

Deaccumulation requires cumulative `accumulation` fields with `interval_start`.
A reading at the origin supplies the baseline, including a nonzero or missing
baseline; that zero-duration reading produces no output interval. If the first
reading is after its declared origin, its value is the accumulated amount over
that first interval, equivalent to a zero origin baseline. A missing operand
makes its difference missing. Negative differences remain signed; there is no
clipping, counter-reset inference or QC.

Related forecast dataset IDs may be selected together when they describe the
same variable, units, axes, station identity, cycle and scientific metadata.
Different accumulation origins are differenced separately. Their resulting
intervals must not overlap; select the intended fields when both cumulative and
rolling alternatives are available. Unrelated series, cycles and mixed point /
interval support cannot be combined in one normalization call.
At a shared native timestamp, end-labelled intervals precede start-labelled
intervals regardless of dataset argument order.

Unit conversions cover precipitation metres and kg/m² to millimetres (the latter
uses liquid-water equivalence). Rate integration accepts m/hour, mm/hour and
m/second or mm/second spellings used by these sources, and returns the associated
depth unit. Other reductions preserve source units. Unsupported conversions fail;
scalar means do not implement circular wind-direction or vector averaging.

The collection visitor accepts spatial `Selection.axes`; its time selection comes
from `TemporalOptions.window`. It reads adjacent source context for interval
support and cumulative predecessors, buffers bounded time slices across active
source streams, and carries unfinished bins across artifacts. Callback code runs
under a shared collection read lease and must not write to that same collection.

### CLI

```sh
chua normalize --collection runs/example-v3 \
  --dataset inmet/automatic/A001/rain --method sum \
  --start 2025-01-01T00:00:00Z --end 2025-01-01T03:00:00Z \
  --step 1h --timezone America/Sao_Paulo --output runs/hourly.csv
```

`--method` is `sum`, `mean`, `integrate` or `deaccumulate`. Repeat `--dataset` for
related forecast fragments; dataset IDs containing commas remain one argument.
Fixed durations accept positive integer `s`, `m`, `h` or `d` suffixes.
`--units mm`, `--source-step 15m`, `--timestamp-position start|end`, and existing
`--axis latitude=2:5` selections expose the library options. Date-only sources can
use all three `--observation-day-timezone`, `--observation-day-start` and
`--observation-day-label start|end` options when their day is undeclared.

Output is long-form CSV: `time_start,time_end,<axis coordinates>,value,units`.
Axis names that collide with `time_start`, `time_end`, `value` or `units` are
rejected before the CSV header is written. Missing values are blank.
Omit `--output` to stream to stdout. File destinations
must be outside the source collection; an existing destination is preserved and
a new file appears only after successful normalization. An error can leave a
partial stdout stream, with a nonzero exit status.

`TemporalNormalizer` provides the same normalization checks incrementally over
caller-owned native fragments, without a collection or a persistence authority.
Push one logical series in chronological order, then call `finish` to emit the
remaining bins. Incompatible units, grid axes, cycle or scientific metadata,
duplicate points, and overlapping intervals fail.

`TemporalOptions.require_complete_intervals` masks an output cell unless valid
source support spans its full interval. This makes a missing IMERG half-hour
contribution mask the corresponding hourly cell. It does not prove the presence
of all requested source identities: the caller must still qualify complete
acquisition coverage. `truncate_points_to_minute` applies an explicit minute-label
convention only when assigning point samples to bins; source labels and values
remain unchanged. The defaults retain partial-bin and original-time behavior.

`allow_repeated_points` permits equal instants across independently validated
point blocks when the caller intentionally supplies multiple observations with
the same timestamp precision. Each contributes its own Sum/Mean weight. It does
not relax native block uniqueness or provider conflict checks. The default still
rejects repeated points; no timestamps are invented to separate readings.
