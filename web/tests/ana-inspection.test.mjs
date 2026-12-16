import { test } from "node:test";
import assert from "node:assert/strict";
import {
  curveGaugings,
  curvePrediction,
  groupCurves,
  ratingResidual,
  segmentTrace,
} from "../public/ana-inspection.mjs";

const curve = {
  source: "mdb-csv",
  start: "2012-10-30",
  end: "2025-12-31",
  consistency: "1",
  fields: {},
  number: "02/03",
  curve_type: "1",
  equation_type: "1",
  stage_min_cm: 249,
  stage_max_cm: 457,
  a: 628.2628,
  h0: 0.54,
  n: 1.366,
};

test("published power equation uses native stage bounds and metre coefficients", () => {
  const trace = segmentTrace(curve);
  assert.equal(trace[0][0], 249);
  assert.equal(trace.at(-1)[0], 457);
  assert.ok(Math.abs(trace[0][1] - 1564.33090249) < 1e-7);
  assert.deepEqual(segmentTrace({ ...curve, equation_type: "3" }), []);
  assert.deepEqual(segmentTrace({ ...curve, curve_type: "2" }), []);
  assert.equal(segmentTrace({ ...curve, h0: 2.5 })[0][0], 250);
  assert.deepEqual(segmentTrace({ ...curve, stage_max_cm: null }), []);
});

test("curve groups distinguish versions and scatter includes validity bounds", () => {
  const groups = groupCurves([
    curve,
    { ...curve, number: "01/03" },
    { ...curve, fields: { DataAlt: "2020-01-01" } },
    { ...curve, source: "hidroweb-csv" },
  ]);
  assert.equal(groups.length, 3);
  assert.deepEqual(
    groups[0].segments.map((segment) => segment.number),
    ["01/03", "02/03"],
  );
  const rows = ["2012-10-29", "2012-10-30", "2025-12-31", "2026-01-01"].map(
    (date) => ({ date, stage_cm: 0, discharge_m3_s: 0 }),
  );
  rows.push({ date: "2018-02-23", stage_cm: 0, discharge_m3_s: null });
  assert.deepEqual(
    curveGaugings(rows, curve).map((row) => row.date),
    ["2012-10-30", "2025-12-31"],
  );
  assert.deepEqual(
    curveGaugings(rows, { ...curve, end: null }).map((row) => row.date),
    ["2012-10-30", "2025-12-31", "2026-01-01"],
  );
});

test("predictions match stage-bounded segments and leave ambiguous stages blank", () => {
  const lower = { ...curve, number: "01/03", stage_min_cm: 80, stage_max_cm: 249 };
  assert.equal(curvePrediction([lower, curve], 249)?.segment, "02/03");
  assert.ok(Math.abs(curvePrediction([curve], 249).value - 1564.33090249) < 1e-7);
  assert.equal(curvePrediction([curve], 500), null);
  assert.equal(curvePrediction([curve, { ...lower, stage_max_cm: 300 }], 260), null);
  assert.equal(curvePrediction([{ ...curve, equation_type: "3" }], 300), null);
});

test("the reference residual is rated minus observed, relative to positive observed discharge", () => {
  assert.equal(ratingResidual(100, 115), 15);
  assert.equal(ratingResidual(100, 80), -20);
  assert.equal(ratingResidual(0, 5), null);
  assert.equal(ratingResidual(100, undefined), null);
});
