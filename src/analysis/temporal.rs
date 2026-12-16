//! Explicit fixed-step views of native observations; acquisition stays unchanged.
use super::{AlignedTime, AlignmentOptions, TimeInterval, align_time, declared_cadence};
use crate::store::{Axis, Block, Collection, Dataset, ObservationDay, Selection, Timezone};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Duration, FixedOffset, Timelike};
use std::{
    collections::{BTreeMap, HashSet},
    io::Write,
    str::FromStr,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemporalMethod {
    Sum,
    Mean,
    Integrate,
    Deaccumulate,
}
impl FromStr for TemporalMethod {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "sum" => Ok(Self::Sum),
            "mean" => Ok(Self::Mean),
            "integrate" => Ok(Self::Integrate),
            "deaccumulate" => Ok(Self::Deaccumulate),
            _ => Err("method must be sum, mean, integrate or deaccumulate".into()),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimestampPosition {
    Start,
    End,
}
impl FromStr for TimestampPosition {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "start" => Ok(Self::Start),
            "end" => Ok(Self::End),
            _ => Err("timestamp position must be start or end".into()),
        }
    }
}
#[derive(Clone, Debug)]
pub struct TemporalOptions {
    /// Bounds of output intervals; bins start at window.start and end at window.end.
    pub window: TimeInterval,
    pub step: Duration,
    pub target_timezone: Timezone,
    pub method: TemporalMethod,
    pub output_units: Option<String>,
    /// Explicit support for undeclared intervals or the forward hold of a rate.
    pub source_step: Option<Duration>,
    pub timestamp_position: Option<TimestampPosition>,
    pub observation_day: Option<ObservationDay>,
    /// Require usable interval support over the full output cell interval.
    pub require_complete_intervals: bool,
    /// Apply the caller's minute-label convention only when assigning point bins.
    /// Original timestamps still determine ordering and remain in native data.
    pub truncate_points_to_minute: bool,
    /// Permit independently validated point blocks to contribute at equal instants.
    /// Each block must still have unique native labels.
    pub allow_repeated_points: bool,
}
impl TemporalOptions {
    pub fn new(window: TimeInterval, method: TemporalMethod) -> Self {
        Self {
            window,
            method,
            step: Duration::hours(1),
            target_timezone: Timezone::FixedOffset(0),
            output_units: None,
            source_step: None,
            timestamp_position: None,
            observation_day: None,
            require_complete_intervals: false,
            truncate_points_to_minute: false,
            allow_repeated_points: false,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedBlock {
    pub intervals: Vec<TimeInterval>,
    pub axes: Vec<Axis>,
    pub units: String,
    pub statistic: String,
    /// Time-major, then the original numeric axes. None means no usable contribution.
    pub values: Vec<Option<f64>>,
}
impl NormalizedBlock {
    pub fn write_csv(&self, writer: &mut csv::Writer<impl Write>) -> Result<()> {
        let frame: usize = self.axes.iter().map(|a| a.values.len()).product();
        ensure!(
            self.intervals.len().checked_mul(frame) == Some(self.values.len()),
            "normalized values do not match interval/axis shape"
        );
        for (i, value) in self.values.iter().enumerate() {
            let interval = &self.intervals[i / frame];
            let mut row = vec![interval.start.to_rfc3339(), interval.end.to_rfc3339()];
            let mut cell = i % frame;
            let mut coordinates = vec![0; self.axes.len()];
            for (j, axis) in self.axes.iter().enumerate().rev() {
                coordinates[j] = cell % axis.values.len();
                cell /= axis.values.len();
            }
            row.extend(
                self.axes
                    .iter()
                    .zip(coordinates)
                    .map(|(a, j)| a.values[j].to_string()),
            );
            row.push(value.map(|v| v.to_string()).unwrap_or_default());
            row.push(self.units.clone());
            writer.write_record(row)?;
        }
        Ok(())
    }
}

fn nanos(duration: Duration) -> Result<i64> {
    duration
        .num_nanoseconds()
        .context("temporal interval exceeds supported elapsed range")
}
fn elapsed(start: DateTime<FixedOffset>, end: DateTime<FixedOffset>) -> Result<i64> {
    nanos(end.signed_duration_since(start))
}
fn in_zone(at: DateTime<FixedOffset>, zone: &Timezone) -> Result<DateTime<FixedOffset>> {
    Ok(match zone {
        Timezone::FixedOffset(offset) => {
            at.with_timezone(&FixedOffset::east_opt(*offset).context("invalid target offset")?)
        }
        Timezone::Iana(zone) => at.with_timezone(zone).fixed_offset(),
    })
}
fn rate_unit(unit: &str) -> Option<(&'static str, f64)> {
    match unit {
        "m/h" | "m h**-1" | "m h^-1" | "m h-1" => Some(("m", 3600.)),
        "mm/h" | "mm/hr" | "mm h**-1" | "mm h^-1" | "mm h-1" => Some(("mm", 3600.)),
        "m/s" => Some(("m", 1.)),
        "mm/s" => Some(("mm", 1.)),
        _ => None,
    }
}
fn conversion(dataset: &Dataset, options: &TemporalOptions) -> Result<(String, f64)> {
    let (unit, time_scale) = if options.method == TemporalMethod::Integrate {
        let (unit, seconds) = rate_unit(&dataset.units)
            .with_context(|| format!("unsupported rate unit {:?}", dataset.units))?;
        (unit, 1. / seconds)
    } else {
        (dataset.units.as_str(), 1.)
    };
    let output = options.output_units.as_deref().unwrap_or(unit);
    let scale = if unit == output {
        1.
    } else if matches!(
        dataset.variable.as_str(),
        "precipitation"
            | "precipitation_rate"
            | "precipitation_convective"
            | "precipitation_large_scale"
    ) {
        match (unit, output) {
            ("m", "mm") => 1000.,
            ("mm", "m") => 0.001,
            ("kg m^-2" | "kg m-2" | "kg/m2", "mm") => 1.,
            ("kg m^-2" | "kg m-2" | "kg/m2", "m") => 0.001,
            _ => bail!("unsupported units conversion {unit:?} to {output:?}"),
        }
    } else {
        bail!("unsupported units conversion {unit:?} to {output:?}")
    };
    Ok((output.into(), scale * time_scale))
}

struct Previous {
    at: DateTime<FixedOffset>,
    values: Vec<Option<f64>>,
}
struct HeldRate {
    at: DateTime<FixedOffset>,
    step: Duration,
    values: Vec<Option<f64>>,
}
struct Engine<'a> {
    options: &'a TemporalOptions,
    source: Dataset,
    axes: Vec<Axis>,
    units: String,
    scale: f64,
    step_ns: i64,
    count: usize,
    bin: usize,
    sums: Vec<f64>,
    weights: Vec<f64>,
    covered_ns: Vec<f64>,
    previous_point: Option<DateTime<FixedOffset>>,
    previous_end: Option<DateTime<FixedOffset>>,
    previous: BTreeMap<i64, Previous>,
    support: Option<bool>,
    held: Option<HeldRate>,
}
impl<'a> Engine<'a> {
    fn new(dataset: &Dataset, axes: &[Axis], options: &'a TemporalOptions) -> Result<Self> {
        options.target_timezone.validate()?;
        let step_ns = nanos(options.step)?;
        let length = elapsed(options.window.start, options.window.end)?;
        ensure!(
            step_ns > 0 && length > 0 && length % step_ns == 0,
            "output window must contain a positive whole number of target steps"
        );
        if let Some(step) = options.source_step {
            ensure!(step > Duration::zero(), "source step must be positive");
        }
        let frame = axes.iter().try_fold(1usize, |n, a| {
            n.checked_mul(a.values.len()).context("grid size overflow")
        })?;
        let (units, scale) = conversion(dataset, options)?;
        Ok(Self {
            options,
            source: dataset.clone(),
            axes: axes.to_vec(),
            units,
            scale,
            step_ns,
            count: usize::try_from(length / step_ns)?,
            bin: 0,
            sums: vec![0.; frame],
            weights: vec![0.; frame],
            covered_ns: vec![0.; frame],
            previous_point: None,
            previous_end: None,
            previous: BTreeMap::new(),
            support: None,
            held: None,
        })
    }
    fn compatible(&self, d: &Dataset, axes: &[Axis]) -> Result<()> {
        let a = &self.source;
        ensure!(
            d.provider == a.provider
                && d.product == a.product
                && d.variable == a.variable
                && d.units == a.units
                && d.statistic == a.statistic
                && d.time_basis == a.time_basis
                && d.station.as_ref().map(|s| (&s.provider, &s.code))
                    == a.station.as_ref().map(|s| (&s.provider, &s.code))
                && d.attributes.get("cycle") == a.attributes.get("cycle")
                && axes == self.axes,
            "normalization requires one logical series with matching units, cycle and axes"
        );
        fn identity(d: &Dataset) -> BTreeMap<&String, &String> {
            d.attributes
                .iter()
                .filter(|(k, _)| {
                    !matches!(
                        k.as_str(),
                        "interval_start"
                            | "interval_seconds"
                            | "timestamp_position"
                            | "cadence_seconds"
                            | "time_step"
                    )
                })
                .collect::<BTreeMap<_, _>>()
        }
        ensure!(
            identity(d) == identity(a),
            "related datasets have different scientific metadata"
        );
        Ok(())
    }
    fn emit(&mut self, emit: &mut impl FnMut(NormalizedBlock) -> Result<()>) -> Result<()> {
        let start = self
            .options
            .window
            .start
            .checked_add_signed(Duration::nanoseconds(
                i64::try_from(self.bin)?
                    .checked_mul(self.step_ns)
                    .context("target time overflow")?,
            ))
            .context("target time overflow")?;
        let end = start
            .checked_add_signed(self.options.step)
            .context("target time overflow")?;
        let values = self
            .sums
            .iter()
            .zip(&self.weights)
            .zip(&self.covered_ns)
            .map(|((sum, weight), covered)| {
                if *weight > 0.
                    && (!self.options.require_complete_intervals || *covered >= self.step_ns as f64)
                {
                    Some(if self.options.method == TemporalMethod::Mean {
                        sum / weight
                    } else {
                        *sum
                    })
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        ensure!(
            values.iter().flatten().all(|v| v.is_finite()),
            "normalization numeric overflow"
        );
        emit(NormalizedBlock {
            intervals: vec![TimeInterval {
                start: in_zone(start, &self.options.target_timezone)?,
                end: in_zone(end, &self.options.target_timezone)?,
            }],
            axes: self.axes.clone(),
            units: self.units.clone(),
            statistic: if self.options.method == TemporalMethod::Mean {
                "mean"
            } else {
                "total"
            }
            .into(),
            values,
        })?;
        self.sums.fill(0.);
        self.weights.fill(0.);
        self.covered_ns.fill(0.);
        self.bin += 1;
        Ok(())
    }
    fn advance(
        &mut self,
        target: usize,
        emit: &mut impl FnMut(NormalizedBlock) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            target >= self.bin,
            "source contribution reaches an already emitted bin"
        );
        while self.bin < target.min(self.count) {
            self.emit(emit)?;
        }
        Ok(())
    }
    fn point(
        &mut self,
        at: DateTime<FixedOffset>,
        values: &[Option<f64>],
        emit: &mut impl FnMut(NormalizedBlock) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            self.previous_point
                .is_none_or(|p| at > p || self.options.allow_repeated_points && at == p),
            "duplicate or unordered source point"
        );
        self.previous_point = Some(at);
        ensure!(
            !self.options.require_complete_intervals,
            "complete interval support cannot be inferred from point samples"
        );
        let at = if self.options.truncate_points_to_minute {
            at.with_second(0).unwrap().with_nanosecond(0).unwrap()
        } else {
            at
        };
        if at <= self.options.window.start || at > self.options.window.end {
            return Ok(());
        }
        let offset = elapsed(self.options.window.start, at)?;
        let target = usize::try_from((offset - 1) / self.step_ns)?;
        self.advance(target, emit)?;
        for (i, v) in values.iter().enumerate() {
            if let Some(v) = v {
                self.sums[i] += v * self.scale;
                self.weights[i] += 1.;
            }
        }
        Ok(())
    }
    fn segment(
        &mut self,
        start: DateTime<FixedOffset>,
        end: DateTime<FixedOffset>,
        values: &[Option<f64>],
        rate: bool,
        emit: &mut impl FnMut(NormalizedBlock) -> Result<()>,
    ) -> Result<()> {
        ensure!(start < end, "source interval must have positive duration");
        ensure!(
            self.previous_end.is_none_or(|p| start >= p),
            "overlapping source intervals; select nonoverlapping fields"
        );
        self.previous_end = Some(end);
        let total_ns = elapsed(start, end)? as f64;
        let a = start.max(self.options.window.start);
        let b = end.min(self.options.window.end);
        if a >= b {
            return Ok(());
        }
        let mut offset = elapsed(self.options.window.start, a)?;
        let stop = elapsed(self.options.window.start, b)?;
        while offset < stop {
            let target = usize::try_from(offset / self.step_ns)?;
            self.advance(target, emit)?;
            let until = stop.min((target as i64 + 1) * self.step_ns);
            let overlap = (until - offset) as f64;
            let weight = if self.options.method == TemporalMethod::Mean {
                overlap
            } else if rate {
                overlap / 1e9
            } else {
                overlap / total_ns
            };
            for (i, v) in values.iter().enumerate() {
                if let Some(v) = v {
                    self.sums[i] += v * self.scale * weight;
                    self.weights[i] += weight;
                    self.covered_ns[i] += overlap;
                }
            }
            offset = until;
        }
        Ok(())
    }
    fn consume(
        &mut self,
        d: &Dataset,
        block: &Block,
        emit: &mut impl FnMut(NormalizedBlock) -> Result<()>,
    ) -> Result<()> {
        self.compatible(d, &block.axes)?;
        let mut declared = d.clone();
        let needs_interval = match self.options.method {
            TemporalMethod::Sum | TemporalMethod::Mean => {
                self.options.timestamp_position.is_some() || self.options.source_step.is_some()
            }
            TemporalMethod::Integrate => d.statistic == "mean",
            TemporalMethod::Deaccumulate => false,
        };
        if needs_interval
            && !declared.attributes.contains_key("interval_start")
            && !declared.attributes.contains_key("interval_seconds")
        {
            let position = self
                .options
                .timestamp_position
                .unwrap_or(TimestampPosition::End);
            let step = self
                .options
                .source_step
                .or_else(|| declared_cadence(d).map(|s| Duration::seconds(i64::from(s))))
                .context("source interval needs source-step or declared cadence")?;
            ensure!(
                step.num_seconds() > 0 && step == Duration::seconds(step.num_seconds()),
                "declared interval step must be whole seconds"
            );
            declared
                .attributes
                .insert("interval_seconds".into(), step.num_seconds().to_string());
            declared.attributes.insert(
                "timestamp_position".into(),
                match position {
                    TimestampPosition::Start => "interval_start",
                    TimestampPosition::End => "interval_end",
                }
                .into(),
            );
        }
        let mut alignment = AlignmentOptions::new(self.options.target_timezone.clone());
        alignment.observation_day = self.options.observation_day.clone();
        let aligned = align_time(&declared, block, &alignment)?;
        let frame = block.frame_size();
        for (i, time) in aligned.times.iter().enumerate() {
            let values = &aligned.values[i * frame..(i + 1) * frame];
            let (at, bounds) = match time {
                AlignedTime::Instant { at, interval } => (*at, interval.as_ref()),
                AlignedTime::CalendarDay { interval } => (interval.end, Some(interval)),
            };
            let interval_support = bounds.is_some();
            if let Some(previous) = self.support {
                ensure!(
                    previous == interval_support,
                    "cannot mix point and interval support in one series"
                );
            } else {
                self.support = Some(interval_support);
            }
            if let Some(bounds) = bounds
                && self.options.method != TemporalMethod::Deaccumulate
            {
                if let Some(step) = self.options.source_step {
                    ensure!(
                        bounds.end - bounds.start == step,
                        "source-step conflicts with declared interval"
                    );
                }
                if let Some(position) = self.options.timestamp_position {
                    ensure!(
                        match position {
                            TimestampPosition::Start => bounds.start == at,
                            TimestampPosition::End => bounds.end == at,
                        },
                        "timestamp-position conflicts with declared interval"
                    );
                }
            }
            match self.options.method {
                TemporalMethod::Deaccumulate => {
                    let bounds = bounds
                        .context("deaccumulation requires an explicit accumulation origin")?;
                    ensure!(
                        d.statistic == "accumulation"
                            && d.attributes.contains_key("interval_start"),
                        "deaccumulation requires cumulative interval-start metadata"
                    );
                    let key = d
                        .time_basis
                        .key(d.attributes.get("interval_start").unwrap())?;
                    let previous = self.previous.remove(&key);
                    let (start, increments) = if let Some(p) = previous {
                        ensure!(at > p.at, "duplicate or unordered cumulative endpoint");
                        (
                            p.at,
                            values
                                .iter()
                                .zip(p.values)
                                .map(|(v, p)| v.zip(p).map(|(v, p)| v - p))
                                .collect::<Vec<_>>(),
                        )
                    } else {
                        (bounds.start, values.to_vec())
                    };
                    if start < at {
                        self.segment(start, at, &increments, false, emit)?;
                    }
                    self.previous.insert(
                        key,
                        Previous {
                            at,
                            values: values.to_vec(),
                        },
                    );
                }
                TemporalMethod::Integrate => {
                    if let Some(bounds) = bounds {
                        self.segment(bounds.start, bounds.end, values, true, emit)?;
                    } else {
                        ensure!(
                            self.options.timestamp_position != Some(TimestampPosition::End),
                            "instantaneous-rate integration uses forward holding; timestamp-position must be start"
                        );
                        let step=self.options.source_step.or_else(||declared_cadence(d).map(|s|Duration::seconds(i64::from(s)))).context("instantaneous-rate integration needs source-step or declared cadence")?;
                        if let Some(held) = self.held.take() {
                            ensure!(at > held.at, "duplicate or unordered rate sample");
                            self.segment(
                                held.at,
                                held.at
                                    .checked_add_signed(held.step)
                                    .context("rate support overflow")?
                                    .min(at),
                                &held.values,
                                true,
                                emit,
                            )?;
                        }
                        self.held = Some(HeldRate {
                            at,
                            step,
                            values: values.to_vec(),
                        });
                    }
                }
                TemporalMethod::Sum | TemporalMethod::Mean => {
                    if let Some(bounds) = bounds {
                        self.segment(bounds.start, bounds.end, values, false, emit)?;
                    } else {
                        self.point(at, values, emit)?;
                    }
                }
            }
        }
        Ok(())
    }
    fn finish(&mut self, emit: &mut impl FnMut(NormalizedBlock) -> Result<()>) -> Result<()> {
        if let Some(held) = self.held.take() {
            self.segment(
                held.at,
                held.at
                    .checked_add_signed(held.step)
                    .context("rate support overflow")?,
                &held.values,
                true,
                emit,
            )?;
        }
        self.advance(self.count, emit)
    }
}

/// Normalize an owned native block. Large collections should use visit_normalized.
pub fn normalize_time(
    dataset: &Dataset,
    block: &Block,
    options: &TemporalOptions,
) -> Result<NormalizedBlock> {
    let mut engine = Engine::new(dataset, &block.axes, options)?;
    let mut result = NormalizedBlock {
        intervals: Vec::new(),
        axes: block.axes.clone(),
        units: engine.units.clone(),
        statistic: if options.method == TemporalMethod::Mean {
            "mean"
        } else {
            "total"
        }
        .into(),
        values: Vec::new(),
    };
    let mut emit = |b: NormalizedBlock| {
        result.intervals.extend(b.intervals);
        result.values.extend(b.values);
        Ok(())
    };
    engine.consume(dataset, block, &mut emit)?;
    engine.finish(&mut emit)?;
    Ok(result)
}

/// Stream one logical series, merging related source fragments under a shared
/// collection read lease. Selection is spatial only; options.window sets time.
pub fn visit_normalized(
    collection: &Collection,
    datasets: &[String],
    selection: &Selection,
    options: &TemporalOptions,
    mut emit: impl FnMut(NormalizedBlock) -> Result<()>,
) -> Result<()> {
    ensure!(!datasets.is_empty(), "select at least one dataset");
    ensure!(
        datasets.iter().collect::<HashSet<_>>().len() == datasets.len(),
        "duplicate dataset selection"
    );
    ensure!(
        selection.start.is_none() && selection.end.is_none(),
        "use temporal output window for time bounds; selection accepts spatial axes only"
    );
    let mut engine = None;
    let mut origins = BTreeMap::<i64, usize>::new();
    collection.visit_ordered(
        datasets,
        selection,
        options.window.start,
        options.window.end,
        |dataset, block, last| {
            if engine.is_none() {
                engine = Some(Engine::new(dataset, &block.axes, options)?);
            }
            let engine = engine.as_mut().unwrap();
            engine.consume(dataset, &block, &mut emit)?;
            if options.method == TemporalMethod::Deaccumulate
                && let Some(origin) = dataset.attributes.get("interval_start")
            {
                let key = dataset.time_basis.key(origin)?;
                if block.times.is_empty() {
                    *origins.entry(key).or_default() += 1;
                } else if last {
                    let remaining = origins
                        .get_mut(&key)
                        .context("unknown accumulation origin")?;
                    *remaining -= 1;
                    if *remaining == 0 {
                        engine.previous.remove(&key);
                    }
                }
            }
            Ok(())
        },
    )?;
    engine
        .context("selected datasets contain no readable coordinates")?
        .finish(&mut emit)
}

/// Normalize ordered native fragments without constructing a mutable Collection.
/// The caller owns source selection and must supply one logical series in
/// chronological order. Incompatible metadata, duplicate points and overlapping
/// intervals fail through the same checks as collection normalization.
pub struct TemporalNormalizer<'a> {
    engine: Engine<'a>,
}
impl<'a> TemporalNormalizer<'a> {
    pub fn new(dataset: &Dataset, axes: &[Axis], options: &'a TemporalOptions) -> Result<Self> {
        Ok(Self {
            engine: Engine::new(dataset, axes, options)?,
        })
    }
    pub fn push(
        &mut self,
        dataset: &Dataset,
        block: &Block,
        mut emit: impl FnMut(NormalizedBlock) -> Result<()>,
    ) -> Result<()> {
        self.engine.consume(dataset, block, &mut emit)
    }
    pub fn finish(mut self, mut emit: impl FnMut(NormalizedBlock) -> Result<()>) -> Result<()> {
        self.engine.finish(&mut emit)
    }
}
