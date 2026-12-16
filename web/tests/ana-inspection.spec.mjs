import { test, expect } from "@playwright/test";
import { execFileSync, spawn } from "node:child_process";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../", import.meta.url));
const binary = join(
  root,
  "target/debug/chua" + (process.platform === "win32" ? ".exe" : ""),
);
const fixtures = join(root, "tests/fixtures");

async function withDashboard(page, paired, inspect) {
  const dir = await mkdtemp(join(process.env.CHUA_BROWSER_TEST_DIR, "ana-"));
  const collection = join(dir, "collection");
  const cli = (...args) =>
    execFileSync(binary, [...args, "--collection", collection], { cwd: root });
  cli(
    "import-ana-inspection",
    "--format",
    "hidroweb-csv",
    "--gaugings",
    join(fixtures, "ana-74100000-resumodescarga.csv"),
  );
  const surveys = join(dir, "surveys.csv");
  const points = join(dir, "points.csv");
  await writeFile(surveys, (await readFile(join(fixtures, "ana-inspection/surveys.csv"), "utf8"))
    + "2086,74100000,1,2018-02-23,,57,1,4,30,Comparison survey fixture\n");
  await writeFile(points, (await readFile(join(fixtures, "ana-inspection/points.csv"), "utf8"))
    + "2086,0,0,1181\n2086,0,10,1131\n2086,0,25,1131\n2086,0,30,1181\n");
  cli(
    "import-ana-inspection",
    "--format",
    "mdb-csv",
    "--curves",
    join(fixtures, "ana-inspection/curves.csv"),
    "--surveys",
    surveys,
    "--points",
    points,
  );
  if (paired) {
    for (const name of ["cotas", "vazoes"]) {
      // Shift one monthly fixture to a same-length month with a spot gauging.
      const path = join(dir, name + ".csv");
      const original = await readFile(
        join(fixtures, "ana-74100000-" + name + ".csv"),
        "latin1",
      );
      await writeFile(
        path,
        original.replace("01/05/2026", "01/03/2026"),
        "latin1",
      );
      cli(
        "import",
        "--source",
        "ana-conventional",
        "--stations",
        "74100000",
        "--file",
        path,
        "--start",
        "2026-03-17",
        "--end",
        "2026-03-19",
        "--source-timezone=-03:00",
      );
    }
  }

  const child = spawn(
    binary,
    [
      "dashboard",
      "--no-open",
      "--collection",
      collection,
      "--assets",
      join(root, "web/dist"),
    ],
    { env: { ...process.env, TMPDIR: dir }, stdio: ["ignore", "pipe", "pipe"] },
  );
  const lines = createInterface({ input: child.stdout });
  let stderr = "";
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  try {
    const url = await new Promise((resolve, reject) => {
      child.once("error", reject);
      child.once("exit", (code) =>
        reject(Error("Dashboard exited " + code + ": " + stderr)),
      );
      lines.once("line", resolve);
    });
    await page.goto(url, { waitUntil: "commit" });
    await inspect(page.locator("#ana-inspection"));
    expect(errors).toEqual([]);
    expect(stderr).toBe("");
  } finally {
    lines.close();
    child.kill();
    await new Promise((resolve) => {
      if (!child.pid || child.exitCode !== null || child.signalCode !== null)
        resolve();
      else child.once("exit", resolve);
    });
  }
}

test("ANA-only collection exposes gaugings, dated curves, and survey points", async ({
  page,
}) => {
  let releaseRegistry;
  const registry = new Promise((resolve) => {
    releaseRegistry = resolve;
  });
  await page.route("**/collection/registry.sqlite", async (route) => {
    await registry;
    await route.continue();
  });
  try {
    await withDashboard(page, false, async (panel) => {
      const views = page.getByRole("navigation", { name: "Dashboard views" });
      const ratings = views.getByRole("button", { name: "ANA detailed discharge inspection", exact: true });
      await ratings.click();
      await expect(page.locator("#map")).toBeHidden();
      await expect(page.locator("#explorer-sidebar")).toBeHidden();
      await expect(
        panel.getByRole("combobox", { name: "ANA station" }),
      ).toHaveValue("0");
      await expect(panel.getByRole("option", { name: "74100000" })).toHaveCount(
        1,
      );
      await expect(
        panel.getByRole("button", { name: "Spot gaugings (3)", exact: true }),
      ).toBeVisible();
      await panel.getByRole("button", { name: "Spot gaugings (3)", exact: true }).click();
      await expect(panel.getByText("10:53:00", { exact: true })).toHaveCount(2);
      await expect(panel.getByText("1630", { exact: true })).toBeVisible();
      await panel.getByRole("button", { name: "Rating Curves", exact: true }).click();
      const graph = panel.getByRole("group", { name: "Stage–discharge and residuals" });
      await expect(graph.locator(".scatterlayer .trace").first()).toBeVisible();
      await expect(panel.getByText("628.2628", { exact: true })).toBeVisible();
      await expect(graph.getByText("Source date", { exact: true })).toBeVisible();
      await expect(graph.locator('[data-title="Zoom"]')).toHaveCount(1);
      const visibility = () => graph.evaluate((plot) =>
        plot.data.map(({ visible }) => visible ?? true));
      const initial = await visibility();
      const curve = graph.locator(".legend .traces").filter({ hasText: "Curve · 01/03" });
      await curve.locator(".legendtoggle").click();
      await expect.poll(visibility).toEqual(initial.map((visible, index) =>
        index === 0 ? "legendonly" : visible));
      await expect(graph.locator(".subplot.xy .scatterlayer .trace").first()).toBeVisible();
      await curve.locator(".legendtoggle").click();
      await expect.poll(visibility).toEqual(initial);

      const { name, indices } = await graph.evaluate((plot) => {
        const gauging = plot.data.find(({ name, legendgroup }) => name?.startsWith("Gaugings ·") &&
          plot.data.some((trace) => trace.showlegend === false && trace.legendgroup === legendgroup));
        return {
          name: gauging.name,
          indices: plot.data.flatMap((trace, index) => trace.legendgroup === gauging.legendgroup ? [index] : []),
        };
      });
      expect(indices).toHaveLength(3);
      const gaugingToggle = graph.locator(".legend .traces").filter({ hasText: name }).locator(".legendtoggle");
      await gaugingToggle.click();
      await expect.poll(visibility).toEqual(initial.map((visible, index) =>
        indices.includes(index) ? "legendonly" : visible));
      await gaugingToggle.click();
      await expect.poll(visibility).toEqual(initial);
      await panel.getByText("Measurements and residuals", { exact: true }).click();
      await expect(panel.getByRole("columnheader", { name: "Residual (%)" })).toBeVisible();
      const validity = panel.getByRole("combobox", { name: "Published validity" });
      await expect(validity.locator("option")).toHaveText([
        "2012-10-30 through 2025-12-31", "2018-02-23 onward", "All published periods",
      ]);
      await validity.selectOption({ label: "All published periods" });
      await expect(panel.getByText("Measurements and residuals", { exact: true })).toHaveCount(2);
      await panel
        .getByRole("combobox", { name: "Published validity" })
        .selectOption("1");
      await expect(
        panel.getByText("Source record", { exact: true }),
      ).toBeVisible();
      await expect(panel.getByText("0.02", { exact: true })).toBeVisible();
      await panel
        .getByRole("button", { name: "Cross sections (3)", exact: true })
        .click();
      await panel.getByRole("button", { name: "Select all", exact: true }).click();
      const profiles = panel.getByRole("group", { name: "Survey cross sections · Aligned distance (m) · Elevation (cm)" });
      await expect(profiles.locator(".scatterlayer .trace")).toHaveCount(2);
      await expect(panel.getByText(/Horizontal distances use each survey’s own local origin/)).toBeVisible();
      await expect(panel.getByRole("checkbox", { name: /Survey .*MDB CSV/ })).toHaveCount(0);
      const profileData = () => profiles.evaluate((graph) => graph.data?.map(({ name, x, y }) => [name, x, y]));
      await expect.poll(profileData).toEqual([
        ["2010-04-21 · Survey 55", [-25, -15, -15, 0], [1186, 1143, 1145, 1134]],
        ["2018-02-23 · Survey 57", [-15.25, -5.25, 9.75, 14.75], [1181, 1131, 1131, 1181]],
      ]);
      await expect(panel.getByText(/Bank reference elevation 1[,.\s]?176 cm/)).toBeVisible();
      await expect(panel.getByText(/One profile uses its lowest point/)).toBeVisible();
      const offset = panel.getByRole("spinbutton", { name: /Horizontal offset .*Survey 57/ });
      await offset.fill("-2.5");
      await offset.press("Tab");
      await expect.poll(profileData).toEqual([
        ["2010-04-21 · Survey 55", [-25, -15, -15, 0], [1186, 1143, 1145, 1134]],
        ["2018-02-23 · Survey 57", [-17.75, -7.75, 7.25, 12.25], [1181, 1131, 1131, 1181]],
      ]);
      const elevation = panel.getByRole("spinbutton", { name: "Bank reference elevation (cm)" });
      await elevation.fill("1156");
      await elevation.press("Tab");
      await expect.poll(profileData).toEqual([
        ["2010-04-21 · Survey 55", [-25, -15, -15, 0], [1186, 1143, 1145, 1134]],
        ["2018-02-23 · Survey 57", [-18.75, -8.75, 6.25, 11.25], [1181, 1131, 1131, 1181]],
      ]);
      const alignment = panel.getByRole("combobox", { name: "Align profiles" });
      await alignment.selectOption({ label: "Lowest point" });
      await expect(elevation).toBeHidden();
      await alignment.selectOption({ label: "Banks" });
      await panel.getByText(/Survey 55.*4 points/).click();
      await expect(panel.getByText("1145", { exact: true })).toBeVisible();
      await expect(panel.getByRole("columnheader", { name: "Source distance (m)" })).toBeVisible();
      await panel.getByText(/Survey 56.*0 points/).click();
      await expect(
        panel.getByText("No vertical points are stored for this survey."),
      ).toBeVisible();
      const period = panel.getByRole("combobox", { name: "Rating curve period" });
      await period.selectOption({ label: "2012-10-30 through 2025-12-31" });
      await expect(panel.getByRole("checkbox", { name: /Survey 57/ })).toBeChecked();
      await expect(offset).toHaveValue("-2.5");
      await expect(panel.getByRole("checkbox", { name: /Survey 55/ })).toHaveCount(0);
      await expect(profiles.getByText("Gauging stages", { exact: true })).toBeVisible();
      await panel.getByRole("checkbox", { name: "Gauging stages", exact: true }).uncheck();
      await expect(profiles.getByText("Gauging stages", { exact: true })).toHaveCount(0);

      const start = panel.getByLabel("Inspection start date", { exact: true });
      const end = panel.getByLabel("Inspection end date", { exact: true });
      await start.fill("2018-02-23");
      await end.fill("2018-02-23");
      await expect(
        panel.getByRole("button", { name: "Spot gaugings (2)", exact: true }),
      ).toBeVisible();
      releaseRegistry();
      await expect(page.locator("#explorer-sidebar [role=status]")).toHaveText(
        "This collection contains no datasets.",
      );
      await expect(start).toHaveValue("2018-02-23");
      await expect(end).toHaveValue("2018-02-23");
      await expect(
        panel.getByRole("button", { name: "Cross sections (1)", exact: true }),
      ).toBeVisible();
      await panel
        .getByRole("button", { name: "Spot gaugings (2)", exact: true })
        .click();
      await expect(panel.getByText("10:53:00", { exact: true })).toHaveCount(2);
      await start.fill("1900-01-01");
      await end.fill("1900-01-01");
      await panel.getByRole("button", { name: "Rating Curves", exact: true }).click();
      await expect(graph.locator(".scatterlayer .trace").first()).toBeVisible();
      await panel.getByRole("combobox", { name: "Curve dates" }).selectOption("1");
      await expect(panel.getByText("No published curves in this date window.")).toBeVisible();
      await views.getByRole("button", { name: "Data explorer" }).click();
      await expect(panel).toBeHidden();
      await expect(page.locator("#map")).toBeVisible();
      await expect(page.getByRole("searchbox", { name: "Dataset search" })).toBeVisible();
      await expect(page.getByLabel("Start date", { exact: true })).toHaveValue("");
    });
  } finally {
    releaseRegistry();
  }
});

test("ANA level and flow plots use spot gaugings and shared dates", async ({
  page,
}) => {
  await withDashboard(page, true, async (panel) => {
    const views = page.getByRole("navigation", { name: "Dashboard views" });
    const variable = page.getByRole("combobox", {
      name: "Variable",
      exact: true,
    });
    await variable.selectOption("water_level");
    await views.getByRole("button", { name: "ANA detailed discharge inspection", exact: true }).click();
    await expect(
      panel.getByRole("combobox", { name: "ANA station" }),
    ).toHaveValue("0");
    await panel.getByLabel("Inspection start date", { exact: true }).fill("2026-03-17");
    await panel.getByLabel("Inspection end date", { exact: true }).fill("2026-03-19");
    await expect(
      panel.getByRole("button", { name: "Spot gaugings (1)", exact: true }),
    ).toBeVisible();
    await views.getByRole("button", { name: "Data explorer" }).click();
    await page.getByLabel("Start date", { exact: true }).fill("2026-03-17");
    await page.getByLabel("End date", { exact: true }).fill("2026-03-19");
    const orangePixels = () =>
      page.locator("#chart canvas").evaluate((canvas) => {
        const { data } = canvas
          .getContext("2d")
          .getImageData(0, 0, canvas.width, canvas.height);
        for (let i = 0; i < data.length; i += 4) {
          if (
            data[i] === 168 &&
            data[i + 1] === 62 &&
            data[i + 2] === 22 &&
            data[i + 3] === 255
          )
            return true;
        }
        return false;
      });
    await expect(page.locator("#gauging-key")).toBeVisible();
    await expect.poll(orangePixels).toBe(true);
    await variable.selectOption("discharge");
    await expect(page.locator("#readout")).toContainText("m3/s");
    await expect(page.locator("#gauging-key")).toBeVisible();
    await expect.poll(orangePixels).toBe(true);
    await views.getByRole("button", { name: "ANA detailed discharge inspection", exact: true }).click();
    await panel.getByRole("button", { name: "Spot gaugings (1)", exact: true }).click();
    await expect(panel.getByText("675", { exact: true })).toBeVisible();
  });
});
