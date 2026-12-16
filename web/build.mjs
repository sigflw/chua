import { cp, mkdir, readFile, writeFile } from "node:fs/promises";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { feature } from "topojson-client";

process.chdir(fileURLToPath(new URL(".", import.meta.url)));
const target = "target/wasm32-unknown-unknown/release/chua-explorer.wasm";
execFileSync(
  "cargo",
  [
    "build",
    "--locked",
    "--release",
    "--target",
    "wasm32-unknown-unknown",
    "--target-dir",
    "target",
  ],
  { stdio: "inherit" },
);
await mkdir("dist/vendor/licenses", { recursive: true });
execFileSync(
  "wasm-bindgen",
  [target, "--target", "web", "--out-dir", "dist", "--out-name", "chua"],
  { stdio: "inherit" },
);
await cp("public", "dist", { recursive: true });
for (const path of [
  "leaflet/dist/leaflet.js",
  "leaflet/dist/leaflet.css",
  "uplot/dist/uPlot.iife.min.js",
  "uplot/dist/uPlot.min.css",
  "h5wasm/dist/iife/h5wasm.js",
  "sql.js/dist/sql-wasm-browser.js",
  "sql.js/dist/sql-wasm-browser.wasm",
  "plotly.js-basic-dist-min/plotly-basic.min.js",
]) {
  await cp("node_modules/" + path, "dist/vendor/" + path.split("/").at(-1));
}
for (const name of [
  "leaflet",
  "uplot",
  "h5wasm",
  "sql.js",
  "world-atlas",
  "topojson-client",
  "plotly.js-basic-dist-min",
]) {
  await cp(
    "node_modules/" + name + (name === "h5wasm" ? "/LICENSE.txt" : "/LICENSE"),
    "dist/vendor/licenses/" + name + ".txt",
  );
}
const atlas = JSON.parse(
  await readFile("node_modules/world-atlas/countries-50m.json", "utf8"),
);
const geo = feature(atlas, atlas.objects.countries);
// Leaflet expects each ring on one continuous longitude branch.
for (const { geometry } of geo.features) {
  const polygons =
    geometry.type === "Polygon" ? [geometry.coordinates] : geometry.coordinates;
  for (const polygon of polygons)
    for (const ring of polygon) {
      for (let i = 1; i < ring.length; i++) {
        ring[i][0] += 360 * Math.round((ring[i - 1][0] - ring[i][0]) / 360);
      }
    }
}
await writeFile("dist/land.json", JSON.stringify(geo));
console.log("Static explorer built in web/dist");
