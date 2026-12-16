import { test, expect } from "@playwright/test";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

test("open a native collection, navigate spatial and temporal coverage, and read values offline", async ({
  page,
  baseURL,
}) => {
  const dir = process.env.CHUA_BROWSER_TEST_DIR;
  const { inventory, exports } = JSON.parse(
    await readFile(join(dir, "native.json"), "utf8"),
  );
  const external = [],
    errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.context().route("**/*", (route) => {
    const req = route.request();
    if (new URL(req.url()).origin !== baseURL || req.method() !== "GET") {
      external.push(req.url());
      return route.abort();
    }
    return route.continue();
  });
  await page.goto("./");
  const chooser = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Open collection" }).click();
  await (await chooser).setFiles(join(dir, "collection"));
  const picker = page.getByRole("combobox", { name: "Dataset", exact: true });
  await expect(picker.locator("option")).toHaveCount(inventory.length);
  const station = "inmet/automatic/A001/precipitation";
  await picker.selectOption(station);
  await expect(page.locator("#readout")).toContainText(
    exports[station].split("\n")[1].split(",")[0],
  );
  await expect(page.locator("#readout")).toContainText("0 mm");
  await expect(page.locator("td").first()).toHaveAttribute(
    "title",
    /2.0000 valid slot equivalents \/ 744 expected/,
  );
  await expect(page.locator("td").last()).toHaveAttribute(
    "title",
    /8760 expected/,
  );
  await picker.selectOption("inmet/automatic/A001/radiation_solar_surface_downward");
  await expect(page.locator("#readout")).toContainText("Missing");
  await expect(page.locator("td").first()).toHaveText("0.0%");
  await page
    .getByRole("combobox", { name: "Product", exact: true })
    .selectOption("ifs");
  const grid = inventory.find((x) => x.dataset.product === "ifs").dataset.id;
  await expect(picker).toHaveValue(grid);
  await expect(page.getByText("Grid cell · 2 samples")).toBeVisible();
  await expect.poll(() => page.locator("#chart canvas").evaluate((canvas) => {
    const { data } = canvas.getContext("2d").getImageData(0, 0, canvas.width, canvas.height);
    let pixels = 0;
    for (let i = 0; i < data.length; i += 4) {
      if (data[i] === 23 && data[i + 1] === 108 && data[i + 2] === 163) pixels++;
    }
    return pixels;
  })).toBeGreaterThan(500);
  const frame = exports[grid]
    .trim()
    .split("\n")
    .slice(1, 5)
    .map((line) => line.split(",").slice(1).map(Number));
  const radians = Math.PI / 180;
  const weighted = frame.map(([lat, , value]) => [
    value,
    Math.sin((lat + 0.125) * radians) - Math.sin((lat - 0.125) * radians),
  ]);
  const mean =
    weighted.reduce((s, [v, w]) => s + v * w, 0) /
    weighted.reduce((s, [, w]) => s + w, 0);
  await page.getByRole("button", { name: "Fit extent" }).click();
  const map = page.locator("#map"),
    bounds = await map.boundingBox();
  await page.getByRole("button", { name: "Draw rectangle" }).click();
  await map.click({
    position: { x: bounds.width * 0.2, y: bounds.height * 0.08 },
  });
  await map.click({
    position: { x: bounds.width * 0.8, y: bounds.height * 0.92 },
  });
  await expect(page.locator("#readout")).toContainText("100.0% valid area");
  expect(
    parseFloat((await page.locator("#readout").innerText()).split("·")[1]),
  ).toBeCloseTo(mean, 9);
  await page.getByRole("button", { name: "Select cell" }).click();
  await map.click({
    position: { x: bounds.width / 2 + 5, y: bounds.height / 2 + 5 },
  });
  await expect(page.getByText("Grid cell · 2 samples")).toBeVisible();
  await expect(
    page.getByText("Days with observations / calendar days"),
  ).toBeVisible();
  await page
    .getByRole("combobox", { name: "Product", exact: true })
    .selectOption("ifs-analysis");
  const level = page.getByRole("combobox", {
    name: "pressure (hPa)",
    exact: true,
  });
  await level.selectOption({ label: "850" });
  await expect(page.getByText("Grid cell · 1 sample")).toBeVisible();
  await page.getByRole("button", { name: "Fit extent" }).click();
  await expect(page.locator("canvas.grid-frame")).toBeVisible();
  const pressure = exports[await picker.inputValue()].split("\n")[1].split(",");
  expect(Number(pressure[1])).toBe(850);
  await expect(page.locator("#frame-detail")).toContainText(
    pressure.at(-1) + " K",
  );
  await page
    .getByRole("combobox", { name: "Year", exact: true })
    .selectOption("2007");
  await expect(page.locator("#readout")).toContainText("2007-03-23");
  await page.locator("#folder").setInputFiles(join(dir, "incomplete"));
  await expect(page.getByRole("status")).toContainText(
    "Missing indexed artifact",
  );
  await expect(page.locator("#chart canvas")).toHaveCount(0);
  expect(external).toEqual([]);
  expect(errors).toEqual([]);
});
