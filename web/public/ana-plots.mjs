// Port the rating_curve_explorer Plotly layout and trace encodings to the browser.
const colors = ["#636efa", "#ef553b", "#00cc96", "#ab63fa", "#ffa15a", "#19d3f3", "#ff6692", "#b6e880", "#ff97ff", "#fecb52"];
const symbols = ["circle", "square", "diamond", "triangle-up", "triangle-down", "pentagon", "hexagon", "star"];
const dashes = ["solid", "dash", "dot", "dashdot", "longdash", "longdashdot"];
const axes = { gridcolor: "#e4eae7", automargin: true };
let plotlyBundle;

function plotly() {
  plotlyBundle ??= new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = new URL("./vendor/plotly-basic.min.js", import.meta.url).href;
    script.onload = () => resolve(window.Plotly);
    script.onerror = () => reject(Error("Could not load the bundled Plotly charts."));
    document.head.append(script);
  });
  return plotlyBundle;
}

function figure(label, traces, layout) {
  const element = document.createElement("div");
  element.className = "ana-plot";
  element.setAttribute("role", "group");
  element.setAttribute("aria-label", label);
  let disposed = false;
  plotly()
    .then(async (Plotly) => {
      if (disposed) return;
      await Plotly.newPlot(element, traces, {
        autosize: true,
        font: { family: "system-ui, sans-serif", color: "#203b35" },
        hovermode: "closest",
        ...layout,
      }, { responsive: true, displaylogo: false });
      if (disposed) Plotly.purge(element);
    })
    .catch((error) => {
      if (!disposed) element.textContent = error.message;
    });
  return {
    element,
    destroy() {
      disposed = true;
      window.Plotly?.purge(element);
    },
  };
}

export function ratingFigure(periods) {
  const traces = [];
  const hasResiduals = periods.some(({ observations }) =>
    observations.some(({ residual }) => residual != null));
  for (const { label, segments, observations, index } of periods) {
    const color = colors[index % colors.length];
    const firstTrace = traces.length;
    const buckets = new Map();
    for (const reading of observations) {
      const segment = reading.prediction?.segment;
      if (!buckets.has(segment)) buckets.set(segment, []);
      buckets.get(segment).push(reading);
    }
    for (const [i, { row, points }] of segments.entries()) {
      if (!points.length) continue;
      traces.push({
        type: "scatter",
        mode: "lines",
        x: points.map(([, flow]) => flow),
        y: points.map(([stage]) => stage),
        name: "Curve · " + row.number,
        legendgroup: `${index}/curve/${i}`,
        line: { color, dash: dashes[i % dashes.length], width: 2.5 },
        meta: [label, row.number, row.a, row.h0, row.n],
        hovertemplate: "%{meta[0]}<br>Segment %{meta[1]}<br>Discharge %{x:.2f} m³/s<br>Stage %{y:.1f} cm<br>Q = %{meta[2]} × (H − %{meta[3]})^%{meta[4]}<extra></extra>",
      });
    }
    for (const [segment, readings] of buckets) {
      const i = segments.findIndex(({ row }) => row.number === segment);
      const marker = { color, size: 8, opacity: 0.75, symbol: symbols[Math.max(0, i) % symbols.length] };
      const markerTrace = {
        type: "scatter", mode: "markers", marker,
        legendgroup: `${index}/gaugings/${segment ?? "unmatched"}`,
        meta: [label, segment ?? "Unmatched"],
        customdata: readings.map(({ row }) => [row.date, row.time ?? ""]),
      };
      traces.push({
        ...markerTrace,
        name: segment == null ? "Unmatched gaugings" : "Gaugings · " + segment,
        x: readings.map(({ row }) => row.discharge_m3_s),
        y: readings.map(({ row }) => row.stage_cm),
        hovertemplate: "%{meta[0]}<br>Segment %{meta[1]}<br>Observed %{x:.2f} m³/s<br>Stage %{y:.1f} cm<br>%{customdata[0]} %{customdata[1]}<extra></extra>",
      });
      const matched = readings.filter(({ residual }) => residual != null);
      if (!matched.length) continue;
      for (const [axis, x, hover] of [
        ["2", matched.map(({ row }) => row.stage_cm), "Stage %{x:.1f} cm"],
        ["3", matched.map(({ row }) => row.date), "Date %{x|%Y-%m-%d}"],
      ]) {
        traces.push({
          ...markerTrace, x, y: matched.map(({ residual }) => residual),
          xaxis: "x" + axis, yaxis: "y" + axis, showlegend: false,
          hovertemplate: "%{meta[0]}<br>Segment %{meta[1]}<br>" + hover + "<br>Residual %{y:.1f}%<extra></extra>",
        });
      }
    }
    if (periods.length > 1 && traces.length > firstTrace) {
      const { start, end } = segments[0].row;
      traces[firstTrace].legendgrouptitle = { text: start + (end ? " – " + end : " onward") };
    }
  }
  if (!traces.length) return null;
  const xaxis = { ...axes, title: { text: "Discharge (m³/s)" }, anchor: "y" };
  const yaxis = { ...axes, title: { text: "Stage (cm)" } };
  const layout = {
    height: hasResiduals ? 810 : 450,
    margin: { l: 75, r: 24, b: 55, t: 46 },
    title: { text: "Discharge vs stage", font: { size: 16 } },
    legend: { groupclick: "togglegroup", groupdoubleclick: "togglegroup", tracegroupgap: 0 },
    xaxis, yaxis,
  };
  if (hasResiduals) {
    const residualAxis = { ...axes, title: { text: "Residual (%)" }, zeroline: true, zerolinecolor: "#687b75" };
    layout.yaxis = { ...yaxis, domain: [0.56, 1] };
    layout.xaxis2 = { ...axes, title: { text: "Stage (cm)" }, anchor: "y2" };
    layout.yaxis2 = { ...residualAxis, domain: [0.29, 0.46], anchor: "x2" };
    layout.xaxis3 = { ...axes, title: { text: "Source date" }, type: "date", anchor: "y3" };
    layout.yaxis3 = { ...residualAxis, domain: [0, 0.19], anchor: "x3" };
  }
  return figure("Stage–discharge and residuals", traces, layout);
}

function surveyFlank(profile, bottom, direction) {
  const points = [profile[bottom]];
  for (let i = bottom + direction; i >= 0 && i < profile.length; i += direction) {
    const point = profile[i];
    if (!Number.isFinite(point.elevation_cm)) break;
    points.push(point);
  }
  return points;
}

function bankCrossing(flank, elevation) {
  if (!(elevation > flank[0].elevation_cm)) return undefined;
  const i = flank.findIndex((point) => point.elevation_cm >= elevation);
  if (i < 1) return undefined;
  const a = flank[i - 1], b = flank[i];
  return a.distance_m + (b.distance_m - a.distance_m)
    * (elevation - a.elevation_cm) / (b.elevation_cm - a.elevation_cm);
}

export function alignSurveyProfiles(profiles, { banks = true, elevation } = {}) {
  const measured = profiles.flatMap(({ label, points, offset }, i) => {
    const profile = points.filter((point) => Number.isFinite(point.distance_m))
      .toSorted((a, b) => a.distance_m - b.distance_m);
    let bottom = -1;
    for (const [j, { elevation_cm }] of profile.entries()) {
      if (Number.isFinite(elevation_cm) && (bottom < 0 || elevation_cm < profile[bottom].elevation_cm))
        bottom = j;
    }
    if (bottom < 0) return [];
    const sides = [-1, 1].map((direction) => surveyFlank(profile, bottom, direction));
    const top = Math.min(...sides.map((side) => side.reduce(
      (highest, point) => Math.max(highest, point.elevation_cm), -Infinity,
    )));
    return [{ label, i, profile, offset, sides, top, lowest: profile[bottom] }];
  });
  if (banks && !Number.isFinite(elevation)) {
    const bounded = measured.filter(({ top, lowest }) => top > lowest.elevation_cm);
    const low = Math.max(...bounded.map(({ lowest }) => lowest.elevation_cm));
    const high = Math.min(...bounded.map(({ top }) => top));
    if (low < high && Number.isFinite(low) && Number.isFinite(high))
      elevation = low + 0.9 * (high - low);
  }
  let matched = 0;
  const aligned = measured.map(({ sides, lowest, profile, offset, label, i }) => {
    let origin = lowest.distance_m;
    if (banks && Number.isFinite(elevation)) {
      const [left, right] = sides.map((side) => bankCrossing(side, elevation));
      if (left != null && right != null && left < right) {
        origin = (left + right) / 2;
        matched++;
      }
    }
    return { label, i, profile, x: profile.map((point) => point.distance_m - origin + offset) };
  });
  return { aligned, elevation, matched };
}

export function surveyFigure(profiles, { bounds, gaugings, banks, elevation }) {
  const traces = [];
  let left = Infinity, right = -Infinity;
  const alignment = alignSurveyProfiles(profiles, { banks, elevation });
  for (const { label, i, profile, x } of alignment.aligned) {
    left = Math.min(left, x[0]);
    right = Math.max(right, x.at(-1));
    traces.push({
      type: "scatter", mode: "lines+markers",
      name: label,
      x,
      y: profile.map((point) => point.elevation_cm),
      customdata: profile.map((point) => point.distance_m),
      line: { color: colors[i % colors.length], width: 2 },
      marker: { size: 4 },
      hovertemplate: "%{fullData.name}<br>Aligned distance %{x:.2f} m<br>Source distance %{customdata:.2f} m<br>Elevation %{y:.1f} cm<extra></extra>",
    });
  }
  if (!traces.length) return null;
  const limits = new Set();
  for (const [i, row] of bounds.entries()) {
    if (!Number.isFinite(row.stage_max_cm) || limits.has(row.stage_max_cm)) continue;
    limits.add(row.stage_max_cm);
    traces.push({
      type: "scatter", mode: "lines",
      name: "Segment " + row.number + " upper stage",
      legendgroup: "curve-bounds",
      x: [left, right], y: [row.stage_max_cm, row.stage_max_cm],
      line: { color: "#626f67", dash: dashes[1 + i % (dashes.length - 1)] },
      hovertemplate: "%{fullData.name}<br>%{y:.1f} cm<extra></extra>",
    });
  }
  const stages = gaugings.filter((row) => Number.isFinite(row.stage_cm));
  if (stages.length) {
    const midpoint = (left + right) / 2;
    traces.push({
      type: "scatter", mode: "markers", name: "Gauging stages",
      x: stages.map(() => midpoint),
      y: stages.map((row) => row.stage_cm),
      marker: { color: "#a83e16", opacity: 0.7, size: 8 },
      customdata: stages.map((row) => [row.date, row.discharge_m3_s]),
      hovertemplate: "Gauging on %{customdata[0]}<br>Stage %{y:.1f} cm<br>Discharge %{customdata[1]} m³/s<extra></extra>",
    });
  }
  const plot = figure("Survey cross sections · Aligned distance (m) · Elevation (cm)", traces, {
    height: 420,
    margin: { l: 78, r: 24, b: 50, t: 24 },
    legend: { orientation: "h", y: 1.03, yanchor: "bottom", maxheight: 0.24 },
    xaxis: { ...axes, title: { text: "Aligned distance (m)" } },
    yaxis: { ...axes, title: { text: "Elevation (cm)" } },
    shapes: alignment.matched ? [{
      type: "line", xref: "paper", x0: 0, x1: 1, y0: alignment.elevation, y1: alignment.elevation,
      line: { color: "#26756f", dash: "dot", width: 1 },
    }] : [],
  });
  return { ...plot, bankStage: alignment.elevation, bankMatches: alignment.matched, profiles: alignment.aligned.length };
}
