import { GridLayer } from "./grid-layer.mjs";
import { calendarDate, isPrecipitation } from "./analysis.mjs";

// Leaflet and uPlot own only their DOM containers. Dioxus owns selection controls and results.
let emit,
  map,
  layers,
  mark,
  preview,
  chart,
  gridLayer,
  worker,
  sequence = 0;
let anaInspection, anaModule, collectionBase;
let registry = new Map(),
  visible = [],
  active,
  cadence,
  timeWindow,
  levels = {},
  mode = "cell",
  corner;
let selection = {},
  latestView = "",
  extent;
let seriesPoints = [],
  frameLabel,
  framePoint;
let fitOnOpen = false;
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
  $("gauging-key").hidden = true;
  $("chart").replaceChildren();
}
function pointText(p) {
  if (!p) return "No observation";
  const value =
    p.value === null
      ? "Missing"
      : p.value.toLocaleString(undefined, { maximumSignificantDigits: 9 }) +
        " " +
        active.units;
  const area = selection.area
    ? "  ·  " + (100 * p.fraction).toFixed(1) + "% valid area"
    : "";
  return p.label + "  ·  " + value + area;
}
function plot(points, description, window) {
  clearChart();
  if (!points.length) {
    $("chart").textContent = "No samples for this selection.";
    return;
  }
  const origin = points[0].key,
    xs = [],
    ys = [],
    originals = [];
  const seconds = (key) => Number(key - origin) / 1e9;
  const gap = (key) => {
    xs.push(seconds(key));
    ys.push(null);
    originals.push(null);
  };
  const step = cadence ? BigInt(cadence) * 1000000000n : null;
  if (window.start != null && step && origin - window.start >= step)
    gap(window.start);
  for (let i = 0; i < points.length; i++) {
    const p = points[i];
    if (i && step && p.key - points[i - 1].key > step)
      gap((p.key + points[i - 1].key) / 2n);
    xs.push(seconds(p.key));
    ys.push(p.value);
    originals.push(p);
  }
  if (window.end != null && step && window.end - points.at(-1).key > step)
    gap(window.end - 1n);
  // Keep isolated valid observations visible even when dense lines hide point markers.
  const isolated = [];
  for (let i = 0; i < ys.length; i++) {
    if (ys[i] != null && ys[i - 1] == null && ys[i + 1] == null)
      isolated.push(i);
  }
  const format = (sec) =>
    calendarDate(origin + BigInt(Math.round(sec * 1e9))).toISOString();
  const dataset = active;
  const precipitation = isPrecipitation(dataset);
  const dateAxis = active.time_kind === "calendar_date";
  const spacing = xs.length > 1 ? xs[1] - xs[0] : null;
  const pad = precipitation
    ? (cadence ?? spacing ?? (dateAxis ? 86400 : 2)) / 2
    : dateAxis ? 43200 : 1;
  const scale =
    precipitation
      ? { time: false, range: (_, min, max) => [min - pad, max + pad] }
      : xs.length === 1
      ? { time: false, range: () => [-pad, pad] }
      : { time: false };
  const markers = () => anaInspection?.markers(dataset, origin) ?? [];
  const visibleMarkers = (min, max) =>
    markers().filter(({ x }) => x >= min && x <= max);
  const [plotStart, plotEnd] =
    xs.length === 1 ? [-pad, pad] : [xs[0], xs.at(-1)];
  const width = Math.max(220, $("chart").clientWidth);
  chart = new uPlot(
    {
      width,
      height: 210,
      pxAlign: 1,
      legend: { show: false },
      padding: [14, 18, 0, 0],
      scales: {
        x: scale,
        y:
          dataset.provider === "ana" &&
          ["water_level", "discharge"].includes(dataset.variable)
            ? {
                range: (_, min, max) => {
                  const gaugeValues = visibleMarkers(plotStart, plotEnd).map(
                    ({ y }) => y,
                  );
                  const lo = Math.min(min ?? Infinity, ...gaugeValues);
                  const hi = Math.max(max ?? -Infinity, ...gaugeValues);
                  return lo <= hi
                    ? uPlot.rangeNum(lo, hi, 0.1, true)
                    : [null, null];
                },
              }
            : precipitation
              ? { range: (_, min, max) => uPlot.rangeNum(Math.min(0, min), Math.max(0, max), 0.1, true) }
              : {},
      },
      series: [
        {},
        {
          label: description,
          ...(precipitation
            ? { fill: "#176ca3", paths: uPlot.paths.bars({ size: [0.82, 38] }), fillTo: () => 0 }
            : { stroke: "#116c60" }),
          width: precipitation ? 0 : 1.6,
          spanGaps: false,
          points: {
            show: precipitation ? false : undefined,
            size: 5,
            fill: "#116c60",
            filter: (u, series, show) =>
              precipitation || show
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
          incrs: dateAxis
            ? [86400, 604800, 2592000, 31536000, 315360000]
            : [
                1e-9, 1e-6, 0.001, 0.01, 0.1, 1, 5, 10, 30, 60, 300, 600, 900,
                1800, 3600, 10800, 21600, 43200, 86400, 604800, 2592000,
                31536000, 315360000,
              ],
          stroke: "#455856",
          grid: { show: false },
          values: (_, ticks) =>
            ticks.map((v) =>
              dateAxis
                ? format(v).slice(0, 10)
                : format(v).slice(0, 19).replace("T", " ").replace(/:00$/, ""),
            ),
        },
        { size: 64, stroke: "#455856", grid: { stroke: "#e4eae7" } },
      ],
      hooks: {
        draw: [
          (u) => {
            if (!framePoint) return;
            const x = u.valToPos(seconds(framePoint.key), "x", true);
            const { left, top, width, height } = u.bbox;
            if (x < left || x > left + width) return;
            u.ctx.save();
            u.ctx.strokeStyle = "#a83e16";
            u.ctx.beginPath();
            u.ctx.moveTo(x, top);
            u.ctx.lineTo(x, top + height);
            u.ctx.stroke();
            u.ctx.restore();
          },
          (u) => {
            const visible = visibleMarkers(u.scales.x.min, u.scales.x.max);
            $("gauging-key").hidden = !visible.length;
            if (visible.length) anaModule.drawGaugings(u, visible);
          },
        ],
        setCursor: [
          (u) => {
            const p =
              u.cursor.idx == null
                ? (framePoint ?? points[0])
                : originals[u.cursor.idx];
            $("readout").textContent = pointText(p);
          },
        ],
      },
    },
    [xs, ys],
    $("chart"),
  );
  $("readout").textContent = pointText(framePoint ?? points[0]);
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
  seriesPoints = [];
  framePoint = null;
  gridLayer.clear();
  if (!active) return;
  status("Reading observations…");
  worker.postMessage({
    type: "query",
    seq,
    id: active.id,
    cadence,
    levels,
    window: timeWindow,
    ...selection,
  });
}
function requestFrame() {
  if (!active?.gridded || !framePoint) return;
  gridLayer.clear("Reading grid frame…");
  const b = map.getBounds();
  worker.postMessage({
    type: "frame",
    seq: ++sequence,
    id: active.id,
    key: framePoint.key,
    levels,
    bounds: [b.getWest(), b.getSouth(), b.getEast(), b.getNorth()],
  });
}
function selectFrame(index) {
  const point = seriesPoints[index];
  if (!active?.gridded || !point) return;
  framePoint = point;
  frameLabel = point.label;
  emit({ type: "frame", frame: { index, label: frameLabel } });
  chart?.redraw(false, false);
  $("readout").textContent = pointText(point);
  requestFrame();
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
  import("./ana-inspection.mjs").then((module) => {
    anaModule = module;
    anaInspection = module.createAnaInspection($("ana-inspection"), () => {
      if (
        active?.provider === "ana" &&
        ["water_level", "discharge"].includes(active.variable)
      )
        chart?.setData(chart.data);
    });
    anaInspection.open(collectionBase);
    anaInspection.catalog([...registry.values()]);
    anaInspection.update(active, timeWindow);
  });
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
  gridLayer = new GridLayer(map, $("frame-detail"), $("frame-readout"));
  map.on("movestart", () => {
    if (!framePoint) return;
    ++sequence;
    gridLayer.clear();
  });
  map.on("moveend", requestFrame);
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
    if (!map.getContainer().clientWidth) return;
    map.invalidateSize({ pan: false });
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
  if (location.hash === "#collection")
    openCollection({ base: new URL("./collection/", location.href).href });
}
function openCollection(input) {
  collectionBase = input.base;
  anaInspection?.open(collectionBase);
  worker?.terminate();
  resetDrawing();
  clearChart();
  gridLayer.clear();
  registry.clear();
  visible = [];
  active = null;
  seriesPoints = [];
  framePoint = null;
  frameLabel = null;
  selection = {};
  latestView = "";
  fitOnOpen = true;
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
      anaInspection?.catalog(data.datasets);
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
      seriesPoints = data.points;
      plot(seriesPoints, data.description, data.window);
      emit({
        type: "result",
        analysis: {
          years: data.years,
          coverage_by_day: cadence == null,
          samples: data.points.length,
          missing: data.points.filter((p) => p.value === null).length,
          description: data.description,
        },
      });
      if (active.gridded && seriesPoints.length)
        selectFrame(
          Math.max(
            0,
            seriesPoints.findIndex((p) => p.label === frameLabel),
          ),
        );
    } else if (data.type === "frame") {
      gridLayer.draw(data, active.units);
    } else if (data.type === "error") {
      if (data.request === "frame") gridLayer.clear(data.message);
      else {
        clearChart();
        status(data.message, true);
      }
    }
  };
  worker.postMessage({ type: "open", ...input });
}
window.chua = {
  connect,
  choose: () => $("folder").click(),
  fit,
  selectFrame,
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
  view(ids, id, c, selectedLevels, window) {
    if (!map) return;
    const signature = JSON.stringify([ids, id, c, selectedLevels, window]);
    if (signature === latestView) return;
    latestView = signature;
    const previous = active,
      oldLevels = JSON.stringify(levels),
      oldWindow = JSON.stringify(timeWindow);
    active = registry.get(id);
    visible = ids;
    cadence = c;
    timeWindow = window;
    levels = selectedLevels;
    anaInspection?.update(active, timeWindow);
    drawLayers();
    if (fitOnOpen && active) {
      fitOnOpen = false;
      fit();
    }
    if (
      active && active === previous &&
      oldWindow === JSON.stringify(timeWindow) &&
      oldLevels === JSON.stringify(levels)
    )
      return;
    if (active !== previous) {
      selection = {};
      frameLabel = null;
      framePoint = null;
      resetDrawing();
      redrawMark();
      note(
        active?.gridded
          ? "Click a grid cell or draw a rectangle."
          : active?.code &&
              (active.latitude == null || active.longitude == null)
            ? "Station coordinates are unavailable."
            : "",
      );
    }
    if (active) request();
    else {
      ++sequence;
      clearChart();
      gridLayer.clear();
      if (previous) status("");
    }
  },
};
