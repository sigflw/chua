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
        validity: dates,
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

export function curvePeriods(groups) {
  const periods = new Map();
  for (const group of groups) {
    if (!periods.has(group.validity)) periods.set(group.validity, []);
    periods.get(group.validity).push(group);
  }
  return [...periods].map(([validity, versions]) => ({ validity, versions }));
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
      withinValidity(row.date, segment) &&
      Number.isFinite(row.stage_cm) &&
      Number.isFinite(row.discharge_m3_s),
  );
}

export function withinValidity(date, segment) {
  return !segment || (date >= segment.start && (!segment.end || date <= segment.end));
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
  return row.date + " · Survey " + ref;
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
  const collectionButton = document.getElementById("collection-view");
  const viewNav = document.getElementById("dashboard-views");
  const sidebar = document.getElementById("explorer-sidebar");
  const collectionPanels = document.querySelectorAll(".collection-panel");
  let endpoint,
    stations,
    dataset,
    window = {},
    station,
    data;
  let explorerWindow = {}, inspectionWindow = {}, inspectionStation;
  let stationNames = new Map();
  const surveyOffsets = new Map();
  let request, surveyRequest, curveRequest, inventoryRequest, activePlot, body;
  let tab = "Rating curves",
    current = "",
    allCurveDates = true,
    activeView = false;
  shortcut.onclick = () => showView(true);
  collectionButton.onclick = () => showView(false);

  function showView(inspection) {
    activeView = inspection;
    host.hidden = !inspection;
    sidebar.hidden = inspection;
    sidebar.parentElement.classList.toggle("inspection-view", inspection);
    for (const panel of collectionPanels) panel.hidden = inspection;
    shortcut.setAttribute("aria-pressed", String(inspection));
    collectionButton.setAttribute("aria-pressed", String(!inspection));
    select();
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
    inspectionStation = null;
    inspectionWindow = {};
    tab = "Rating curves";
    stationNames = new Map();
    surveyOffsets.clear();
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
    if (!activeView && dataset?.code !== active?.code) inspectionStation = null;
    dataset = active;
    explorerWindow = bounds ?? {};
    select();
  }

  function stationLabel(code) {
    return [code, stationNames.get(code)].filter(Boolean).join(" · ");
  }

  function catalog(datasets) {
    stationNames = new Map(datasets.filter((d) => d.provider === "ana" && d.name)
      .map((d) => [d.code, d.name]));
    const picker = host.querySelector("#ana-station-picker");
    if (picker) {
      for (const option of picker.options)
        option.textContent = stationLabel(stations[Number(option.value)]);
    }
  }

  function select() {
    if (!stations) return;
    const attached = dataset?.provider === "ana" && stations.includes(dataset.code) && dataset.code;
    station = activeView ? inspectionStation || attached || stations[0] : attached;
    window = activeView ? inspectionWindow : explorerWindow;
    const signature = JSON.stringify([activeView, station, window]);
    if (current === signature) return;
    current = signature;
    reset();
    refreshSeries();
    if (!station) return;
    body = null;
    if (activeView) {
      const controls = element("div");
      controls.className = "inspection-controls";
      const picker = dropdown("ANA station", stations.map(stationLabel), (index) => {
        inspectionStation = stations[index];
        select();
      });
      picker.select.id = "ana-station-picker";
      picker.select.value = String(stations.indexOf(station));
      controls.append(picker.label);
      for (const [key, title] of [["start", "Inspection start date"], ["end", "Inspection end date"]]) {
        const label = element("label", title);
        const input = element("input");
        input.type = "date";
        input.value = inspectionWindow[key] ?? "";
        input.onchange = () => {
          inspectionWindow = { ...inspectionWindow, [key]: input.value };
          select();
        };
        label.append(input);
        controls.append(label);
      }
      body = element("div");
      host.append(element("h2", "ANA station inspection"), controls, body);
    }
    if (window.start && window.end && window.start > window.end) {
      body?.replaceChildren(message("Start date follows end date."));
      return;
    }
    body?.replaceChildren(message("Loading ANA records…"));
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
          body?.replaceChildren(message(error.message));
      });
  }

  function render(body) {
    const labels = [
      ["Spot gaugings", `Spot gaugings (${data.gaugings.length})`],
      ["Rating curves", "Rating Curves"],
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
    const scope = dropdown("Curve dates", ["All available dates", "Inspection date window"], (index) => {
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
      const validityPeriods = curvePeriods(groups);
      let index = Math.max(0, validityPeriods.findIndex(({ versions }) => versions.includes(groups[preferred])));
      const choices = [...validityPeriods.map(({ validity }) => validity), "All published periods"];
      const picker = dropdown("Published validity", choices, (value) => {
        index = value;
        draw();
      });
      picker.select.value = String(index);
      panel.replaceChildren(picker.label, details);

      function draw() {
        activePlot?.destroy();
        const selected = validityPeriods[index]?.versions ?? groups;
        const periods = selected.map((group) => {
          const { label, segments } = group;
          const observations = curveGaugings(records.gaugings, segments[0]).map((row) => {
            const prediction = curvePrediction(segments, row.stage_cm);
            const residual = ratingResidual(row.discharge_m3_s, prediction?.value);
            return { row, prediction, residual };
          });
          return {
            index: groups.indexOf(group), label, observations,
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
    const periods = curvePeriods(groupCurves(data.rating_segments));
    const pointsBySurvey = new Map();
    const controls = element("div");
    controls.className = "survey-controls";
    const checklist = element("fieldset");
    checklist.className = "survey-list";
    const details = element("div");
    let period, available, selected;
    const picker = dropdown("Rating curve period", ["All survey dates", ...periods.map(({ validity }) => validity)], (index) => {
      period = periods[index - 1];
      filterSurveys();
    });
    if (periods.length) content.append(picker.label);
    let alignBanks = true;
    const elevationLabel = element("label", "Bank reference elevation (cm)");
    const elevation = element("input");
    elevation.type = "number";
    elevation.step = "any";
    elevation.placeholder = "Auto";
    elevation.onchange = () => { if (!elevation.validity.badInput) draw(); };
    elevationLabel.append(elevation);
    const alignment = dropdown("Align profiles", ["Banks", "Lowest point"], (index) => {
      alignBanks = index === 0;
      elevationLabel.hidden = !alignBanks;
      draw();
    });
    content.append(
      controls,
      message("Horizontal distances use each survey’s own local origin, so geographic positions are unknown. Bank alignment centres the two crossings at a shared elevation. Clear the elevation field to use the automatic value. Apply offsets after alignment for visual comparison."),
      checklist,
      details,
    );

    function checkbox(text, checked, onChange) {
      const label = element("label", text);
      const input = element("input");
      input.type = "checkbox";
      input.checked = checked;
      input.onchange = () => onChange(input.checked);
      label.prepend(input);
      return label;
    }
    let showBounds = true, showStages = true;
    const bounds = checkbox("Curve segment upper stages", true, (checked) => {
      showBounds = checked;
      draw();
    });
    const stages = checkbox("Gauging stages", true, (checked) => {
      showStages = checked;
      draw();
    });

    function filterSurveys() {
      available = data.surveys.filter((survey) => withinValidity(survey.date, period?.versions[0].segments[0]));
      selected = new Set(available.slice(-2));
      controls.replaceChildren(alignment.label, elevationLabel);
      if (period) controls.append(bounds, stages);
      renderChoices();
    }

    function renderChoices() {
      const title = element("legend", `${available.length} available surveys`);
      const box = element("div");
      box.className = "survey-options";
      const all = element("button", "Select all");
      all.type = "button";
      all.disabled = !available.length;
      all.onclick = () => {
        selected = new Set(available);
        renderChoices();
      };
      const clear = element("button", "Clear selection");
      clear.type = "button";
      clear.disabled = !available.length;
      clear.onclick = () => {
        selected.clear();
        renderChoices();
      };
      const actions = element("div");
      actions.className = "actions";
      actions.append(all, clear);
      for (const survey of available) {
        const label = surveyLabel(survey);
        const key = JSON.stringify([station, survey.source, survey.id]);
        const row = element("div");
        row.className = "survey-choice";
        const offsetLabel = element("label", "Offset (m)");
        offsetLabel.className = "survey-offset";
        const offset = element("input");
        offset.type = "number";
        offset.step = "any";
        offset.value = String(surveyOffsets.get(key) ?? 0);
        offset.disabled = !selected.has(survey);
        offset.setAttribute("aria-label", "Horizontal offset (m) for " + label);
        offset.onchange = () => {
          if (offset.validity.badInput) return;
          const metres = offset.valueAsNumber;
          if (Number.isFinite(metres)) surveyOffsets.set(key, metres);
          else {
            surveyOffsets.delete(key);
            offset.value = "0";
          }
          draw();
        };
        offsetLabel.append(offset);
        row.append(checkbox(label, selected.has(survey), (checked) => {
          if (checked) selected.add(survey);
          else selected.delete(survey);
          offset.disabled = !checked;
          draw();
        }), offsetLabel);
        box.append(row);
      }
      checklist.replaceChildren(title, actions, box);
      draw();
    }

    async function draw() {
      surveyRequest?.abort();
      activePlot?.destroy();
      activePlot = null;
      const surveys = available.filter((survey) => selected.has(survey));
      if (!surveys.length) {
        details.replaceChildren(message(available.length
          ? "Select surveys to compare their cross sections."
          : "No surveys match this rating curve period."));
        return;
      }
      surveyRequest = new AbortController();
      const { signal } = surveyRequest;
      const plots = [];
      const issues = [];
      details.replaceChildren(message("Loading survey points…"));
      for (const survey of surveys) {
        const label = surveyLabel(survey);
        try {
          let points = pointsBySurvey.get(survey);
          if (!points) {
            points = await get("points", { station, source: survey.source, survey: survey.id }, signal);
            if (signal.aborted) return;
            pointsBySurvey.set(survey, points);
          }
          const offset = surveyOffsets.get(JSON.stringify([station, survey.source, survey.id])) ?? 0;
          plots.push({ survey, label, points, offset });
        } catch (error) {
          if (signal.aborted) return;
          issues.push(message(label + " · " + error.message));
        }
      }
      const gaugings = period && showStages
        ? data.gaugings.filter((row) => withinValidity(row.date, period.versions[0].segments[0]) && Number.isFinite(row.stage_cm))
        : [];
      activePlot = surveyFigure(plots, {
        bounds: showBounds ? period?.versions.flatMap(({ segments }) => segments) ?? [] : [],
        gaugings,
        banks: alignBanks,
        elevation: elevation.valueAsNumber,
      });
      details.replaceChildren();
      if (activePlot) details.append(activePlot.element);
      else details.append(message("No plottable vertical points for the selected surveys."));
      if (activePlot && alignBanks) {
        if (activePlot.bankMatches)
          details.append(message(`Teal dotted line · Bank reference elevation ${number.format(activePlot.bankStage)} cm`));
        const unmatched = activePlot.profiles - activePlot.bankMatches;
        if (unmatched)
          details.append(message(unmatched === 1
            ? "One profile uses its lowest point because two bank crossings could not be estimated."
            : `${unmatched} profiles use their lowest points because two bank crossings could not be estimated.`));
      }
      if (activePlot && gaugings.length)
        details.append(message(`${gaugings.length} gauging stages shown at the plot midpoint for reference.`));
      details.append(...issues);
      for (const { survey, label, points } of plots) {
        const record = element("details");
        record.append(element("summary", label + " · " + points.length + " points"));
        record.addEventListener("toggle", () => {
          if (!record.open || record.childElementCount > 1) return;
          record.append(message("Source format · " + sourceLabel(survey.source)), sourceFields(survey.fields));
          if (!points.length) {
            record.append(message("No vertical points are stored for this survey."));
          } else {
            record.append(table(
              ["Source order", "Source distance (m)", "Elevation (cm)", ""],
              points.map((point) => [
                point.order, point.distance_m, point.elevation_cm, sourceFields(point.fields),
              ]),
            ));
          }
        });
        details.append(record);
      }
    }
    filterSurveys();
  }

  return {
    open,
    update,
    catalog,
    markers: (active, origin) =>
      chartMarkers(
        station === active?.code ? (data?.gaugings ?? []) : [],
        active,
        origin,
      ),
  };
}
