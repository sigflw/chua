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
    return [stage, a * Math.max(0, stage / 100 - h0) ** n];
  }).filter(([, discharge]) => Number.isFinite(discharge));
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

function plot(title, xAxis, yAxis, lines, dots = [], dotColor = spotColor) {
  const canvas = element("canvas");
  canvas.setAttribute("role", "img");
  canvas.setAttribute("aria-label", title + " · " + xAxis + " · " + yAxis);
  canvas.className = "ana-plot";
  const all = [...lines.flatMap((line) => line.points), ...dots].filter(
    ([x, y]) => Number.isFinite(x) && Number.isFinite(y),
  );
  if (!all.length) return null;
  const [xmin, xmax, ymin, ymax] = all.reduce(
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
  const loX = xmin - dx * 0.045;
  const hiX = xmax + dx * 0.045;
  const loY = ymin - dy * 0.06;
  const hiY = ymax + dy * 0.06;
  const draw = () => {
    const width = canvas.clientWidth;
    if (width < 1) return;
    const height = canvas.clientHeight;
    const scale = devicePixelRatio || 1;
    canvas.width = Math.round(width * scale);
    canvas.height = Math.round(height * scale);
    const ctx = canvas.getContext("2d");
    ctx.scale(scale, scale);
    const left = Math.min(width / 3, 101),
      right = width - 18;
    const top = 14,
      bottom = height - 46;
    const posX = (x) => left + ((right - left) * (x - loX)) / (hiX - loX);
    const posY = (y) => bottom - ((bottom - top) * (y - loY)) / (hiY - loY);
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
      const label = number.format(value);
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
  };
  const resize = new ResizeObserver(draw);
  resize.observe(canvas);
  return { canvas, destroy: () => resize.disconnect() };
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
    dataset.variable === "level" && dataset.units === "cm"
      ? "stage_cm"
      : dataset.variable === "flow" && dataset.units === "m3/s"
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
  let endpoint,
    stations,
    dataset,
    window = {},
    station,
    fallback,
    data;
  let request, surveyRequest, inventoryRequest, activePlot;
  let tab = "Spot gaugings",
    current = "";

  function reset() {
    request?.abort();
    surveyRequest?.abort();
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
    host.hidden = true;
    inventoryRequest?.abort();
    if (!endpoint) return;
    inventoryRequest = new AbortController();
    const { signal } = inventoryRequest;
    get("stations", {}, signal)
      .then((codes) => {
        if (signal.aborted) return;
        stations = codes;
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
    const attached = dataset?.provider === "ana" && dataset.code;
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
    if (!stations.includes(station)) {
      body.replaceChildren(
        message(
          "No inspection records have been imported for this ANA station.",
        ),
      );
      return;
    }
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
    const count = [
      data.gaugings.length,
      data.rating_segments.length,
      data.surveys.length,
    ];
    const nav = element("div");
    nav.className = "ana-tabs";
    const content = element("div");
    for (const [index, name] of [
      "Spot gaugings",
      "Rating curves",
      "Cross sections",
    ].entries()) {
      const button = element("button", name + " (" + count[index] + ")");
      button.type = "button";
      button.setAttribute("aria-pressed", String(name === tab));
      button.onclick = () => {
        tab = name;
        render(body);
        [...body.querySelectorAll("button")][index]?.focus();
      };
      nav.append(button);
    }
    body.replaceChildren(nav, content);
    activePlot?.destroy();
    activePlot = null;
    surveyRequest?.abort();
    if (tab === "Spot gaugings") content.append(gaugingTable(data.gaugings));
    if (tab === "Rating curves") renderCurves(content);
    if (tab === "Cross sections") renderSurveys(content);
  }

  function renderCurves(content) {
    const groups = groupCurves(data.rating_segments);
    const details = element("div");
    const showCurve = (index) => {
      activePlot?.destroy();
      activePlot = null;
      const segments = groups[index]?.segments ?? [];
      const gaugings = curveGaugings(data.gaugings, segments[0]);
      const dots = gaugings.map((row) => [row.stage_cm, row.discharge_m3_s]);
      const lines = segments.map((row, i) => ({
        color: colors[i % colors.length],
        points: segmentTrace(row),
      }));
      activePlot = plot(
        "Stage–discharge scatter and published segments",
        "Stage (cm)",
        "Discharge (m³/s)",
        lines,
        dots,
      );
      details.replaceChildren();
      if (activePlot) details.append(activePlot.canvas);
      details.append(
        message(
          gaugings.length +
            " spot gaugings" +
            (segments.length
              ? " within the selected curve’s validity."
              : " in the selected window."),
        ),
      );
      if (segments.length) {
        if (lines.some((line) => line.points.length))
          details.append(
            message("Power equations use stage and H₀ in metres."),
          );
        details.append(ratingTable(segments, lines));
      } else
        details.append(
          message("No published segments overlap the selected window."),
        );
    };
    if (groups.length) {
      const picker = dropdown(
        "Published validity",
        groups.map((group) => group.label),
        showCurve,
      );
      content.append(picker.label);
    }
    content.append(details);
    showCurve(0);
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
