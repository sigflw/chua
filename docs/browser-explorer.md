# Local collection dashboard

Run the dashboard against a Chua collection:

```sh
chua dashboard --collection collection
```

Chua opens the dashboard in your default browser. Keep the terminal running and
press Ctrl+C to stop the server. Use `--no-open` to print the URL for manual use,
or `--port 8080` to choose a fixed port. The default selects a free loopback port.
The dashboard opens the specified collection automatically. Reload the page
after updating that collection with the API or CLI.

The server exposes the bundled page, a consistent read-only registry snapshot,
and indexed NetCDF artifacts under a private session URL on `127.0.0.1`.
The browser reads grid files in bounded slices through byte-range requests.
The map and readers are bundled, and collection data stays on your computer.
Any provider stored in the collection is available for browsing. Dataset
options show the stored canonical variable code, provider, route and station
code or grid reference, with variant details where available.
Use the [API and CLI acquisition commands](regional-acquisition.md) to retrieve
data, and [temporal normalization](time.md#temporal-normalization) for normalization and export.

Use the CLI dashboard for [ANA station inspection](ana-inspection.md). It
links imported gaugings, rating curves and surveys to the selected ANA
station and date window.

## Build and package

From the checkout, in the parent Pixi environment, install the Rust WebAssembly
target and matching bindings generator once:

```sh
rustup target add wasm32-unknown-unknown
cargo install --locked wasm-bindgen-cli --version 0.2.130
```

Build the CLI and the dashboard assets:

```sh
cargo build --locked --release
cd web
npm ci --ignore-scripts --no-bin-links
npm run build
cd ..
target/release/chua dashboard --collection runs/flat-example
```

For development, the CLI finds `web/dist/` in its checkout. For distribution,
place the built assets in a directory named `dashboard/` beside the executable.
An explicit `--assets PATH` overrides that location. End users need the CLI, its
assets, and an ordinary browser.

`python scripts/build-dashboard.py` builds an archive under `runs/dashboard/`.
Extract it and run the included `chua` executable, or `chua.exe` on Windows.
The script builds for its host platform and requires Rust, Node/npm and
wasm-bindgen as build tools.

## Standalone page

The static bundle also works on an ordinary HTTP server:

```sh
python -m http.server 8080 --bind 127.0.0.1 --directory web/dist
```

Open [the explorer on localhost](http://127.0.0.1:8080), choose **Open collection**,
and select the folder containing `registry.sqlite` and `data/`. Browser folder
permission lasts for the session. Choose the folder again after changing it.

## Explore a collection

- In **Data explorer**, combine the provider, product and variable filters with
  **Dataset search**. Search by variable, provider, product, dataset ID, or
  station name or code. Both grids and station datasets are searchable. Select
  a dataset or click its station or footprint on the map. **Fit extent** shows
  all filtered locations. Dataset selection preserves the current pan and zoom.
  The map uses bundled Natural Earth boundaries.
- **Dataset overview** shows the variable name and source code, units, the
  measurement statistic or source interval where published, and the times
  stored in the collection. It shows station metadata for station data, and
  the crop, resolution and selected pressure or other coordinates for grids.
  **Source attributes** expands to the original provider fields.
- Set **Start date** and **End date** to limit the chart and grid frames to
  the same inclusive days. Either date can be left blank. The **Year** picker
  fills both dates, and **All years** clears them. Days use UTC for offset
  timestamps, the source clock for local datetimes, and the published date
  for calendar observations.
- For a geographic grid, click a cell, or choose **Draw rectangle** and click
  two opposite corners. Choose a pressure level or other extra coordinate when
  present. The default is the first stored cell and the first index of each
  extra axis. Cell edges come from declared spacing or neighboring centers. A
  singleton axis without spacing supports point selection at its center but
  cannot define an area on its own.
- Each rectangle sample is the mean of valid cells, weighted by the spherical
  area inside both the grid and the rectangle. The readout includes the valid
  fraction of that intersection. An entirely missing sample stays missing.
- Use **Grid frame** to display a stored timestamp at the selected level on
  the visible part of the map. The chart marks the same timestamp. The color
  legend shows the range of visible values in the provider's units. Hover over
  a cell to read its value. Gray cells have a recorded missing value.
- Hover over the series to inspect the original timestamp, value and units.
  Precipitation uses bars, including native rate products. Other series use lines.
  Drag across the chart to zoom and double-click to reset. A recorded zero is
  shown as zero. Missing values and gaps along the declared cadence break
  the line. The readout identifies a missing value as **Missing** and a gap
  as **No observation**.
- The month/year table uses a fixed 0–100% color scale. Inspect a cell for
  its valid and expected slot counts. With no date limits, expected slots
  include the full calendar months of each displayed year. Explicit date
  limits count the slots that intersect the selected window. One valid
  station or cell sample fills its expected slot. A rectangle contributes its
  valid-area fraction. Multiple samples in a slot contribute the greatest valid
  fraction observed. Missing timestamps contribute zero. Annual percentages
  use the sum of the monthly numerators and denominators.
- The explorer uses the native analysis module's declared cadence rules. For
  irregular series such as ANA telemetry, the table shows calendar days
  containing at least one valid observation out of calendar days in the
  window. Offset timestamps use UTC calendar periods. Local clocks use nominal
  source-clock periods and calendar dates retain their published date. The
  browser's display timezone does not change the result.

The registry and the selected scalar time series must fit in browser memory.
Grid values and masks are read from individual indexed artifacts in bounded
slices in a worker. Missing artifacts and unreadable selections produce an
error. The date window skips artifacts and sample values outside the selected
days. Grid frames read one time and one index per extra axis, and display up to
65,536 cells in the visible map. Zoom in to see values on larger grids.

## Checks

Run `npm test` from `web/` for the numerical coverage and grid tests. To exercise
the release bundle against collections generated by the native CLI, build it
first, install the test browsers, and run the browser checks:

```sh
node node_modules/@playwright/test/cli.js install chromium firefox
npm run test:browser
```

The browser checks use a loopback static server and create their collections
and test outputs under the checkout's ignored `runs/` directory.
