import { test, expect } from "@playwright/test";
import { spawn } from "node:child_process";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline";

test("CLI dashboard opens its collection and reads station and grid selections locally", async ({
  page,
}) => {
  const root = fileURLToPath(new URL("../../", import.meta.url));
  const dir = process.env.CHUA_BROWSER_TEST_DIR;
  const { inventory, exports } = JSON.parse(
    await readFile(join(dir, "native.json"), "utf8"),
  );
  const cli = spawn(
    join(
      root,
      "target/debug/chua" + (process.platform === "win32" ? ".exe" : ""),
    ),
    [
      "dashboard",
      "--no-open",
      "--collection",
      join(dir, "collection"),
      "--assets",
      join(root, "web/dist"),
    ],
    { env: { ...process.env, TMPDIR: dir }, stdio: ["ignore", "pipe", "pipe"] },
  );
  const lines = createInterface({ input: cli.stdout });
  let stderr = "";
  cli.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  try {
    const url = await new Promise((resolve, reject) => {
      cli.once("error", reject);
      cli.once("exit", (code) =>
        reject(Error("Dashboard exited " + code + ": " + stderr)),
      );
      lines.once("line", resolve);
    });
    const origin = new URL(url).origin;
    const errors = [],
      external = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.context().on("request", (request) => {
      if (
        new URL(request.url()).origin !== origin ||
        !["GET", "HEAD"].includes(request.method())
      )
        external.push(request.url());
    });
    await page.context().route(
      (url) => url.origin !== origin,
      (route) => route.abort(),
    );
    await page.goto(url);
    const picker = page.getByRole("combobox", { name: "Dataset", exact: true });
    const search = page.getByRole("searchbox", { name: "Dataset search" });
    const start = page.getByLabel("Start date");
    const end = page.getByLabel("End date");
    const year = page.getByRole("combobox", { name: "Year", exact: true });
    await expect(picker.locator("option")).toHaveCount(inventory.length);
    await expect(picker.locator('option[value="inmet/automatic/A001/precipitation"]'))
      .toHaveText(/precipitation \/ inmet \/ automatic \/ A001 \(BRASILIA\)/);
    await expect(picker.locator('option[value="inmet/automatic/A001/radiation_solar_surface_downward"]'))
      .toHaveText("radiation_solar_surface_downward / inmet / automatic / A001 (BRASILIA)");
    await expect(picker.locator("option").filter({ hasText: /^temperature_air \/ ecmwf \/ ifs-analysis \/ grid-/ }))
      .toHaveCount(1);
    await expect(picker.locator("option").filter({ hasText: /ecmwf.*grid-\d+x\d+-[a-f0-9]{16}/ }).first())
      .toBeAttached();
    await picker.selectOption("ana/telemetry-json/65310001/water_level");
    const overview = page.locator(".dataset-overview");
    await expect(overview).toContainText("water_level");
    await expect(overview).toContainText("telemetry-json");
    await expect(page.getByText("Days with observations / calendar days")).toBeVisible();
    await expect(page.locator("td").nth(9)).toHaveAttribute("title", /1 of 31 calendar days with observations/);
    const mapPane = page.locator("#map .leaflet-map-pane");
    const positionBeforePan = await mapPane.getAttribute("style");
    await page.locator("#map").press("ArrowRight");
    await expect(mapPane).not.toHaveAttribute("style", positionBeforePan);
    await expect(mapPane).not.toHaveClass(/leaflet-pan-anim/);
    const panned = await mapPane.getAttribute("style");
    await search.fill("bras");
    await expect(picker.locator("option")).toHaveCount(2);
    await expect(picker.locator("option").first()).toContainText("BRASILIA");
    await picker.selectOption("inmet/automatic/A001/precipitation");
    await expect(page.locator("#readout")).toContainText("0 mm");
    await expect(mapPane).toHaveAttribute("style", panned);
    await expect(page.locator("td").first()).toHaveAttribute(
      "title",
      /2.0000 valid slot equivalents \/ 744 expected/,
    );
    await expect(page.locator("td").last()).toHaveAttribute(
      "title",
      /8760 expected/,
    );
    await start.fill("2025-01-01");
    await end.fill("2025-01-01");
    await expect(page.locator("td").first()).toHaveAttribute(
      "title",
      /24 expected/,
    );
    await expect(page.locator("td").nth(1)).toHaveText("—");
    const plot = page.locator("#chart .u-over");
    const plotBounds = await plot.boundingBox();
    await plot.hover({ position: { x: plotBounds.width * 0.9, y: 50 } });
    await expect(page.locator("#readout")).toContainText("No observation");
    await picker.selectOption("inmet/automatic/A001/radiation_solar_surface_downward");
    await expect(page.locator("#readout")).toContainText("Missing");
    await expect(page.getByText("2 missing values")).toBeVisible();
    await search.fill("74100000");
    await expect(picker.locator("option")).toHaveCount(1);
    await expect(page.locator("#map-note")).toContainText(
      "coordinates are unavailable",
    );
    await expect(page.locator("#chart")).toContainText("No samples");
    await start.fill("1965-01-01");
    await end.fill("1965-01-01");
    await expect(page.locator("#readout")).toHaveText("1965-01-01 · 154 cm");
    await expect(page.locator("td").first()).toHaveText("100.0%");
    await year.selectOption("");
    await search.fill("ecmwf ifs precipitation");
    await expect(picker.locator("option")).toHaveCount(1);
    await expect(overview).toContainText("latitude cells");
    await expect(overview).toContainText("Forecast cycle");
    await search.fill("");
    await page
      .getByRole("combobox", { name: "Product", exact: true })
      .selectOption("ifs");
    const id = await picker.inputValue();
    const records = exports[id]
      .trim()
      .split("\n")
      .slice(1)
      .map((s) => s.split(","));
    await expect(page.getByText("Grid cell · 2 samples")).toBeVisible();
    await start.fill("2026-07-20");
    await end.fill("2026-07-20");
    await page.getByRole("button", { name: "Fit extent" }).click();
    const frame = page.getByRole("slider", { name: "Grid frame" });
    await expect(frame).toHaveAttribute("aria-valuetext", records[0][0]);
    await frame.press("End");
    await expect(frame).toHaveAttribute("aria-valuetext", records[4][0]);
    await expect(page.locator("canvas.grid-frame")).toBeVisible();
    await expect(page.locator("#frame-detail")).toContainText("Missing");
    expect(
      parseFloat((await page.locator("#readout").innerText()).split("·")[1]),
    ).toBeCloseTo(Number(records[4][3]), 9);
    await page.getByRole("button", { name: "Fit extent" }).click();
    const map = page.locator("#map"),
      bounds = await map.boundingBox();
    const position = { x: bounds.width / 2 + 30, y: bounds.height / 2 + 30 };
    await map.click({ position });
    await expect(page.locator("canvas.grid-frame")).toBeVisible();
    const [latitude, longitude] = (await page.locator("#map-note").innerText())
      .match(/-?\d+\.\d+/g)
      .map(Number);
    const record = records.find(
      ([time, lat, lon]) =>
        time === records[4][0] &&
        Number(lat) === latitude &&
        Number(lon) === longitude,
    );
    await page.mouse.move(0, 0);
    await map.hover({ position });
    await expect(page.locator("#frame-readout")).not.toBeEmpty();
    expect(
      parseFloat(await page.locator("#frame-readout").innerText()),
    ).toBeCloseTo(Number(record[3]), 9);
    await page.getByRole("button", { name: "Draw rectangle" }).click();
    await map.click({
      position: { x: bounds.width * 0.2, y: bounds.height * 0.08 },
    });
    await map.click({
      position: { x: bounds.width * 0.8, y: bounds.height * 0.92 },
    });
    await expect(page.locator("#readout")).toContainText("100.0% valid area");
    await expect(frame).toHaveAttribute("aria-valuetext", records[4][0]);
    await end.fill("2026-07-21");
    await start.fill("2026-07-21");
    await expect(page.locator("#chart")).toContainText("No samples");
    await expect(frame).toHaveCount(0);
    await expect(page.locator("canvas.grid-frame")).toBeHidden();
    await page.reload();
    await expect(picker.locator("option")).toHaveCount(inventory.length);
    expect(errors).toEqual([]);
    expect(external).toEqual([]);
    expect(stderr).toBe("");
  } finally {
    lines.close();
    cli.kill();
    await new Promise((resolve) => {
      if (!cli.pid || cli.exitCode !== null || cli.signalCode !== null)
        resolve();
      else cli.once("exit", resolve);
    });
  }
});
