import { cellIndex, lonParts } from "./analysis.mjs";

const number = new Intl.NumberFormat(undefined, {
  maximumSignificantDigits: 9,
});
const missing = "#777b83";

export class GridLayer {
  constructor(map, detail, readout) {
    this.map = map;
    this.detail = detail;
    this.readout = readout;
    const pane = map.createPane("grid-frame");
    pane.style.zIndex = 350;
    this.canvas = L.DomUtil.create("canvas", "grid-frame", pane);
    this.canvas.setAttribute("aria-hidden", "true");
    map.on("mousemove", ({ latlng }) => this.inspect(latlng));
    map.on("mouseout", () => {
      this.readout.textContent = "";
    });
    this.clear();
  }

  clear(message = "") {
    this.data = null;
    this.canvas.hidden = true;
    this.detail.textContent = message;
    this.readout.textContent = "";
  }

  draw(data, units) {
    this.clear();
    if (!data.frame.length) {
      this.detail.textContent = "The visible map is outside this grid.";
      return;
    }
    this.data = data;
    this.units = units;
    const { map, canvas } = this;
    const ctx = canvas.getContext("2d");
    const { x: width, y: height } = map.getSize();
    const ratio = window.devicePixelRatio || 1;
    canvas.width = Math.round(width * ratio);
    canvas.height = Math.round(height * ratio);
    canvas.style.width = width + "px";
    canvas.style.height = height + "px";
    L.DomUtil.setPosition(canvas, map.containerPointToLayerPoint([0, 0]));
    ctx.scale(ratio, ratio);

    let min = Infinity,
      max = -Infinity;
    for (const value of data.frame) {
      if (!Number.isFinite(value)) continue;
      min = Math.min(min, value);
      max = Math.max(max, value);
    }
    const color = (value) => {
      if (Number.isNaN(value)) return missing;
      const fraction = min === max ? 0.5 : (value - min) / (max - min);
      return `hsl(200 73% ${91 - 63 * fraction}%)`;
    };
    const viewport = map.getBounds();
    const west = viewport.getWest(),
      east = viewport.getEast();
    const columns = data.x.map(([lo, hi]) => {
      const intervals = [];
      for (const [left, right] of lonParts(lo, hi))
        for (
          let shift = 360 * Math.ceil((west - right) / 360);
          left + shift <= east;
          shift += 360
        ) {
          const from = map.latLngToContainerPoint([0, left + shift]).x;
          const to = map.latLngToContainerPoint([0, right + shift]).x;
          intervals.push([from, Math.max(1, to - from)]);
        }
      return intervals;
    });
    const rows = data.y.map(([south, north]) => {
      const from = map.latLngToContainerPoint([Math.min(90, north), 0]).y;
      const to = map.latLngToContainerPoint([Math.max(-90, south), 0]).y;
      return [from, Math.max(1, to - from)];
    });
    for (let j = 0; j < rows.length; j++) {
      const [top, height] = rows[j];
      for (let i = 0; i < columns.length; i++) {
        ctx.fillStyle = color(data.frame[j * columns.length + i]);
        for (const [left, width] of columns[i])
          ctx.fillRect(left, top, width, height);
      }
    }
    canvas.hidden = false;
    if (min !== Infinity) {
      const scale = L.DomUtil.create("span", "frame-scale", this.detail);
      scale.setAttribute("aria-hidden", "true");
      this.detail.append(
        min === max
          ? `${number.format(min)} ${units}`
          : `${number.format(min)} to ${number.format(max)} ${units}`,
      );
    }
    const chip = L.DomUtil.create("span", "frame-missing", this.detail);
    chip.style.background = missing;
    chip.setAttribute("aria-hidden", "true");
    this.detail.append(
      min === Infinity ? "All visible cells missing" : "Missing",
    );
  }

  inspect({ lat, lng }) {
    if (!this.data) return;
    const { x, y, frame } = this.data;
    const i = cellIndex(x, lng, true),
      j = cellIndex(y, lat, false);
    const value = i >= 0 && j >= 0 ? frame[j * x.length + i] : undefined;
    this.readout.textContent =
      value === undefined
        ? ""
        : Number.isNaN(value)
          ? "Missing value"
          : `${number.format(value)} ${this.units}`;
  }
}
