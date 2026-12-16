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
    const legendgroup = String(index);
    const { start, end } = segments[0].row;
    const legendTitle = periods.length > 1
      ? { text: start + (end ? " – " + end : " onward") }
      : undefined;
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
        legendgroup,
        legendgrouptitle: legendTitle,
        line: { color, dash: dashes[i % dashes.length], width: 2.5 },
        meta: [label, row.number, row.a, row.h0, row.n],
        hovertemplate: "%{meta[0]}<br>Segment %{meta[1]}<br>Discharge %{x:.2f} m³/s<br>Stage %{y:.1f} cm<br>Q = %{meta[2]} × (H − %{meta[3]})^%{meta[4]}<extra></extra>",
      });
    }
    for (const [segment, readings] of buckets) {
      const i = segments.findIndex(({ row }) => row.number === segment);
      const marker = { color, size: 8, opacity: 0.75, symbol: symbols[Math.max(0, i) % symbols.length] };
      const markerTrace = {
        type: "scatter", mode: "markers", marker, legendgroup,
        legendgrouptitle: legendTitle,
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
  }
  if (!traces.length) return null;
  const xaxis = { ...axes, title: { text: "Discharge (m³/s)" }, anchor: "y" };
  const yaxis = { ...axes, title: { text: "Stage (cm)" } };
  const layout = {
    height: hasResiduals ? 810 : 450,
    margin: { l: 75, r: 24, b: 55, t: 46 },
    title: { text: "Discharge vs stage", font: { size: 16 } },
    legend: { groupclick: "togglegroup" },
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

export function surveyFigure(profile) {
  if (!profile.some(([, elevation]) => Number.isFinite(elevation))) return null;
  return figure("Survey cross section · Distance (m) · Elevation (cm)", [{
    type: "scatter", mode: "lines+markers",
    x: profile.map(([distance]) => distance),
    y: profile.map(([, elevation]) => elevation),
    line: { color: "#116c60" },
    hovertemplate: "Distance %{x:.2f} m<br>Elevation %{y:.1f} cm<extra></extra>",
  }], {
    height: 350,
    margin: { l: 78, r: 24, b: 50, t: 24 },
    xaxis: { ...axes, title: { text: "Distance (m)" } },
    yaxis: { ...axes, title: { text: "Elevation (cm)" } },
  });
}
