const variableNames = {
  rain: "Precipitation",
  rain_mm: "Precipitation",
  flow: "River discharge",
  level: "Water level (stage)",
  tp: "Total precipitation",
  t2m: "Air temperature at 2 m",
};
const statistics = {
  as_published: "As published by the source",
  published: "As published by the source",
  instantaneous: "Instantaneous value",
  instant: "Instantaneous value",
  accum: "Accumulation",
  accumulation: "Accumulation",
  cumulative: "Cumulative from the stated interval start",
  total: "Total over the source interval",
  mean: "Mean over the source interval",
  avg: "Mean over the source interval",
  hourly_reading: "Hourly reading",
  daily_mean: "Daily mean",
  daily_total: "Daily total",
  min: "Minimum over the source interval",
  max: "Maximum over the source interval",
};

function readable(value) {
  if (value?.startsWith('"')) {
    try { return JSON.parse(value); } catch { return value; }
  }
  return value;
}

function metadata(attributes, ...keys) {
  return keys.map((key) => readable(attributes[key]))
    .find((value) => value && value.toLowerCase() !== "unknown");
}

function words(value) {
  const name = value.replaceAll("_", " ");
  return name.charAt(0).toUpperCase() + name.slice(1);
}

const format = new Intl.NumberFormat(undefined, { maximumSignificantDigits: 9 });

function coordinateExtent(axis) {
  const a = axis.values[0], b = axis.values.at(-1);
  return `${format.format(Math.min(a, b))}° to ${format.format(Math.max(a, b))}°`;
}

function gridSpacing(axis) {
  const spacing = Math.abs(axis.values[1] - axis.values[0]);
  if (Number.isFinite(spacing) && axis.values.slice(1).every((value, i) =>
    Math.abs(Math.abs(value - axis.values[i]) - spacing) <= 1e-6 * spacing)) {
    return format.format(spacing) + "°";
  }
  return null;
}

export function datasetOverview(dataset, paths, longitude, latitude) {
  const { attributes, variable, statistic } = dataset;
  const variableLabel = metadata(attributes, "source_long_name", "long_name", "source_GRIB_name")
    ?? variableNames[variable] ?? words(variable);
  const sourceStep = metadata(attributes, "step_type", "source_step_type", "source_GRIB_stepType");
  const interval = metadata(attributes, "interval_seconds");
  const position = metadata(attributes, "timestamp_position");
  const forecastCycle = metadata(attributes, "cycle", "cycle_time", "forecast_reference_time", "forecast_cycle");
  const referenceTime = metadata(attributes, "reference_time");
  const first = paths[0].first_label, last = paths.at(-1).last_label;
  const fields = [];
  const add = (label, value) => { if (value != null && value !== "") fields.push({ label, value }); };

  add("Variable", `${variableLabel} (${variable})`);
  add("Units", dataset.units);
  add("Provider", dataset.provider);
  add("Product", dataset.product);
  add("Value type", statistics[sourceStep] ?? statistics[statistic] ?? words(statistic));
  add("Source interval", interval && Number(interval) > 0
    ? `${interval} s${position ? ` · timestamp at ${position}` : ""}`
    : metadata(attributes, "interval"));
  if (dataset.day_start) {
    const zone = dataset.timezone_name ?? (dataset.utc_offset_seconds == null
      ? "" : "UTC offset " + dataset.utc_offset_seconds / 3600 + " h");
    add("Observation day", `Starts at ${dataset.day_start}${zone ? " " + zone : ""} · ${words(dataset.day_label)} label`);
  }
  add("Interval start", metadata(attributes, "interval_start"));
  add("Forecast cycle", forecastCycle);
  add("Source reference time", referenceTime);
  add("Source note", metadata(attributes, "source_accumulation_comment", "source_description"));
  add("Stored observations", first === last ? first : `${first} through ${last}`);
  add("Stored timestamps", paths.reduce((n, path) => n + path.samples, 0).toLocaleString());
  if (dataset.code) {
    add("Station", [dataset.code, dataset.name].filter(Boolean).join(" · "));
    add("Location", [dataset.municipality, dataset.uf].filter(Boolean).join(", "));
    if (dataset.latitude != null && dataset.longitude != null)
      add("Coordinates", `${format.format(dataset.latitude)}°, ${format.format(dataset.longitude)}°`);
    if (dataset.elevation_m != null) add("Station elevation", `${format.format(dataset.elevation_m)} m`);
  }
  if (longitude && latitude) {
    add("Grid", `${longitude.values.length} longitude × ${latitude.values.length} latitude cells`);
    add("Stored cell centres", `${coordinateExtent(latitude)} latitude · ${coordinateExtent(longitude)} longitude`);
    const x = gridSpacing(longitude), y = gridSpacing(latitude);
    if (x && y) add("Grid spacing", `${x} longitude × ${y} latitude`);
  }
  return { variableLabel, fields };
}
