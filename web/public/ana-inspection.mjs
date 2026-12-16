// The native server supplies typed, source-windowed records for one ANA station.
import { nativeTime } from "./analysis.mjs";

const colors = ["#a83e16", "#215b99", "#714b9c", "#97650b", "#1c7969"];
const spotColor = "#a83e16";
const number = new Intl.NumberFormat(undefined, {
  maximumSignificantDigits: 6,
});
const sourceLabel = (source) =>
  source === "mdb-csv" ? "MDB CSV" : "HidroWeb CSV";
const show = (value) => (value == null || value === "" ? "—" : String(value));
const element = (name, value = "") => {
  const node = document.createElement(name);
  node.textContent = value;
  return node;
};
const message = (text) => {
  const node = element("p", text);
  node.className = "map-note";
  return node;
};
function dropdown(text, items, onChange) {
  const label = element("label", text);
  const select = element("select");
  items.forEach((item, index) => {
    const option = element("option", item);
    option.value = String(index);
    select.append(option);
  });
  select.onchange = () => onChange(Number(select.value));
  label.append(select);
  return { label, select };
}
function sourceFields(fields) {
  const details = element("details");
  const summary = element("summary", "Source fields");
  details.append(summary);
  details.addEventListener("toggle", () => {
    if (!details.open || details.childElementCount > 1) return;
    const list = element("dl");
    for (const [name, value] of Object.entries(fields)) {
      list.append(element("dt", name), element("dd", show(value)));
    }
    details.append(list);
  });
  return details;
}
function table(headers, rows) {
  const wrap = element("div");
  wrap.className = "table-scroll";
  const grid = element("table");
  const head = element("thead");
  const body = element("tbody");
  const titles = element("tr");
  for (const name of headers) {
    const cell = element("th", name);
    cell.scope = "col";
    titles.append(cell);
  }
  head.append(titles);
  for (const values of rows) {
    const row = element("tr");
    for (const value of values) {
      const cell = element("td");
      cell.append(value instanceof Node ? value : show(value));
      row.append(cell);
    }
    body.append(row);
  }
  grid.append(head, body);
  wrap.append(grid);
  return wrap;
}

export function groupCurves(segments) {
  const groups = new Map();
  for (const row of segments) {
    const inserted = row.fields.DataIns ?? "";
    const revised = row.fields.DataAlt ?? "";
    const key = JSON.stringify([
      row.source,
      row.start,
      row.end,
      row.consistency,
      inserted,
      revised,
    ]);
    if (!groups.has(key)) {
      const dates = row.start + (row.end ? " through " + row.end : " onward");
      const consistency = row.consistency
        ? " · Consistency " + row.consistency
        : "";
      const publication = revised || inserted;
      const version = publication ? " · " + publication : "";
      groups.set(key, {
        label: dates + " · " + sourceLabel(row.source) + consistency + version,
        segments: [],
      });
    }
    groups.get(key).segments.push(row);
  }
  return [...groups.values()].map((group) => {
    group.segments.sort((a, b) =>
      a.number.localeCompare(b.number, undefined, { numeric: true }),
    );
    return group;
  });
}

export function segmentTrace(row) {
  if (row.curve_type !== "1" || row.equation_type !== "1") return [];
  const { stage_min_cm: min, stage_max_cm: max, a, h0, n } = row;
  if (![min, max, a, h0, n].every(Number.isFinite)) return [];
  const first = Math.max(min, 100 * h0);
  if (first > max) return [];
  return Array.from({ length: 81 }, (_, i) => {
    const stage = first + ((max - first) * i) / 80;
    return [stage, powerDischarge(row, stage)];
  }).filter(([, discharge]) => Number.isFinite(discharge));
}

function powerDischarge(row, stage) {
  return row.a * Math.max(0, stage / 100 - row.h0) ** row.n;
}

export function curvePrediction(segments, stage) {
  const candidates = segments.filter((row) =>
    row.curve_type === "1" && row.equation_type === "1" &&
    [row.stage_min_cm, row.stage_max_cm, row.a, row.h0, row.n].every(Number.isFinite) &&
    stage >= row.stage_min_cm && stage <= row.stage_max_cm && stage >= 100 * row.h0,
  );
  // At a shared bound, prefer the segment that begins at that stage.
  const applicable = candidates.filter((row) =>
    row.stage_max_cm !== stage ||
    !candidates.some((other) => other !== row && other.stage_min_cm === stage),
  );
  if (applicable.length !== 1) return null;
  const [row] = applicable;
  const value = powerDischarge(row, stage);
  return Number.isFinite(value) ? { value, segment: row.number } : null;
}

export function curveGaugings(rows, segment) {
  return rows.filter(
    (row) =>
      (!segment ||
        (row.date >= segment.start &&
          (!segment.end || row.date <= segment.end))) &&
      Number.isFinite(row.stage_cm) &&
      Number.isFinite(row.discharge_m3_s),
  );
}

function ticks(lo, hi, intervals) {
  const spacing = (hi - lo) / intervals;
  const magnitude = 10 ** Math.floor(Math.log10(spacing));
  const step =
    magnitude * [1, 2, 2.5, 5, 10].find((n) => n * magnitude >= spacing);
  const first = Math.ceil(lo / step);
  const count = Math.floor(hi / step) - first + 1;
  return Array.from(
    { length: Math.min(intervals + 1, count) },
    (_, i) => (first + i) * step,
  );
}

function plotBounds(points) {
  const usable = points.filter(
    ([x, y]) => Number.isFinite(x) && Number.isFinite(y),
  );
  if (!usable.length) return null;
  const [xmin, xmax, ymin, ymax] = usable.reduce(
    ([loX, hiX, loY, hiY], [x, y]) => [
      Math.min(loX, x),
      Math.max(hiX, x),
      Math.min(loY, y),
      Math.max(hiY, y),
    ],
    [Infinity, -Infinity, Infinity, -Infinity],
  );
  const dx = xmax - xmin || Math.max(1, Math.abs(xmin) * 0.1);
  const dy = ymax - ymin || Math.max(1, Math.abs(ymin) * 0.1);
  return [xmin - dx * 0.045, xmax + dx * 0.045, ymin - dy * 0.06, ymax + dy * 0.06];
}

function plot(title, xAxis, yAxis, lines, dots = [], dotColor = spotColor, options = {}) {
  const full = plotBounds([...lines.flatMap((line) => line.points), ...dots]);
  if (!full) return null;
  const canvas = element("canvas");
  canvas.setAttribute("role", "img");
  canvas.setAttribute("aria-label", title + " · " + xAxis + " · " + yAxis);
  canvas.className = "ana-plot";
  let domain = full, projection, drag, selected;
  const readout = message("Hover over a gauging or curve. Drag over an area to zoom.");
  const reset = element("button", "Reset zoom");
  reset.type = "button";
  reset.disabled = true;
  const focus = element("button", "Focus on gaugings");
  focus.type = "button";
  const draw = () => {
    const width = canvas.clientWidth;
    if (width < 1) return;
    const height = canvas.clientHeight;
    const scale = devicePixelRatio || 1;
    if (canvas.width !== Math.round(width * scale)) canvas.width = Math.round(width * scale);
    if (canvas.height !== Math.round(height * scale)) canvas.height = Math.round(height * scale);
    const ctx = canvas.getContext("2d");
    ctx.setTransform(scale, 0, 0, scale, 0, 0);
    ctx.clearRect(0, 0, width, height);
    const [loX, hiX, loY, hiY] = domain;
    const left = Math.min(width / 3, 101),
      right = width - 18;
    const top = 14,
      bottom = height - 46;
    const posX = (x) => left + ((right - left) * (x - loX)) / (hiX - loX);
    const posY = (y) => bottom - ((bottom - top) * (y - loY)) / (hiY - loY);
    projection = { left, right, top, bottom, posX, posY };
    ctx.font = "11px system-ui, sans-serif";
    ctx.fillStyle = "#455856";
    ctx.strokeStyle = "#e4eae7";
    ctx.beginPath();
    ctx.textAlign = "right";
    for (const value of ticks(loY, hiY, 4)) {
      const y = posY(value);
      ctx.moveTo(left, y);
      ctx.lineTo(right, y);
      ctx.fillText(number.format(value), left - 8, y + 4);
    }
    ctx.textAlign = "center";
    for (const value of ticks(loX, hiX, width < 360 ? 3 : 5)) {
      const label = (options.xFormat ?? number.format)(value);
      const half = ctx.measureText(label).width / 2;
      const x = Math.max(half + 2, Math.min(width - half - 2, posX(value)));
      ctx.fillText(label, x, bottom + 17);
    }
    ctx.stroke();
    ctx.strokeStyle = "#455856";
    ctx.beginPath();
    ctx.moveTo(left, top);
    ctx.lineTo(left, bottom);
    ctx.lineTo(right, bottom);
    ctx.stroke();
    ctx.fillText(xAxis, (left + right) / 2, height - 10);
    ctx.save();
    ctx.translate(12, (top + bottom) / 2);
    ctx.rotate(-Math.PI / 2);
    ctx.fillText(yAxis, 0, 0);
    ctx.restore();
    ctx.save();
    ctx.beginPath();
    ctx.rect(left, top, right - left, bottom - top);
    ctx.clip();
    if (options.zero && loY < 0 && hiY > 0) {
      ctx.strokeStyle = "#687b75";
      ctx.setLineDash([4, 3]);
      ctx.beginPath();
      ctx.moveTo(left, posY(0));
      ctx.lineTo(right, posY(0));
      ctx.stroke();
      ctx.setLineDash([]);
    }
    for (const { color, points } of lines) {
      ctx.strokeStyle = color;
      ctx.lineWidth = 2;
      ctx.beginPath();
      let previous = false;
      for (const [x, y] of points) {
        if (!Number.isFinite(x) || !Number.isFinite(y)) {
          previous = false;
          continue;
        }
        if (previous) ctx.lineTo(posX(x), posY(y));
        else ctx.moveTo(posX(x), posY(y));
        previous = true;
      }
      ctx.stroke();
    }
    ctx.fillStyle = dotColor;
    for (const [x, y] of dots) {
      ctx.beginPath();
      ctx.arc(posX(x), posY(y), 3, 0, Math.PI * 2);
      ctx.fill();
    }
    if (selected) {
      ctx.strokeStyle = "#233b36";
      ctx.lineWidth = 1.5;
      ctx.beginPath();
      ctx.arc(posX(selected[0]), posY(selected[1]), 6, 0, Math.PI * 2);
      ctx.stroke();
    }
    if (drag) {
      const [x, y] = drag.start, [endX, endY] = drag.end;
      ctx.fillStyle = "#116c6033";
      ctx.fillRect(x, y, endX - x, endY - y);
    }
    ctx.restore();
  };
  if (options.interactive) {
    canvas.classList.add("ana-plot-interactive");
    const dotBounds = plotBounds(dots);
    focus.hidden = !dotBounds || !lines.some((line) => line.points.length);
    const pointAt = (event) => {
      const { left, top } = canvas.getBoundingClientRect();
      const { left: x, right, top: y, bottom } = projection;
      return [
        Math.max(x, Math.min(right, event.clientX - left)),
        Math.max(y, Math.min(bottom, event.clientY - top)),
      ];
    };
    const inspect = (event) => {
      const [x, y] = pointAt(event);
      const { posX, posY } = projection;
      const nearest = (points) => {
        let result, distance = 14 ** 2;
        for (const point of points) {
          const [px, py] = point;
          if (px < domain[0] || px > domain[1] || py < domain[2] || py > domain[3]) continue;
          const d = (posX(px) - x) ** 2 + (posY(py) - y) ** 2;
          if (d < distance) { result = point; distance = d; }
        }
        return result;
      };
      selected = nearest(dots);
      if (!selected) {
        for (const line of lines) {
          const match = nearest(line.points);
          if (!match) continue;
          selected = [...match, `Segment ${line.name} · ${number.format(match[0])} cm · ${number.format(match[1])} m³/s`];
          break;
        }
      }
      readout.textContent = selected?.[2] ?? "Hover over a gauging or curve. Drag over an area to zoom.";
      draw();
    };
    canvas.onpointermove = (event) => {
      if (!projection) return;
      if (drag) {
        drag.end = pointAt(event);
        draw();
      } else inspect(event);
    };
    canvas.onpointerdown = (event) => {
      if (!projection || event.button !== 0) return;
      const point = pointAt(event);
      drag = { start: point, end: point };
      canvas.setPointerCapture(event.pointerId);
    };
    canvas.onpointerup = (event) => {
      if (!drag) return;
      const [x0, y0] = drag.start, [x1, y1] = pointAt(event);
      drag = null;
      if (Math.abs(x1 - x0) >= 8 && Math.abs(y1 - y0) >= 8) {
        const { left, right, top, bottom } = projection;
        const [loX, hiX, loY, hiY] = domain;
        const x = (pixel) => loX + (hiX - loX) * (pixel - left) / (right - left);
        const y = (pixel) => hiY - (hiY - loY) * (pixel - top) / (bottom - top);
        domain = [x(Math.min(x0, x1)), x(Math.max(x0, x1)), y(Math.max(y0, y1)), y(Math.min(y0, y1))];
        reset.disabled = false;
      }
      inspect(event);
    };
    canvas.onpointercancel = () => { drag = null; draw(); };
    focus.onclick = () => { domain = dotBounds; selected = null; reset.disabled = false; draw(); };
    reset.onclick = () => { domain = full; selected = null; reset.disabled = true; draw(); };
  }
  const resize = new ResizeObserver(draw);
  resize.observe(canvas);
  return { canvas, readout, focus, reset, destroy: () => resize.disconnect() };
}

function gaugingTable(rows) {
  if (!rows.length) return message("No spot gaugings in the selected window.");
  return table(
    [
      "Date",
      "Time",
      "Measurement",
      "Consistency",
      "Stage (cm)",
      "Discharge (m³/s)",
      "Area (m²)",
      "Width (m)",
      "Velocity (m/s)",
      "Depth (m)",
      "Instrument code",
      "Source",
      "",
    ],
    rows.map((row) => [
      row.date,
      row.time,
      row.number,
      row.consistency,
      row.stage_cm,
      row.discharge_m3_s,
      row.wetted_area_m2,
      row.width_m,
      row.mean_velocity_m_s,
      row.depth_m,
      row.instrument,
      sourceLabel(row.source),
      sourceFields(row.fields),
    ]),
  );
}

function ratingTable(rows, lines) {
  return table(
    [
      "Segment",
      "Min (cm)",
      "Max (cm)",
      "Equation type",
      "A",
      "H₀",
      "N",
      "A₀",
      "A₁",
      "A₂",
      "A₃",
      "Plot",
      "",
    ],
    rows.map((row, i) => {
      const { color, points } = lines[i];
      const key = element(
        "span",
        points.length ? "Power equation" : "Source record",
      );
      if (points.length) {
        key.className = "ana-curve-key";
        key.style.setProperty("--curve-color", color);
      }
      return [
        row.number,
        row.stage_min_cm,
        row.stage_max_cm,
        row.equation_type,
        row.a,
        row.h0,
        row.n,
        ...row.polynomial,
        key,
        sourceFields(row.fields),
      ];
    }),
  );
}

function surveyLabel(row) {
  const ref = row.number || row.fields.RegistroID || row.id;
  return row.date + " · Survey " + ref + " · " + sourceLabel(row.source);
}

function chartMarkers(rows, dataset, origin) {
  if (dataset?.provider !== "ana" || dataset.time_kind === "offset_timestamps")
    return [];
  const valueField =
    dataset.variable === "water_level" && dataset.units === "cm"
      ? "stage_cm"
      : dataset.variable === "discharge" && dataset.units === "m3/s"
        ? "discharge_m3_s"
        : null;
  if (!valueField) return [];
  return rows.flatMap((row) => {
    if (!Number.isFinite(row[valueField])) return [];
    const label =
      dataset.time_kind === "calendar_date"
        ? row.date
        : row.time
          ? row.date + "T" + row.time
          : null;
    if (!label) return [];
    return [
      {
        x: Number(nativeTime(label, dataset.time_kind) - origin) / 1e9,
        y: row[valueField],
      },
    ];
  });
}

export function drawGaugings(chart, markers) {
  const { ctx, bbox, scales } = chart;
  ctx.save();
  ctx.beginPath();
  ctx.rect(bbox.left, bbox.top, bbox.width, bbox.height);
  ctx.clip();
  ctx.fillStyle = spotColor;
  for (const { x, y } of markers) {
    if (x < scales.x.min || x > scales.x.max) continue;
    ctx.beginPath();
    ctx.arc(
      chart.valToPos(x, "x", true),
      chart.valToPos(y, "y", true),
      4 * devicePixelRatio,
      0,
      Math.PI * 2,
    );
    ctx.fill();
  }
  ctx.restore();
}

export function createAnaInspection(host, refreshSeries) {
  const shortcut = document.getElementById("ana-curve-shortcut");
  let endpoint,
    stations,
    dataset,
    window = {},
    station,
    fallback,
    data;
  let request, surveyRequest, curveRequest, inventoryRequest, activePlot;
  let tab = "Spot gaugings",
    current = "",
    allCurveDates = true;
  shortcut.onclick = () => {
    tab = "Rating curves";
    const button = host.querySelector('[data-ana-tab="Rating curves"]');
    button?.click();
    host.scrollIntoView({ block: "start" });
  };

  function reset() {
    request?.abort();
    surveyRequest?.abort();
    curveRequest?.abort();
    activePlot?.destroy();
    activePlot = null;
    data = null;
    host.replaceChildren();
  }

  async function get(route, params, signal) {
    const url = new URL(route, endpoint);
    url.search = new URLSearchParams(params);
    const response = await fetch(url, { signal });
    if (!response.ok) throw Error(await response.text());
    return response.json();
  }

  function open(base) {
    reset();
    endpoint = base && new URL("../api/ana-inspection/", base);
    stations = null;
    dataset = null;
    current = "";
    fallback = null;
    allCurveDates = true;
    host.hidden = true;
    shortcut.hidden = true;
    inventoryRequest?.abort();
    if (!endpoint) return;
    inventoryRequest = new AbortController();
    const { signal } = inventoryRequest;
    get("stations", {}, signal)
      .then((codes) => {
        if (signal.aborted) return;
        stations = codes;
        shortcut.hidden = !codes.length;
        select();
      })
      .catch((error) => {
        if (signal.aborted || error.name === "AbortError") return;
        host.hidden = false;
        host.replaceChildren(
          element("h2", "ANA station inspection"),
          message(error.message),
        );
      });
  }

  function update(active, bounds) {
    dataset = active;
    window = bounds ?? {};
    select();
  }

  function select() {
    if (!stations) return;
    const attached = dataset?.provider === "ana" && stations.includes(dataset.code) && dataset.code;
    station = attached || fallback || stations[0];
    const signature = JSON.stringify([attached, station, window]);
    if (current === signature) return;
    current = signature;
    reset();
    host.hidden = !station;
    refreshSeries();
    if (!station) return;
    const heading = element("h2", "ANA station inspection");
    host.append(heading);
    if (attached) {
      host.append(message([station, dataset.name].filter(Boolean).join(" · ")));
    } else {
      const picker = dropdown("ANA station", stations, (index) => {
        fallback = stations[index];
        select();
      });
      picker.select.value = String(stations.indexOf(station));
      host.append(picker.label);
    }
    const body = element("div");
    host.append(body);
    if (window.start && window.end && window.start > window.end) {
      body.replaceChildren(message("Start date follows end date."));
      return;
    }
    body.replaceChildren(message("Loading ANA records…"));
    request = new AbortController();
    const params = { station };
    if (window.start) params.start = window.start;
    if (window.end) params.end = window.end;
    const { signal } = request;
    get("records", params, signal)
      .then((result) => {
        if (signal.aborted) return;
        data = result;
        render(body);
        refreshSeries();
      })
      .catch((error) => {
        if (!signal.aborted && error.name !== "AbortError")
          body.replaceChildren(message(error.message));
      });
  }

  function render(body) {
    const labels = [
      ["Spot gaugings", `Spot gaugings (${data.gaugings.length})`],
      ["Rating curves", "Rating curves"],
      ["Cross sections", `Cross sections (${data.surveys.length})`],
    ];
    const nav = element("div");
    nav.className = "ana-tabs";
    const content = element("div");
    for (const [name, label] of labels) {
      const button = element("button", label);
      button.type = "button";
      button.dataset.anaTab = name;
      button.setAttribute("aria-pressed", String(name === tab));
      button.onclick = () => {
        tab = name;
        render(body);
        body.querySelector(`[data-ana-tab="${name}"]`)?.focus();
      };
      nav.append(button);
    }
    body.replaceChildren(nav, content);
    activePlot?.destroy();
    activePlot = null;
    surveyRequest?.abort();
    curveRequest?.abort();
    if (tab === "Spot gaugings") content.append(gaugingTable(data.gaugings));
    if (tab === "Rating curves") renderCurves(content);
    if (tab === "Cross sections") renderSurveys(content);
  }

  function renderCurves(content) {
    const details = element("div");
    const controls = element("div");
    controls.className = "ana-curve-controls";
    const panel = element("div");
    const scope = dropdown("Curve dates", ["All available dates", "Dashboard date window"], (index) => {
      allCurveDates = index === 0;
      load();
    });
    scope.select.value = allCurveDates ? "0" : "1";
    content.append(scope.label, panel);
    const load = async () => {
      curveRequest?.abort();
      activePlot?.destroy();
      activePlot = null;
      panel.replaceChildren(message("Loading rating curves…"));
      curveRequest = new AbortController();
      const { signal } = curveRequest;
      try {
        const records = allCurveDates && (window.start || window.end)
          ? await get("records", { station }, signal)
          : data;
        if (!signal.aborted) showRecords(records);
      } catch (error) {
        if (!signal.aborted) panel.replaceChildren(message(error.message));
      }
    };

    function showRecords(records) {
      const groups = groupCurves(records.rating_segments);
      if (!groups.length) {
        panel.replaceChildren(message("No published curves in this date window."));
        return;
      }
      const preferred = groups.findLastIndex(({ segments }) =>
        segments.some((row) => segmentTrace(row).length) &&
        curveGaugings(records.gaugings, segments[0]).length,
      );
      let index = Math.max(0, preferred), mode = 0;
      const picker = dropdown("Published validity", groups.map(({ label }) => label), (value) => {
        index = value;
        draw();
      });
      picker.select.value = String(index);
      const view = dropdown("Chart", ["Stage–discharge", "Residual vs stage", "Residual over time"], (value) => {
        mode = value;
        draw();
      });
      controls.replaceChildren(picker.label, view.label);
      panel.replaceChildren(controls, details);

      function draw() {
        activePlot?.destroy();
        activePlot = null;
        const { segments } = groups[index];
        const observations = curveGaugings(records.gaugings, segments[0]).map((row) => {
          const prediction = curvePrediction(segments, row.stage_cm);
          const error = prediction == null ? null : row.discharge_m3_s - prediction.value;
          return { row, prediction, error };
        });
        const lines = segments.map((row, i) => ({
          name: row.number, color: colors[i % colors.length], points: segmentTrace(row),
        }));
        const dots = observations.flatMap(({ row, prediction, error }) => {
          if (mode && error == null) return [];
          const when = [row.date, row.time].filter(Boolean).join(" ");
          const detail = `${when} · ${number.format(row.stage_cm)} cm · Measured ${number.format(row.discharge_m3_s)} m³/s`
            + (prediction ? ` · Segment ${prediction.segment} · Curve ${number.format(prediction.value)} m³/s · Residual ${number.format(error)} m³/s` : "");
          const x = mode === 2 ? Date.parse(row.date + "T00:00:00Z") / 86400000 : row.stage_cm;
          return [[x, mode ? error : row.discharge_m3_s, detail]];
        });
        const xFormat = mode === 2
          ? (day) => new Date(Math.round(day) * 86400000).toISOString().slice(0, 10)
          : undefined;
        activePlot = plot(
          mode ? "Discharge residuals" : "Stage–discharge scatter and published segments",
          mode === 2 ? "Source date" : "Stage (cm)",
          mode ? "Observed − curve (m³/s)" : "Discharge (m³/s)",
          mode ? [] : lines,
          dots,
          spotColor,
          { interactive: true, zero: mode !== 0, xFormat },
        );
        details.replaceChildren();
        if (activePlot) {
          const actions = element("div");
          actions.className = "actions";
          actions.append(activePlot.focus, activePlot.reset);
          details.append(actions, activePlot.canvas, activePlot.readout);
        }
        else if (mode) details.append(message("No gaugings match a plottable segment in this validity period."));
        details.append(message(`${observations.length} spot gaugings · ${observations.filter(({ prediction }) => prediction).length} matched to plotted segments`));
        if (lines.some((line) => line.points.length)) {
          details.append(message("Power equations use stage and H₀ in metres."));
        }
        details.append(ratingTable(segments, lines));
        const readings = element("details");
        readings.append(element("summary", "Measurements and residuals"));
        readings.addEventListener("toggle", () => {
          if (!readings.open || readings.childElementCount > 1) return;
          readings.append(table(
            ["Date", "Time", "Stage (cm)", "Observed (m³/s)", "Segment", "Curve (m³/s)", "Residual (m³/s)"],
            observations.map(({ row, prediction, error }) => [
              row.date, row.time, row.stage_cm, row.discharge_m3_s, prediction?.segment,
              prediction ? number.format(prediction.value) : null,
              error == null ? null : number.format(error),
            ]),
          ));
        });
        details.append(readings);
      }
      draw();
    }
    load();
  }

  function renderSurveys(content) {
    if (!data.surveys.length) {
      content.append(message("No surveys in the selected window."));
      return;
    }
    const details = element("div");
    const showSurvey = async (index) => {
      surveyRequest?.abort();
      activePlot?.destroy();
      activePlot = null;
      const survey = data.surveys[index];
      surveyRequest = new AbortController();
      const { signal } = surveyRequest;
      details.replaceChildren(
        sourceFields(survey.fields),
        message("Loading survey points…"),
      );
      try {
        const points = await get(
          "points",
          { station, source: survey.source, survey: survey.id },
          signal,
        );
        if (signal.aborted) return;
        details.lastChild.remove();
        if (!points.length) {
          details.append(
            message("No vertical points are stored for this survey."),
          );
          return;
        }
        const profile = points
          .filter((point) => Number.isFinite(point.distance_m))
          .toSorted((a, b) => a.distance_m - b.distance_m)
          .map((point) => [point.distance_m, point.elevation_cm]);
        activePlot = plot(
          "Survey cross section",
          "Distance (m)",
          "Elevation (cm)",
          [{ color: "#116c60", points: profile }],
          profile.filter(([, y]) => Number.isFinite(y)),
          "#116c60",
        );
        if (activePlot) details.append(activePlot.canvas);
        details.append(
          table(
            ["Source order", "Distance (m)", "Elevation (cm)", ""],
            points.map((point) => [
              point.order,
              point.distance_m,
              point.elevation_cm,
              sourceFields(point.fields),
            ]),
          ),
        );
      } catch (error) {
        if (!signal.aborted && error.name !== "AbortError")
          details.replaceChildren(message(error.message));
      }
    };
    const picker = dropdown(
      "Cross-section survey",
      data.surveys.map(surveyLabel),
      showSurvey,
    );
    content.append(picker.label, details);
    showSurvey(0);
  }

  return {
    open,
    update,
    markers: (active, origin) =>
      chartMarkers(
        station === active?.code ? (data?.gaugings ?? []) : [],
        active,
        origin,
      ),
  };
}
