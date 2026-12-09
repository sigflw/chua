// Leaflet and uPlot own only their DOM containers. Dioxus owns selection controls and results.
let emit,
  map,
  layers,
  mark,
  preview,
  chart,
  worker,
  sequence = 0;
let registry = new Map(),
  visible = [],
  active,
  cadence,
  year,
  levels = {},
  mode = "cell",
  corner;
let selection = {},
  latestView = "",
  extent;
const $ = (id) => document.getElementById(id);
const textNode = (text) =>
  Object.assign(document.createElement("span"), { textContent: text });
function note(text) {
  $("map-note").textContent = text;
}
function status(message, error = false) {
  emit({ type: "status", message, error });
}
function clearChart() {
  chart?.destroy();
  chart = null;
  $("readout").textContent = "";
  $("chart").replaceChildren();
}
function plot(points, description) {
  clearChart();
  if (!points.length) {
    $("chart").textContent = "No samples for this selection.";
    return;
  }
  const origin = points[0].key,
    xs = [],
    ys = [],
    originals = [];
  for (let i = 0; i < points.length; i++) {
    const p = points[i],
      x = Number(p.key - origin) / 1e9;
    if (
      i &&
      cadence &&
      p.key - points[i - 1].key > BigInt(cadence) * 1000000000n
    ) {
      xs.push((x + xs.at(-1)) / 2);
      ys.push(null);
      originals.push(null);
    }
    xs.push(x);
    ys.push(p.value);
    originals.push(p);
  }
  // Keep isolated valid observations visible even when dense lines hide point markers.
  const isolated = [];
  for (let i = 0; i < ys.length; i++) {
    if (ys[i] != null && ys[i - 1] == null && ys[i + 1] == null)
      isolated.push(i);
  }
  const format = (sec) =>
    new Date(Number(origin / 1000000n) + sec * 1000)
      .toISOString()
      .slice(0, 19)
      .replace("T", " ");
  const scale =
    xs.length === 1 ? { time: false, range: () => [-1, 1] } : { time: false };
  const info = (p) => {
    if (!p) return "No observation";
    return (
      p.label +
      "  ·  " +
      (p.value === null
        ? "Missing"
        : p.value.toLocaleString(undefined, { maximumSignificantDigits: 9 }) +
          " " +
          active.units) +
      (selection.area
        ? "  ·  " + (100 * p.fraction).toFixed(1) + "% valid area"
        : "")
    );
  };
  const width = Math.max(220, $("chart").clientWidth);
  chart = new uPlot(
    {
      width,
      height: 210,
      pxAlign: 1,
      legend: { show: false },
      padding: [14, 18, 0, 0],
      scales: { x: scale },
      series: [
        {},
        {
          label: description,
          stroke: "#116c60",
          width: 1.6,
          spanGaps: false,
          points: {
            size: 5,
            fill: "#116c60",
            filter: (u, series, show) =>
              show
                ? null
                : isolated.filter(
                    (i) => xs[i] >= u.scales.x.min && xs[i] <= u.scales.x.max,
                  ),
          },
        },
      ],
      axes: [
        {
          space: 136,
          size: 48,
          incrs: [
            1e-9, 1e-6, 0.001, 0.01, 0.1, 1, 5, 10, 30, 60, 300, 600, 900, 1800,
            3600, 10800, 21600, 43200, 86400, 604800, 2592000, 31536000,
            315360000,
          ],
          stroke: "#455856",
          grid: { show: false },
          values: (_, ticks) => ticks.map((v) => format(v).replace(/:00$/, "")),
        },
        { size: 64, stroke: "#455856", grid: { stroke: "#e4eae7" } },
      ],
      hooks: {
        setCursor: [
          (u) => {
            const p =
              u.cursor.idx == null ? points[0] : originals[u.cursor.idx];
            $("readout").textContent = p ? info(p) : "No observation";
          },
        ],
      },
    },
    [xs, ys],
    $("chart"),
  );
  $("readout").textContent = info(points[0]);
}
function resetDrawing() {
  mode = "cell";
  corner = null;
  preview?.remove();
  preview = null;
  $("map").classList.remove("drawing");
}
function redrawMark(point) {
  mark?.remove();
  mark = null;
  if (selection.area) {
    const [w, s, e, n] = selection.area;
    mark = L.rectangle(
      [
        [s, w],
        [n, e],
      ],
      { color: "#993a14", weight: 2, fillOpacity: 0.14, interactive: false },
    ).addTo(map);
  } else if (point)
    mark = L.circleMarker([point[1], point[0]], {
      radius: 6,
      color: "#a83e16",
      weight: 2,
      fillColor: "#fff",
      fillOpacity: 1,
      interactive: false,
    }).addTo(map);
}
function request() {
  const seq = ++sequence;
  clearChart();
  if (!active) return;
  status("Reading observations…");
  worker.postMessage({
    type: "query",
    seq,
    id: active.id,
    cadence,
    levels,
    year,
    ...selection,
  });
}
function chooseLocation(latlng) {
  if (!active?.gridded) return;
  if (mode === "rectangle") {
    if (!corner) {
      corner = latlng;
      note("Select the opposite corner of the rectangle.");
      return;
    }
    const bounds = L.latLngBounds(corner, latlng);
    selection = {
      area: [
        bounds.getWest(),
        bounds.getSouth(),
        bounds.getEast(),
        bounds.getNorth(),
      ],
    };
    resetDrawing();
    note("Area-weighted mean inside the selected rectangle.");
  } else {
    selection = { point: [latlng.lng, latlng.lat] };
    note("Click a grid cell or draw a rectangle.");
  }
  redrawMark(selection.point);
  request();
}
function drawLayers() {
  layers.clearLayers();
  extent = L.latLngBounds([]);
  const stations = new Map();
  for (const id of visible) {
    const d = registry.get(id);
    if (!d) continue;
    if (
      d.latitude != null &&
      d.longitude != null &&
      Math.abs(d.latitude) <= 90 &&
      Math.abs(d.longitude) <= 360
    ) {
      const key = JSON.stringify([d.provider, d.code]);
      if (!stations.has(key) || active?.id === id) stations.set(key, d);
    }
    for (const [w, s, e, n] of d.footprint) {
      const bounds = L.latLngBounds([s, w], [n, e]);
      extent.extend(bounds);
      const layer = L.rectangle(bounds, {
        color: active?.id === id ? "#15695e" : "#58978b",
        weight: 1.6,
        fillOpacity: 0.1,
      })
        .bindTooltip(textNode(d.provider + " · " + d.variable))
        .addTo(layers);
      layer.on("click", (ev) => {
        L.DomEvent.stopPropagation(ev);
        if (active?.id === id || mode === "rectangle")
          chooseLocation(ev.latlng);
        else emit({ type: "select", id });
      });
      if (id !== active?.id) layer.bringToBack();
    }
  }
  for (const d of stations.values()) {
    const xy = [d.latitude, ((((d.longitude + 180) % 360) + 360) % 360) - 180];
    extent.extend(xy);
    L.circleMarker(xy, {
      radius: 5,
      color: "#fff",
      weight: 1.5,
      fillColor: d.id === active?.id ? "#aa471a" : "#12685c",
      fillOpacity: 1,
      bubblingMouseEvents: false,
    })
      .bindTooltip(textNode([d.code, d.name].filter(Boolean).join(" · ")))
      .addTo(layers)
      .on("click", (ev) => {
        if (mode === "rectangle") chooseLocation(ev.latlng);
        else emit({ type: "select", id: d.id });
      });
  }
}
function fit() {
  if (extent?.isValid())
    map.fitBounds(extent, { padding: [26, 26], maxZoom: 11, animate: false });
}
function connect(listener) {
  emit = listener;
  map = L.map("map", { preferCanvas: true, attributionControl: true }).setView(
    [-15, -55],
    3,
  );
  map.attributionControl.setPrefix(false);
  map.attributionControl.addAttribution("Natural Earth");
  map.createPane("land");
  map.getPane("land").style.zIndex = 250;
  fetch("./land.json")
    .then((r) => {
      if (!r.ok) throw Error();
      return r.json();
    })
    .then((geo) =>
      L.geoJSON(geo, {
        pane: "land",
        style: {
          color: "#a8bcb4",
          weight: 0.8,
          fillColor: "#e3e9dd",
          fillOpacity: 1,
        },
        interactive: false,
      }).addTo(map),
    )
    .catch(() => note("The bundled basemap could not be loaded."));
  layers = L.layerGroup().addTo(map);
  map.on("click", (e) => chooseLocation(e.latlng));
  map.on("mousemove", (e) => {
    if (!corner) return;
    preview?.remove();
    preview = L.rectangle(L.latLngBounds(corner, e.latlng), {
      color: "#993a14",
      weight: 1,
      dashArray: "4 4",
      interactive: false,
    }).addTo(map);
  });
  new ResizeObserver(() => {
    map.invalidateSize();
    if (chart)
      chart.setSize({
        width: Math.max(220, $("chart").clientWidth),
        height: 210,
      });
  }).observe($("map"));
  $("folder").addEventListener("change", (e) => {
    const files = Array.from(e.target.files);
    if (!files.length) return;
    e.target.value = "";
    openCollection({ files });
  });
  if (
    window.webkit?.messageHandlers?.collection &&
    location.hash === "#collection"
  )
    openCollection({ base: new URL("./collection/", location.href).href });
}
function openCollection(input) {
  worker?.terminate();
  resetDrawing();
  clearChart();
  registry.clear();
  visible = [];
  active = null;
  selection = {};
  latestView = "";
  redrawMark();
  drawLayers();
  note("");
  emit({ type: "opening" });
  worker = new Worker("./reader.js");
  worker.onerror = (e) => {
    if (e.currentTarget !== worker) return;
    clearChart();
    status(e.message || "Collection reader failed.", true);
  };
  worker.onmessage = ({ data, currentTarget }) => {
    if (currentTarget !== worker) return;
    if (data.seq != null && data.seq !== sequence) return;
    if (data.type === "inventory") {
      registry = new Map(data.datasets.map((d) => [d.id, d]));
      latestView = "";
      emit(data);
    } else if (data.type === "result") {
      redrawMark(data.point);
      if (data.point && mode === "cell") {
        const [lon, lat] = data.point;
        note(
          "Cell center: " +
            lat.toFixed(4) +
            "° latitude, " +
            lon.toFixed(4) +
            "° longitude.",
        );
      } else if (selection.area && mode === "cell") {
        const [w, s, e, n] = selection.area.map((v) => v.toFixed(4));
        note(
          "Rectangle: " +
            s +
            "° to " +
            n +
            "° latitude, " +
            w +
            "° to " +
            e +
            "° longitude.",
        );
      }
      plot(data.points, data.description);
      emit({
        type: "result",
        analysis: {
          years: data.years,
          samples: data.points.length,
          description: data.description,
        },
      });
    } else if (data.type === "error") {
      clearChart();
      status(data.message, true);
    }
  };
  worker.postMessage({ type: "open", ...input });
}
window.chua = {
  connect,
  choose: () => {
    const desktop = window.webkit?.messageHandlers?.collection;
    if (desktop) desktop.postMessage("choose");
    else $("folder").click();
  },
  fit,
  rectangle: () => {
    resetDrawing();
    mode = "rectangle";
    $("map").classList.add("drawing");
    note("Select two corners on the map.");
  },
  cell: () => {
    resetDrawing();
    note("Click a grid cell.");
  },
  view(ids, id, c, selectedLevels, selectedYear) {
    if (!map) return;
    const signature = JSON.stringify([
      ids,
      id,
      c,
      selectedLevels,
      selectedYear,
    ]);
    if (signature === latestView) return;
    latestView = signature;
    const previous = active,
      first = !active,
      oldLevels = JSON.stringify(levels),
      oldYear = year;
    active = registry.get(id);
    visible = ids;
    cadence = c;
    year = selectedYear;
    levels = selectedLevels;
    drawLayers();
    if (first || active !== previous) fit();
    if (
      active === previous &&
      !first &&
      oldYear === year &&
      oldLevels === JSON.stringify(levels)
    )
      return;
    if (active !== previous) {
      selection = {};
      resetDrawing();
      redrawMark();
      note(
        active?.gridded
          ? "Click a grid cell or draw a rectangle."
          : active?.code && active.latitude == null
            ? "Station coordinates are unavailable."
            : "",
      );
    }
    if (active) request();
    else {
      ++sequence;
      clearChart();
    }
  },
};
