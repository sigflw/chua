import { execFileSync } from "node:child_process";
import {
  copyFile,
  mkdir,
  mkdtemp,
  readFile,
  writeFile,
} from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

export default async function setup() {
  const root = fileURLToPath(new URL("../../", import.meta.url));
  const runs = join(root, "runs");
  await mkdir(runs, { recursive: true });
  const dir = await mkdtemp(join(runs, "web-fixture-"));
  const collection = join(dir, "collection");
  const fixtures = join(root, "tests/fixtures");
  const cli = (...args) =>
    execFileSync(
      "cargo",
      ["run", "--quiet", "--locked", "--", ...args, "--collection", collection],
      { cwd: root, encoding: "utf8" },
    );
  const ingest = (source, file, date, ...args) =>
    cli(
      "import",
      "--source",
      source,
      "--file",
      file,
      "--start",
      date,
      "--end",
      date,
      ...args,
    );
  ingest(
    "inmet-automatic",
    join(fixtures, "inmet-2025-a001.csv"),
    "2025-01-01",
    "--variables",
    "precipitation,radiation_solar_surface_downward",
  );
  ingest(
    "ana-conventional",
    join(fixtures, "ana-74100000-cotas.csv"),
    "1965-01-01",
    "--stations",
    "74100000",
  );
  ingest(
    "ana-telemetry",
    join(fixtures, "ana-telemetry-65310001.json"),
    "2026-10-20",
    "--stations", "65310001",
    "--variables", "water_level",
  );
  ingest(
    "ecmwf",
    join(fixtures, "forecast/ecmwf.grib2"),
    "2026-07-20",
    "--bbox=-0.1,-0.1,0.35,0.35",
  );
  // Same native temperature parameter as the IFS-analysis pressure decoder test.
  const pressure = await readFile(
    join(fixtures, "ecmwf/regular_ll_pl_grib1.grib"),
  );
  pressure[16] = 130;
  const path = join(dir, "pressure.grib");
  await writeFile(path, pressure);
  ingest(
    "ifs-analysis",
    path,
    "2007-03-23",
    "--bbox=-1,-1,31,61",
    "--variables",
    "temperature_air",
  );
  const inventory = JSON.parse(cli("list"));
  const exports = Object.fromEntries(
    inventory.map(({ dataset }) => [
      dataset.id,
      cli("export", "--dataset", dataset.id),
    ]),
  );
  await writeFile(
    join(dir, "native.json"),
    JSON.stringify({ inventory, exports }),
  );
  await mkdir(join(dir, "incomplete"));
  await copyFile(
    join(collection, "registry.sqlite"),
    join(dir, "incomplete/registry.sqlite"),
  );
  process.env.CHUA_BROWSER_TEST_DIR = dir;
}
