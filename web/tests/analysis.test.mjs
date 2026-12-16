import assert from "node:assert/strict";
import test from "node:test";
import {
  areaWeights,
  cellBounds,
  cellIndex,
  coverage,
  dateWindow,
  footprint,
  isPrecipitation,
  nativeTime,
  visibleCells,
} from "../public/analysis.mjs";

test("monthly and annual coverage count expected slots, including absent leap days", () => {
  const make = (s, fraction) => ({
    key: nativeTime(s, "offset_timestamps"),
    fraction,
  });
  const rows = coverage(
    [
      make("2024-02-01T00:30:00+01:00", 1),
      make("2024-02-01T00:00:00Z", 0.4),
      make("2024-02-01T00:00:00.000000001Z", 0.75),
      make("2024-02-02T00:00:00Z", 0),
      make("2024-02-29T00:00:00Z", 1),
    ],
    86400,
  );
  assert.deepEqual(rows[0].months[0], { valid: 1, expected: 31 });
  assert.deepEqual(rows[0].months[1], { valid: 1.75, expected: 29 });
  assert.deepEqual(rows[0].annual, { valid: 2.75, expected: 366 });
});
test("irregular series count distinct days with valid observations", () => {
  const window = dateWindow({ start: "2024-02-01", end: "2024-02-04" });
  const make = (day, hour, fraction) => ({
    key: nativeTime(`2024-02-0${day}T${hour}:00:00Z`, "offset_timestamps"),
    fraction,
  });
  const [row] = coverage([
    make(1, "02", 0.2), make(1, "06", 1), make(2, "03", 0), make(4, "12", 1),
  ], null, window);
  assert.deepEqual(row.months[1], { valid: 2, expected: 4 });
  assert.deepEqual(coverage([], null, window)[0].annual, { valid: 0, expected: 4 });
});
test("rainfall products use bars without matching similarly named measurements", () => {
  for (const variable of ["rain", "rain_mm", "precipitation_rate", "tp"]) {
    assert.equal(isPrecipitation({ variable }), true);
  }
  assert.equal(isPrecipitation({ provider: "camels-br", variable: "p_chirps" }), true);
  assert.equal(isPrecipitation({ provider: "cabra", variable: "p_era5" }), true);
  assert.equal(isPrecipitation({ provider: "camels-br", variable: "qual_flag" }), false);
  assert.equal(isPrecipitation({ variable: "air_temperature" }), false);
});
test("native clocks and calendar dates retain their labels' day and nanoseconds", () => {
  assert.equal(
    nativeTime("2024-02-29 23:59:59.000000001", "local_datetime"),
    nativeTime("2024-02-29T23:59:59Z", "offset_timestamps") + 1n,
  );
  assert.equal(
    nativeTime("2024-02-29", "calendar_date"),
    nativeTime("2024-02-29T00:00:00Z", "offset_timestamps"),
  );
  const row = coverage([{ key: -1n, fraction: 1 }], 1)[0];
  assert.equal(row.year, 1969);
  assert.equal(row.months[11].valid, 1);
});
test("partial cells use spherical area, descending latitude and wrapped longitudes", () => {
  const xs = cellBounds([359, 0, 1], 1, true);
  const ys = cellBounds([60, 0], 60, false);
  const { x, y, total } = areaWeights(xs, ys, [-1.25, 0, 0.25, 90]);
  assert.deepEqual(x, [0.75, 0.75, 0]);
  assert.ok(Math.abs(y[0] - 0.5) < 1e-12 && Math.abs(y[1] - 0.5) < 1e-12);
  assert.ok(Math.abs(total - 1.5) < 1e-12);
  assert.deepEqual(footprint(xs, ys), [[-1.5, -30, 1.5, 90]]);
  assert.throws(
    () => areaWeights(xs, ys, [35, 0, 40, 10]),
    /no measurable overlap/,
  );
});
test("a rectangle can cross the antimeridian and a singleton retains its footprint", () => {
  const xs = cellBounds([179.5, -179.5], 1, true),
    ys = cellBounds([1], 2, false);
  assert.deepEqual(
    areaWeights(xs, ys, [179.75, 0, -179.25, 2]).x,
    [0.25, 0.75],
  );
  assert.deepEqual(footprint(xs, ys), [
    [-180, 0, -179, 2],
    [179, 0, 180, 2],
  ]);
  assert.deepEqual(cellBounds([30], undefined, false), [[30, 30]]);
});

test("an empty selected year has zero valid slots for every month", () => {
  const [row] = coverage(
    [],
    3600,
    dateWindow({ start: "2024-01-01", end: "2024-12-31" }),
  );
  assert.deepEqual(row.annual, { valid: 0, expected: 8784 });
  assert.deepEqual(row.months[1], { valid: 0, expected: 696 });
});

test("inclusive days clip coverage to the selected window and keep native clock boundaries", () => {
  const bounds = dateWindow({ start: "2024-02-29", end: "2024-03-01" });
  const make = (label, kind, fraction) => ({
    key: nativeTime(label, kind),
    fraction,
  });
  const [row] = coverage(
    [
      make("2024-02-29T00:30:00+01:00", "offset_timestamps", 1),
      make("2024-02-29 00:30", "local_datetime", 1),
      make("2024-03-01T23:59:59.999999999Z", "offset_timestamps", 0.5),
      make("2024-03-02T00:00:00Z", "offset_timestamps", 1),
    ],
    3600,
    bounds,
  );
  assert.deepEqual(row.months[0], { valid: 0, expected: 0 });
  assert.deepEqual(row.months[1], { valid: 1, expected: 24 });
  assert.deepEqual(row.months[2], { valid: 0.5, expected: 24 });
  assert.deepEqual(row.annual, { valid: 1.5, expected: 48 });
  assert.throws(
    () => dateWindow({ start: "2023-02-29" }),
    /valid calendar date/,
  );
  assert.throws(
    () => dateWindow({ start: "2024-03-02", end: "2024-03-01" }),
    /Start date must be on or before/,
  );
});

test("viewport cells crop wrapped longitudes and include singleton centers", () => {
  const x = cellBounds([177.5, 179.5, -179.5], 1, true);
  const y = cellBounds([4], undefined, false);
  assert.deepEqual(visibleCells({ x, y }, 179.75, 3, 180.25, 5), {
    x: [false, true, true],
    y: [true],
  });
  assert.equal(cellIndex(x, 180.25, true), 2);
  assert.deepEqual(visibleCells({ x, y }, -185, 5, 185, 30), {
    x: [true, true, true],
    y: [false],
  });
});

test("a source leap second retains its fraction in the native index", () => {
  assert.equal(
    nativeTime("2016-12-31T23:59:60.000000123Z", "offset_timestamps"),
    nativeTime("2017-01-01T00:00:00Z", "offset_timestamps") + 123n,
  );
});
