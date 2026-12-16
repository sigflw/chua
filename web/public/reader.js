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
    // The local dashboard serves indexed collection artifacts with byte ranges.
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
    const version = rows(db, "PRAGMA user_version")[0].user_version;
    if (version !== 3 && version !== 4)
      throw Error(
        "Unsupported registry schema. Open a Chua schema-3 or schema-4 collection.",
      );
    const list = rows(
      db,
      `SELECT d.id,d.provider,d.product,d.variable,d.units,d.time_kind,d.timezone_name,d.utc_offset_seconds,
      ${version === 4 ? "d.grid_reference" : "NULL AS grid_reference"},
      d.station_code AS code,s.name,s.latitude,s.longitude FROM dataset d LEFT JOIN station s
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
      datasets.get(a.dataset)?.paths.push(a);
    }
    for (const d of list) {
      try {
        for (const p of d.paths) {
          p.firstKey = analysis.nativeTime(p.first_label, d.time_kind);
          p.lastKey = analysis.nativeTime(p.last_label, d.time_kind);
        }
        d.first_year = analysis
          .calendarDate(d.paths[0].firstKey)
          .getUTCFullYear();
        d.last_year = analysis
          .calendarDate(d.paths.at(-1).lastKey)
          .getUTCFullYear();
        for (const p of d.paths)
          if (!base && !files.has(p.file))
            throw Error("Missing indexed artifact: " + p.file);
        if (!d.code) {
          d.axes = await withArtifact(d.paths[0].file, (h) => layout(h, d.id));
          d.xi = axisIndex(d.axes, "x");
          d.yi = axisIndex(d.axes, "y");
          if (d.xi >= 0 && d.yi >= 0) {
            if (!d.grid_reference) {
              const x = d.axes[d.xi].values, y = d.axes[d.yi].values;
              d.grid_reference = `Grid ${x.length}×${y.length} (${x[0]}, ${y[0]} to ${x.at(-1)}, ${y.at(-1)})`;
            }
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
  const i = analysis.cellIndex(bounds, coordinate, longitude);
  if (i < 0) throw Error("The selected point is outside the grid.");
  return i;
}
function levelRanges(d, levels) {
  return d.axes.map((a, axis) => {
    const i =
      axis !== d.xi && axis !== d.yi && Object.hasOwn(levels, a.name)
        ? levels[a.name]
        : 0;
    if (!Number.isInteger(i) || i < 0 || i >= a.values.length)
      throw Error("Invalid index for " + a.name);
    return [i, i + 1];
  });
}
function spatialTiles(d, ranges, x, y) {
  const tiles = [];
  for (const xr of runs(x))
    for (const yr of runs(y)) {
      const r = ranges.slice();
      r[d.xi] = xr;
      r[d.yi] = yr;
      tiles.push({ ranges: r, xr, yr });
    }
  return tiles;
}
function selection(d, request) {
  const ranges = levelRanges(d, request.levels);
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
  // Store axis factors rather than allocating a weight for every grid cell.
  const tiles = spatialTiles(d, ranges, x, y);
  return { tiles, total, description, x, y };
}
function tileIndex(d, tile, x, y) {
  const [x0, x1] = tile.xr,
    [y0, y1] = tile.yr;
  return d.xi > d.yi
    ? (y - y0) * (x1 - x0) + x - x0
    : (x - x0) * (y1 - y0) + y - y0;
}
function weightsFor(d, tile, sel) {
  if (tile.weights) return tile.weights;
  const [x0, x1] = tile.xr,
    [y0, y1] = tile.yr;
  const weights = new Float64Array((x1 - x0) * (y1 - y0));
  for (let y = y0; y < y1; y++)
    for (let x = x0; x < x1; x++) {
      weights[tileIndex(d, tile, x, y)] = sel.x[x] * sel.y[y];
    }
  return weights;
}
function artifactLayout(h, d, artifact) {
  const axes = layout(h, d.id);
  if (
    axes.length !== d.axes.length ||
    axes.some(
      (a, i) =>
        a.name !== d.axes[i].name ||
        a.units !== d.axes[i].units ||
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
  const timeAt = (text, i) => {
    const label = text
      .slice(i * width, (i + 1) * width)
      .join("")
      .replace(/\0+$/, "");
    return { label, key: analysis.nativeTime(label, d.time_kind) };
  };
  const at = (i) => timeAt(labels.slice([[i, i + 1], []]), 0);
  if (
    at(0).label !== artifact.first_label ||
    at(n - 1).label !== artifact.last_label
  )
    throw Error("Artifact time bounds disagree with the registry");
  return {
    values,
    valid,
    at,
    n,
    times(t, stop) {
      const text = labels.slice([[t, stop], []]);
      return Array.from({ length: stop - t }, (_, i) => timeAt(text, i));
    },
  };
}
function lowerBound(at, length, key) {
  let lo = 0,
    hi = length;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    if (at(mid).key < key) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}
function validValue(data, mask, i) {
  if (mask[i] === 0) return false;
  if (mask[i] !== 1 || !Number.isFinite(data[i]))
    throw Error("Invalid mask or nonfinite observation");
  return true;
}
async function readSeries(h, d, artifact, sel, points, request, window) {
  const { values, valid, times, at, n } = artifactLayout(h, d, artifact);
  const start =
    window.start != null && window.start > artifact.firstKey
      ? lowerBound(at, n, window.start)
      : 0;
  const end =
    window.end != null && window.end <= artifact.lastKey
      ? lowerBound(at, n, window.end)
      : n;
  let yielded = performance.now();
  for (let t = start; t < end; t += 64) {
    const stop = Math.min(t + 64, end),
      length = stop - t;
    const sliceTimes = times(t, stop);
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
        if (!validValue(data, mask, k)) continue;
        const i = Math.floor(k / size),
          w = weights[k % size];
        mass[i] += w;
        sum[i] += data[k] * w;
      }
    }
    for (let i = 0; i < length; i++) {
      const { label, key } = sliceTimes[i];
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
    points = [],
    window = analysis.dateWindow(request.window);
  for (const artifact of d.paths) {
    if (request.seq !== latest) return;
    if (
      (window.start != null && artifact.lastKey < window.start) ||
      (window.end != null && artifact.firstKey >= window.end)
    )
      continue;
    await withArtifact(artifact.file, (h) =>
      readSeries(h, d, artifact, sel, points, request, window),
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  if (request.seq !== latest) return;
  const years = analysis.coverage(points, request.cadence, window);
  postMessage({
    type: "result",
    seq: request.seq,
    points,
    window,
    years,
    point: sel.point,
    description: sel.description,
  });
}

// Bound the number of visible cells as well as the size of each HDF5 slice.
const maxFrameCells = 65536;
async function frame(request) {
  const d = datasets.get(request.id);
  const { x, y } = analysis.visibleCells(
    { x: d.xs, y: d.ys },
    ...request.bounds,
  );
  const columns = x.filter(Boolean).length;
  const rows = y.filter(Boolean).length;
  if (columns * rows > maxFrameCells)
    throw Error("Zoom in to display the grid values in a smaller area.");
  const frame = new Float64Array(columns * rows).fill(NaN);
  if (frame.length) {
    const artifact = d.paths.find(
      (p) => request.key >= p.firstKey && request.key <= p.lastKey,
    );
    if (!artifact) throw Error("No sample at the selected time.");
    const xIndex = [],
      yIndex = [];
    let i = 0,
      j = 0;
    x.forEach((selected, k) => {
      if (selected) xIndex[k] = i++;
    });
    y.forEach((selected, k) => {
      if (selected) yIndex[k] = j++;
    });
    const tiles = spatialTiles(d, levelRanges(d, request.levels), x, y);
    await withArtifact(artifact.file, async (h) => {
      const { values, valid, at, n } = artifactLayout(h, d, artifact);
      const t = lowerBound(at, n, request.key);
      if (t === n || at(t).key !== request.key)
        throw Error("No sample at the selected time.");
      let yielded = performance.now();
      for (const tile of tiles) {
        if (performance.now() - yielded > 75) {
          await new Promise((resolve) => setTimeout(resolve, 0));
          yielded = performance.now();
          if (request.seq !== latest) return;
        }
        const r = [[t, t + 1], ...tile.ranges];
        const data = values.slice(r),
          mask = valid.slice(r);
        for (let y = tile.yr[0]; y < tile.yr[1]; y++)
          for (let x = tile.xr[0]; x < tile.xr[1]; x++) {
            const i = tileIndex(d, tile, x, y);
            if (validValue(data, mask, i))
              frame[yIndex[y] * columns + xIndex[x]] = data[i];
          }
      }
    });
  }
  if (request.seq === latest)
    postMessage(
      {
        type: "frame",
        seq: request.seq,
        x: d.xs.filter((_, i) => x[i]),
        y: d.ys.filter((_, i) => y[i]),
        frame,
      },
      [frame.buffer],
    );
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
          if (request.type === "frame") await frame(request);
          else if (request.type === "query") await query(request);
        } catch (e) {
          postMessage({
            type: "error",
            request: request.type,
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
