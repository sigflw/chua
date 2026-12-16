// Longitude intervals are split at the date line for both display and integration.
export function wrap(lon) {
  return ((((lon + 180) % 360) + 360) % 360) - 180;
}
export function lonParts(lo, hi) {
  if (hi - lo >= 360) return [[-180, 180]];
  const start = wrap(lo),
    end = start + hi - lo;
  return end <= 180
    ? [[start, end]]
    : [
        [start, 180],
        [-180, end - 360],
      ];
}
export function visibleCells(bounds, west, south, east, north) {
  const domain = lonParts(west, east);
  const intersects = (lo, hi, a, b) => lo <= b && hi >= a;
  return {
    x: bounds.x.map(([lo, hi]) =>
      lonParts(lo, hi).some(([a, b]) =>
        domain.some(([c, d]) => intersects(a, b, c, d)),
      ),
    ),
    y: bounds.y.map(([lo, hi]) => intersects(lo, hi, south, north)),
  };
}

export function cellBounds(values, spacing, longitude) {
  const distance = (a, b) => (longitude ? wrap(a - b) : a - b);
  return values.map((v, i) => {
    if (spacing > 0) return [v - spacing / 2, v + spacing / 2];
    if (values.length === 1) return [v, v];
    const prev = i ? distance(values[i - 1], v) : -distance(values[1], v);
    const next = i + 1 < values.length ? distance(values[i + 1], v) : -prev;
    return [v + Math.min(prev, next) / 2, v + Math.max(prev, next) / 2];
  });
}
export function cellIndex(bounds, coordinate, longitude) {
  return bounds.findIndex(([lo, hi]) => {
    const offset = coordinate - (hi + lo) / 2;
    const relative = longitude ? wrap(offset) : offset;
    return Math.abs(relative) <= (hi - lo) / 2 + 1e-9;
  });
}
export function footprint(xs, ys) {
  const parts = xs
    .flatMap(([a, b]) => lonParts(a, b))
    .sort((a, b) => a[0] - b[0]);
  const merged = [];
  for (const [lo, hi] of parts) {
    const last = merged.at(-1);
    if (last && lo <= last[1] + 1e-8) last[1] = Math.max(last[1], hi);
    else merged.push([lo, hi]);
  }
  const south = ys.reduce((n, c) => Math.min(n, c[0]), 90);
  const north = ys.reduce((n, c) => Math.max(n, c[1]), -90);
  return merged.map(([west, east]) => [
    west,
    Math.max(-90, south),
    east,
    Math.min(90, north),
  ]);
}
export function areaWeights(xs, ys, bounds) {
  const [west, south, east, north] = bounds;
  const domain = lonParts(west, east < west ? east + 360 : east);
  const overlap = (a, b, c, d) => Math.max(0, Math.min(b, d) - Math.max(a, c));
  const x = xs.map(([a, b]) =>
    lonParts(a, b).reduce(
      (sum, [lo, hi]) =>
        sum + domain.reduce((v, [u, w]) => v + overlap(lo, hi, u, w), 0),
      0,
    ),
  );
  const sin = (lat) => Math.sin((lat * Math.PI) / 180);
  const y = ys.map(([a, b]) => {
    const lo = Math.max(-90, a, south),
      hi = Math.min(90, b, north);
    return hi > lo ? sin(hi) - sin(lo) : 0;
  });
  const total = x.reduce((s, v) => s + v, 0) * y.reduce((s, v) => s + v, 0);
  if (!(total > 0))
    throw Error(
      "The rectangle has no measurable overlap with this grid. Select a cell or draw another rectangle.",
    );
  return { x, y, total };
}

// Keys use native-clock nanoseconds for local datetimes, UTC for offset timestamps.
// Calendar dates never pass through the user's browser timezone.
export function nativeTime(label, kind) {
  const iso = label.replace(" ", "T");
  const fraction = iso.match(/\.(\d+)/)?.[1] ?? "";
  let whole = iso.replace(/\.\d+/, "");
  if (kind === "local_datetime") whole += "Z";
  if (kind === "calendar_date") whole += "T00:00:00Z";
  // Chrono accepts leap-second labels and indexes them at the next second.
  const leap = /T\d{2}:\d{2}:60/i.test(whole);
  const ms =
    Date.parse(leap ? whole.replace(/(:\d{2}):60/, "$1:59") : whole) +
    (leap ? 1000 : 0);
  if (!Number.isFinite(ms)) throw Error("Invalid " + kind + " label: " + label);
  return BigInt(ms) * 1000000n + BigInt(fraction.slice(0, 9).padEnd(9, "0"));
}
const billion = 1000000000n;
function monthStart(year, month) {
  const date = new Date(0);
  date.setUTCFullYear(year, month, 1);
  return date.getTime() / 1000;
}
const day = 86400n * billion;
// The end date is inclusive in the UI and exclusive in key comparisons.
export function dateWindow({ start, end }) {
  const key = (text) => {
    if (!/^\d{4}-\d{2}-\d{2}$/.test(text))
      throw Error("Use four-digit years in the date window.");
    const parsed = nativeTime(text, "calendar_date");
    if (calendarDate(parsed).toISOString().slice(0, 10) !== text)
      throw Error("Enter a valid calendar date.");
    return parsed;
  };
  const first = start ? key(start) : null;
  const stop = end ? key(end) + day : null;
  if (first != null && stop != null && first >= stop)
    throw Error("Start date must be on or before the end date.");
  return { start: first, end: stop };
}
export function calendarDate(key) {
  const ms = key / 1000000n - (key < 0n && key % 1000000n ? 1n : 0n);
  return new Date(Number(ms));
}
export function coverage(points, cadence, { start, end } = {}) {
  if (!points.length && (start == null || end == null)) return [];
  const years = [];
  const lookup = new Map();
  const firstYear = calendarDate(start ?? points[0].key).getUTCFullYear();
  const lastYear = calendarDate(
    end != null ? end - 1n : points.at(-1).key,
  ).getUTCFullYear();
  // Irregular telemetry can establish daily presence without an expected schedule.
  const step = cadence ? BigInt(cadence) * billion : day;
  const expected = (y, m) => {
    const origin = BigInt(monthStart(y, m)) * billion;
    const next = BigInt(monthStart(y, m + 1)) * billion;
    const lo = start != null && start > origin ? start : origin;
    const hi = end != null && end < next ? end : next;
    return hi > lo
      ? Number((hi - origin + step - 1n) / step - (lo - origin) / step)
      : 0;
  };
  for (let y = firstYear; y <= lastYear; y++) {
    const months = Array.from({ length: 12 }, (_, m) => ({
      valid: 0,
      expected: expected(y, m),
    }));
    years.push({ year: y, months, annual: { valid: 0, expected: 0 } });
    lookup.set(y, months);
  }
  // One slot per cadence interval from the start of each month. Multiple
  // samples in a slot contribute at most their best spatial completeness.
  let previousBucket,
    best = 0;
  for (const p of points) {
    if ((start != null && p.key < start) || (end != null && p.key >= end))
      continue;
    const date = calendarDate(p.key),
      y = date.getUTCFullYear(),
      m = date.getUTCMonth();
    const origin = BigInt(monthStart(y, m)) * billion;
    const bucket = origin + ((p.key - origin) / step) * step;
    if (previousBucket !== bucket) best = 0;
    const next = Math.max(best, cadence ? p.fraction : Number(p.fraction > 0));
    lookup.get(y)[m].valid += next - best;
    best = next;
    previousBucket = bucket;
  }
  for (const row of years)
    for (const month of row.months) {
      row.annual.valid += month.valid;
      row.annual.expected += month.expected;
    }
  return years;
}

export function isPrecipitation(dataset) {
  const variable = dataset.variable.toLowerCase();
  return /^(rain(?:_mm|fall|_rate)?|precipitation(?:_rate)?|total_precipitation|tp|cp|lsp|mtpr)$/.test(variable)
    || (["cabra", "camels-br"].includes(dataset.provider) && variable.startsWith("p_"));
}
