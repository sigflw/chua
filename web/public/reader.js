// A classic worker allows the HDF5 reader to mount browser Files for random access.
importScripts("./vendor/sql-wasm-browser.js", "./vendor/h5wasm.js");
const ready = Promise.all([
  initSqlJs({ locateFile: (name) => "./vendor/" + name }),
  h5wasm.ready,
  import("./analysis.mjs"),
]);
let fs, analysis, sql, datasets, files, collectionBase;

function rows(db, query) {
  const stmt = db.prepare(query);
  try {
    const result = [];
    while (stmt.step()) result.push(stmt.getAsObject());
    return result;
  } finally {
    stmt.free();
  }
}
async function withArtifact(path, run) {
  let name;
  if (collectionBase) {
    // The desktop host serves only local collection artifacts and supports byte ranges.
    name = "selection.nc";
    const url =
      collectionBase + path.split("/").map(encodeURIComponent).join("/");
    fs.createLazyFile("/artifact", name, url, true, false);
  } else {
    const file = files.get(path);
    if (!file) throw Error("Missing indexed artifact: " + path);
    name = file.name;
    fs.mount(fs.filesystems.WORKERFS, { files: [file] }, "/artifact");
  }
  try {
    const h5 = new h5wasm.File("/artifact/" + name, "r");
    try {
      return await run(h5);
    } finally {
      h5.close();
    }
  } catch (e) {
    throw Error(path + ": " + (e.message ?? e));
  } finally {
    if (collectionBase) fs.unlink("/artifact/" + name);
    else fs.unmount("/artifact");
  }
}
function layout(h5, id) {
  const definition = JSON.parse(h5.attrs.dataset.value);
  if (definition.id !== id)
    throw Error("Dataset ID disagrees with the registry");
  const decl = JSON.parse(h5.attrs.axes.value);
  return decl.map(([name, units]) => ({
    name,
    units,
    values: Array.from(h5.get(name).value),
  }));
}
function axisIndex(axes, coord) {
  return axes.findIndex(
    (a) =>
      a.units === (coord === "x" ? "degrees_east" : "degrees_north") ||
      a.name === (coord === "x" ? "longitude" : "latitude"),
  );
}
async function registryBytes(input) {
  files = new Map(
    input.map((file) => [
      file.webkitRelativePath.split("/").slice(1).join("/"),
      file,
    ]),
  );
  if (!files.has("registry.sqlite"))
    throw Error(
      "Choose the collection folder containing registry.sqlite and data/.",
    );
  if (
    ["registry.sqlite-wal", "registry.sqlite-journal"].some(
      (name) => files.get(name)?.size,
    )
  ) {
    throw Error(
      "The registry has an active transaction file. Finish writing the collection and open the folder again.",
    );
  }
  return files.get("registry.sqlite").arrayBuffer();
}
async function open({ files: input, base }) {
  [sql, { FS: fs }, analysis] = await ready;
  collectionBase = base;
  let bytes;
  if (base) {
    const response = await fetch(base + "registry.sqlite");
    if (!response.ok)
      throw Error("Could not open the selected collection registry.");
    bytes = await response.arrayBuffer();
  } else {
    bytes = await registryBytes(input);
  }
  const db = new sql.Database(new Uint8Array(bytes));
  fs.mkdir("/artifact");
  try {
    if (rows(db, "PRAGMA user_version")[0].user_version !== 3)
      throw Error(
        "Unsupported registry schema. Open a Chua schema-3 collection.",
      );
    const list = rows(
      db,
      `SELECT d.id,d.provider,d.product,d.variable,d.units,d.time_kind,d.timezone_name,d.utc_offset_seconds,
      s.code,s.name,s.latitude,s.longitude FROM dataset d LEFT JOIN station s
      ON d.provider=s.provider AND d.station_code=s.code WHERE EXISTS (SELECT 1 FROM artifact a WHERE a.dataset=d.id)
      ORDER BY d.id`,
    );
    datasets = new Map(
      list.map((d) => [
        d.id,
        Object.assign(d, {
          paths: [],
          attributes: Object.create(null),
          axes: [],
          footprint: [],
        }),
      ]),
    );
    for (const a of rows(
      db,
      "SELECT dataset,name,value FROM dataset_attribute",
    )) {
      const d = datasets.get(a.dataset);
      if (d) d.attributes[a.name] = a.value;
    }
    for (const a of rows(
      db,
      "SELECT dataset,file,samples,first_label,last_label FROM artifact ORDER BY dataset,first",
    )) {
      datasets.get(a.dataset).paths.push(a);
    }
    for (const d of list) {
      try {
        const year = (s) =>
          analysis
            .calendarDate(analysis.nativeTime(s, d.time_kind))
            .getUTCFullYear();
        for (const p of d.paths) {
          p.firstYear = year(p.first_label);
          p.lastYear = year(p.last_label);
        }
        d.first_year = d.paths[0].firstYear;
        d.last_year = d.paths.at(-1).lastYear;
        for (const p of d.paths)
          if (!base && !files.has(p.file))
            throw Error("Missing indexed artifact: " + p.file);
        if (!d.code) {
          d.axes = await withArtifact(d.paths[0].file, (h) => layout(h, d.id));
          d.xi = axisIndex(d.axes, "x");
          d.yi = axisIndex(d.axes, "y");
          if (d.xi >= 0 && d.yi >= 0) {
            d.xs = analysis.cellBounds(
              d.axes[d.xi].values,
              Number(d.attributes.longitude_spacing_degrees),
              true,
            );
            d.ys = analysis.cellBounds(
              d.axes[d.yi].values,
              Number(d.attributes.latitude_spacing_degrees),
              false,
            );
            d.footprint = analysis.footprint(d.xs, d.ys);
          }
        }
      } catch (e) {
        d.error = e.message;
      }
    }
    return list.map(({ paths, xs, ys, axes, xi, yi, ...d }) => ({
      ...d,
      levels: axes.filter((_, i) => i !== xi && i !== yi),
      gridded: !!xs,
    }));
  } finally {
    db.close();
  }
}
function runs(weights) {
  const out = [];
  for (let i = 0; i < weights.length; ) {
    if (!weights[i]) {
      i++;
      continue;
    }
    const start = i++;
    while (i < weights.length && weights[i] && i - start < 64) i++;
    out.push([start, i]);
  }
  return out;
}
function locate(bounds, coordinate, longitude) {
  const i = bounds.findIndex(([lo, hi]) => {
    const relative = longitude
      ? analysis.wrap(coordinate - (hi + lo) / 2)
      : coordinate - (hi + lo) / 2;
    return Math.abs(relative) <= (hi - lo) / 2 + 1e-9;
  });
  if (i < 0) throw Error("The selected point is outside the grid.");
  return i;
}
function selection(d, request) {
  const ranges = d.axes.map((a) => {
    const i = request.levels[a.name] ?? 0;
    if (!Number.isInteger(i) || i < 0 || i >= a.values.length)
      throw Error("Invalid index for " + a.name);
    return [i, i + 1];
  });
  if (!d.xs)
    return {
      tiles: [{ ranges, weights: [1] }],
      total: 1,
      description: d.code || d.variable,
    };
  let x, y, total, description;
  if (request.area) {
    ({ x, y, total } = analysis.areaWeights(d.xs, d.ys, request.area));
    description = "Rectangle mean";
  } else {
    const xi = request.point ? locate(d.xs, request.point[0], true) : 0;
    const yi = request.point ? locate(d.ys, request.point[1], false) : 0;
    ranges[d.xi] = [xi, xi + 1];
    ranges[d.yi] = [yi, yi + 1];
    const point = [
      analysis.wrap(d.axes[d.xi].values[xi]),
      d.axes[d.yi].values[yi],
    ];
    return {
      tiles: [{ ranges, weights: [1] }],
      total: 1,
      description: "Grid cell",
      point,
    };
  }
  const tiles = [];
  for (const xr of runs(x))
    for (const yr of runs(y)) {
      const r = ranges.slice();
      r[d.xi] = xr;
      r[d.yi] = yr;
      // Store axis factors rather than allocating a weight for every grid cell.
      tiles.push({ ranges: r, xr, yr });
    }
  return { tiles, total, description, x, y };
}
function weightsFor(d, tile, sel) {
  if (tile.weights) return tile.weights;
  const [x0, x1] = tile.xr,
    [y0, y1] = tile.yr;
  const weights = new Float64Array((x1 - x0) * (y1 - y0));
  for (let y = y0; y < y1; y++)
    for (let x = x0; x < x1; x++) {
      const i =
        d.xi > d.yi
          ? (y - y0) * (x1 - x0) + x - x0
          : (x - x0) * (y1 - y0) + y - y0;
      weights[i] = sel.x[x] * sel.y[y];
    }
  return weights;
}
async function readArtifact(h, d, artifact, sel, points, request) {
  const axes = layout(h, d.id);
  if (
    axes.length !== d.axes.length ||
    axes.some(
      (a, i) =>
        a.name !== d.axes[i].name ||
        a.values.length !== d.axes[i].values.length ||
        a.values.some((v, j) => v !== d.axes[i].values[j]),
    )
  )
    throw Error("Coordinate axes disagree with the dataset");
  const values = h.get("value"),
    valid = h.get("valid"),
    labels = h.get("time_label");
  const [n, width] = labels.shape,
    shape = [n, ...axes.map((a) => a.values.length)];
  if (
    n !== artifact.samples ||
    !width ||
    [valid, values].some((v) => v.shape.join() !== shape.join())
  )
    throw Error("Indexed count, value, mask or label dimensions disagree");
  let yielded = performance.now();
  for (let t = 0; t < n; t += 64) {
    const stop = Math.min(t + 64, n),
      length = stop - t;
    const text = labels.slice([[t, stop], []]);
    const times = Array.from({ length }, (_, i) => {
      const label = text
        .slice(i * width, (i + 1) * width)
        .join("")
        .replace(/\0+$/, "");
      return { label, key: analysis.nativeTime(label, d.time_kind) };
    });
    if (
      (t === 0 && times[0].label !== artifact.first_label) ||
      (stop === n && times.at(-1).label !== artifact.last_label)
    ) {
      throw Error("Artifact time bounds disagree with the registry");
    }
    const selected = times.map(
      ({ key }) =>
        request.year == null || (key >= request.start && key < request.end),
    );
    if (!selected.some(Boolean)) continue;
    const sum = new Float64Array(length),
      mass = new Float64Array(length);
    for (const tile of sel.tiles) {
      if (performance.now() - yielded > 75) {
        await new Promise((resolve) => setTimeout(resolve, 0));
        yielded = performance.now();
        if (request.seq !== latest) return;
      }
      const r = [[t, stop], ...tile.ranges],
        data = values.slice(r),
        mask = valid.slice(r);
      const weights = weightsFor(d, tile, sel),
        size = weights.length;
      for (let k = 0; k < data.length; k++) {
        if (mask[k] === 0) continue;
        if (mask[k] !== 1 || !Number.isFinite(data[k]))
          throw Error("Invalid mask or nonfinite observation");
        const i = Math.floor(k / size),
          w = weights[k % size];
        mass[i] += w;
        sum[i] += data[k] * w;
      }
    }
    for (let i = 0; i < length; i++) {
      if (!selected[i]) continue;
      const { label, key } = times[i];
      if (points.length && key <= points.at(-1).key)
        throw Error("Sample labels are out of order");
      points.push({
        label,
        key,
        value: mass[i] ? sum[i] / mass[i] : null,
        fraction: Math.min(1, mass[i] / sel.total),
      });
    }
  }
}
let latest = 0,
  pending,
  running = false;
async function query(request) {
  const d = datasets.get(request.id);
  if (d.error) throw Error(d.error);
  const sel = selection(d, request),
    points = [];
  if (request.year != null) {
    request.start = analysis.yearStartKey(request.year);
    request.end = analysis.yearStartKey(request.year + 1);
  }
  for (const artifact of d.paths) {
    if (request.seq !== latest) return;
    if (
      request.year != null &&
      (artifact.firstYear > request.year || artifact.lastYear < request.year)
    )
      continue;
    await withArtifact(artifact.file, (h) =>
      readArtifact(h, d, artifact, sel, points, request),
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  if (request.seq !== latest) return;
  const years = analysis.coverage(points, request.cadence, request.year);
  postMessage({
    type: "result",
    seq: request.seq,
    points,
    years,
    point: sel.point,
    description: sel.description,
  });
}
onmessage = async ({ data }) => {
  try {
    if (data.type === "open") {
      postMessage({ type: "inventory", datasets: await open(data) });
      return;
    }
    latest = data.seq;
    pending = data;
    if (running) return;
    running = true;
    try {
      while (pending) {
        const request = pending;
        pending = null;
        try {
          await query(request);
        } catch (e) {
          postMessage({
            type: "error",
            seq: request.seq,
            message: e.message ?? String(e),
          });
        }
      }
    } finally {
      running = false;
    }
  } catch (e) {
    postMessage({ type: "error", message: e.message ?? String(e) });
  }
};
