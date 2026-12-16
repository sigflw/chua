// The native server supplies typed, source-windowed records for one ANA station.
import { nativeTime } from "./analysis.mjs";
import { ratingFigure, surveyFigure } from "./ana-plots.mjs";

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

export function ratingResidual(observed, predicted) {
  return observed > 0 && Number.isFinite(predicted)
    ? ((predicted - observed) / observed) * 100
    : null;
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

function ratingTable(segments) {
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
    segments.map(({ row, points }) => [
        row.number,
        row.stage_min_cm,
        row.stage_max_cm,
        row.equation_type,
        row.a,
        row.h0,
        row.n,
        ...row.polynomial,
        points.length ? "Power equation" : "Source record",
        sourceFields(row.fields),
    ]),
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
  const shortcut = document.getElementById("ana-curve-shortcut");
  const collectionButton = document.getElementById("collection-view");
  const viewNav = document.getElementById("dashboard-views");
  const collectionPanels = document.querySelectorAll(".collection-panel");
  let endpoint,
    stations,
    dataset,
    window = {},
    station,
    fallback,
    data;
  let request, surveyRequest, curveRequest, inventoryRequest, activePlot, body;
  let tab = "Rating curves",
    current = "",
    allCurveDates = true,
    activeView = false;
  shortcut.onclick = () => {
    tab = "Rating curves";
    showView(true);
  };
  collectionButton.onclick = () => showView(false);

  function showView(inspection) {
    activeView = inspection;
    host.hidden = !inspection;
    for (const panel of collectionPanels) panel.hidden = inspection;
    shortcut.setAttribute("aria-pressed", String(inspection));
    collectionButton.setAttribute("aria-pressed", String(!inspection));
    if (inspection && data) render(body);
    if (!inspection) clearPlot();
  }

  function clearPlot() {
    surveyRequest?.abort();
    curveRequest?.abort();
    activePlot?.destroy();
    activePlot = null;
  }

  function reset() {
    request?.abort();
    clearPlot();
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
    showView(false);
    viewNav.hidden = true;
    inventoryRequest?.abort();
    if (!endpoint) return;
    inventoryRequest = new AbortController();
    const { signal } = inventoryRequest;
    get("stations", {}, signal)
      .then((codes) => {
        if (signal.aborted) return;
        stations = codes;
        viewNav.hidden = !codes.length;
        select();
      })
      .catch((error) => {
        if (signal.aborted || error.name === "AbortError") return;
        viewNav.hidden = false;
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
    body = element("div");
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
        if (activeView) render(body);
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
      ["Rating curves", "Curves"],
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
    clearPlot();
    if (tab === "Spot gaugings") content.append(gaugingTable(data.gaugings));
    if (tab === "Rating curves") renderCurves(content);
    if (tab === "Cross sections") renderSurveys(content);
  }

  function renderCurves(content) {
    const details = element("div");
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
      let index = Math.max(0, preferred);
      const choices = [...groups.map(({ label }) => label), "All published periods"];
      const picker = dropdown("Published validity", choices, (value) => {
        index = value;
        draw();
      });
      picker.select.value = String(index);
      panel.replaceChildren(picker.label, details);

      function draw() {
        activePlot?.destroy();
        const selected = index === groups.length
          ? groups.map((_, i) => i)
          : [index];
        const periods = selected.map((index) => {
          const { label, segments } = groups[index];
          const observations = curveGaugings(records.gaugings, segments[0]).map((row) => {
            const prediction = curvePrediction(segments, row.stage_cm);
            const residual = ratingResidual(row.discharge_m3_s, prediction?.value);
            return { row, prediction, residual };
          });
          return {
            index, label, observations,
            segments: segments.map((row) => ({ row, points: segmentTrace(row) })),
          };
        });
        activePlot = ratingFigure(periods);
        details.replaceChildren();
        if (activePlot) details.append(activePlot.element);
        for (const { label, segments, observations } of periods) {
          const section = element("section");
          if (periods.length > 1) section.append(element("h3", label));
          const matches = observations.filter(({ prediction }) => prediction).length;
          section.append(message(observations.length + " spot gaugings · " + matches + " matched to plotted segments"));
          section.append(ratingTable(segments));
          const readings = element("details");
          readings.append(element("summary", "Measurements and residuals"));
          readings.addEventListener("toggle", () => {
            if (!readings.open || readings.childElementCount > 1) return;
            readings.append(table(
              ["Date", "Time", "Stage (cm)", "Observed (m³/s)", "Segment", "Curve (m³/s)", "Residual (%)"],
              observations.map(({ row, prediction, residual }) => [
                row.date, row.time, row.stage_cm, row.discharge_m3_s, prediction?.segment,
                prediction ? number.format(prediction.value) : null,
                residual == null ? null : number.format(residual),
              ]),
            ));
          });
          section.append(readings);
          details.append(section);
        }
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
        activePlot = surveyFigure(profile);
        if (activePlot) details.append(activePlot.element);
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
