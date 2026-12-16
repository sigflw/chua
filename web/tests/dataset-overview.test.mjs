import assert from "node:assert/strict";
import test from "node:test";
import { datasetOverview } from "../public/dataset-overview.mjs";

test("grid metadata describes native variable, interval, crop and stored range", () => {
  const result = datasetOverview({
    provider: "era5-icechunk",
    product: "single-spatial",
    variable: "precipitation",
    units: "m",
    statistic: "published",
    attributes: {
      source_long_name: '"Total precipitation"',
      source_GRIB_stepType: '"accum"',
      interval_seconds: "3600",
      timestamp_position: "end",
    },
  }, [{ first_label: "2024-05-01T00:00:00Z", last_label: "2024-05-01T01:00:00Z", samples: 2 }],
  { values: [306, 306.25, 306.5] }, { values: [-27.5, -27.75] });
  const overview = Object.fromEntries(result.fields.map(({ label, value }) => [label, value]));
  assert.equal(result.publishedName, "Total precipitation");
  assert.equal(overview.Variable, "precipitation");
  assert.equal(overview["Published name"], "Total precipitation");
  assert.equal(overview["Value type"], "Accumulation");
  assert.equal(overview["Source interval"], "3600 s · timestamp at end");
  assert.equal(overview.Grid, "3 longitude × 2 latitude cells");
  assert.match(overview["Grid spacing"], /0[.,]25° longitude × 0[.,]25° latitude/);
  assert.equal(overview["Stored timestamps"], "2");
  assert.match(overview["Stored observations"], /00:00:00Z through .*01:00:00Z/);
  assert.equal(overview.Station, undefined);
});

test("station metadata identifies a source without inventing absent coordinates or intervals", () => {
  const result = datasetOverview({
    provider: "ana",
    product: "telemetry-json",
    variable: "discharge",
    units: "m3/s",
    statistic: "as_published",
    attributes: {},
    code: "87160000",
    name: "NOVA PALMIRA",
  }, [{ first_label: "2024-05-01", last_label: "2024-05-01", samples: 1 }]);
  const overview = Object.fromEntries(result.fields.map(({ label, value }) => [label, value]));
  assert.equal(overview.Station, "87160000 · NOVA PALMIRA");
  assert.equal(overview.Variable, "discharge");
  assert.equal(overview["Published name"], undefined);
  assert.equal(overview.Coordinates, undefined);
  assert.equal(overview["Source interval"], undefined);
});
